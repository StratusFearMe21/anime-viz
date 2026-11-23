mod midi;
mod stitch;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, num::NonZeroUsize, path::Path};

use ort::{
    environment::Environment,
    session::{Session, SessionOutputs},
    value::{TensorElementType, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter,
    audio::resample,
    progress::with_spinner,
    session::{InferenceSession, SessionConfig, tensor_output, validate_outlets},
};
use stitch::{Stitcher, WindowNote};

const MIN_PITCH: i64 = 21;
const PITCH_COUNT: usize = 88;
const DEFAULT_VELOCITY: u8 = 100;

/// A Tsumugi instrument class and its representative zero-based General MIDI program.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TsumugiInstrument {
    pub name: &'static str,
    pub program: u8,
}

impl TsumugiInstrument {
    pub fn is_percussion(self) -> bool {
        self.name == "drums"
    }
}

/// A note on the original audio timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TsumugiNote {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub pitch: u8,
    pub slot: usize,
    pub instrument: TsumugiInstrument,
    /// The onset interval's predicted velocity, or 100 for transcription-only models.
    pub velocity: u8,
}

/// Instrument-classified notes ordered by onset time.
#[derive(Debug)]
pub struct TsumugiTranscription {
    notes: Vec<TsumugiNote>,
    duration_seconds: f64,
}

impl TsumugiTranscription {
    pub fn notes(&self) -> &[TsumugiNote] {
        &self.notes
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration_seconds
    }
}

/// Run a Tsumugi V1 model exported by `tools/export_tsumugi_onnx.py` on an entire track.
pub fn transcribe_tsumugi(
    audio: &Audio,
    model_path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<TsumugiTranscription, Error> {
    with_spinner(progress, "Load Tsumugi", || {
        Tsumugi::load(model_path, environment, threads)
    })?
    .transcribe(audio, progress)
}

/// A reusable Tsumugi V1 inference session for `default`, `bass`, `guitar`, and other V1 exports.
pub struct Tsumugi {
    session: InferenceSession<Model>,
}

impl Tsumugi {
    /// Try CoreML on macOS, or CUDA and OpenVINO where available, before CPU.
    pub fn load(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::load(
                SessionConfig::new(path, environment, threads)?,
                Model::inspect,
            )?,
        })
    }

    /// Load a CPU session for reproducible comparisons or CPU-only callers.
    pub fn load_cpu(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Self::from_session(SessionConfig::new(path, environment, threads)?.open_cpu()?)
    }

    /// Use an ONNX Runtime session with caller-selected providers or options.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, Model::inspect)?,
        })
    }

    pub fn model_type(&self) -> &str {
        &self.session.model_ref().model_type
    }

    #[cfg(feature = "cli")]
    pub(crate) fn predicts_velocity(&self) -> bool {
        self.session.model_ref().velocity.is_some()
    }

    /// Instrument classes in the order declared by the model.
    pub fn instruments(&self) -> &[TsumugiInstrument] {
        &self.session.model_ref().instruments
    }

    /// Transcribe mono or stereo PCM, retaining leading silence and clipping to the source duration.
    /// Progress includes windows skipped for silence.
    pub fn transcribe(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<TsumugiTranscription, Error> {
        let window = self.session.model_ref().window;
        let predicts_velocity = self.session.model_ref().velocity.is_some();
        let class_count = self.instruments().len();
        let converted;
        let samples = if audio.sample_rate() == window.sample_rate {
            audio.samples()
        } else {
            converted = resample(
                audio.samples(),
                audio.channels(),
                audio.sample_rate(),
                window.sample_rate,
                None,
            )?;
            &converted
        };
        let channels = usize::from(audio.channels());
        let frames = samples.len() / channels;
        let duration_seconds = audio.frames() as f64 / f64::from(audio.sample_rate());
        let mut stitcher = Stitcher::new(window, frames)?;
        let mut start_frames = Vec::new();
        start_frames.try_reserve_exact(window.track_count())?;
        start_frames.resize(window.track_count(), 0_i64);

        let capacity = window
            .chunk_samples
            .checked_mul(2)
            .ok_or(Error::AudioTooLarge)?;
        let mut waveform = Vec::new();
        waveform.try_reserve_exact(capacity)?;
        waveform.resize(capacity, 0.0_f32);
        let last_start = frames.saturating_sub(window.chunk_samples);
        let stride = (window.chunk_samples / 2).max(1);
        let total = last_start.div_ceil(stride) + 1;
        let silence_threshold = 10.0_f64.powf(-72.0 / 10.0);

        let task = progress.start(
            &format!("Transcribe with Tsumugi ({})", self.model_type()),
            Some(total),
        );
        for index in 0..total {
            let start = (index * stride).min(last_start);
            let valid = (frames - start).min(window.chunk_samples);
            let source = &samples[start * channels..(start + valid) * channels];
            let mean_square = prepare_waveform(source, channels, &mut waveform);
            if mean_square >= silence_threshold {
                stitcher.start_frames(start, valid, &mut start_frames);
                let waveform = TensorRef::from_array_view((
                    [1, 2, window.chunk_samples],
                    waveform.as_slice(),
                ))?;
                let valid_audio_samples = [valid as i64];
                let valid_tensor =
                    TensorRef::from_array_view(([0_usize; 0], valid_audio_samples.as_slice()))?;
                let starts =
                    TensorRef::from_array_view(([start_frames.len()], start_frames.as_slice()))?;
                self.session.run(
                    index + 1,
                    total,
                    |session| {
                        let outputs = session.run(ort::inputs![
                            "waveform" => &*waveform,
                            "valid_audio_samples" => &*valid_tensor,
                            "start_frames" => &*starts,
                        ])?;
                        Ok(decode_window(
                            &outputs,
                            class_count,
                            predicts_velocity,
                            |note| stitcher.push(start, valid, note),
                        ))
                    },
                    |source| Error::TsumugiInference {
                        chunk: index + 1,
                        total,
                        source,
                    },
                )??;
            }
            task.inc(1);
        }

        let notes = stitcher.finish(self.instruments(), duration_seconds);
        task.finish();
        Ok(TsumugiTranscription {
            notes,
            duration_seconds,
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Window {
    sample_rate: u32,
    chunk_samples: usize,
    hop_samples: usize,
    pitch_slots: usize,
}

impl Window {
    fn track_count(self) -> usize {
        PITCH_COUNT * self.pitch_slots
    }
}

#[derive(Eq, PartialEq)]
struct Model {
    window: Window,
    model_type: String,
    checkpoint: String,
    instruments: Vec<TsumugiInstrument>,
    velocity: Option<VelocityModel>,
}

#[derive(Eq, PartialEq)]
struct VelocityModel {
    checkpoint: String,
    min_samples: usize,
    stem_class: String,
    stem_class_id: i64,
}

impl Model {
    fn inspect(session: &Session) -> Result<Self, Error> {
        let metadata = session.metadata()?;
        let invalid = Error::InvalidTsumugiModel;
        let text = |name| {
            metadata
                .custom(name)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| invalid(name))
        };
        let integer = |name| {
            text(name)?
                .parse::<usize>()
                .ok()
                .filter(|&value| value > 0 && i64::try_from(value).is_ok())
                .ok_or_else(|| invalid(name))
        };
        let model_kind = text("model")?;
        if !matches!(
            model_kind.as_str(),
            "tsumugi-v1" | "tsumugi-v1-with-velocity"
        ) {
            return Err(invalid("expected a Tsumugi V1 transcription model"));
        }
        let window = Window {
            sample_rate: u32::try_from(integer("sample_rate")?)
                .map_err(|_| invalid("sample_rate"))?,
            chunk_samples: integer("chunk_samples")?,
            hop_samples: integer("hop_samples")?,
            pitch_slots: integer("pitch_slots")?,
        };
        if window.hop_samples > window.chunk_samples
            || window.chunk_samples.div_ceil(window.hop_samples) != integer("frame_count")?
        {
            return Err(invalid("inconsistent chunk, hop and frame count"));
        }
        let velocity = if model_kind == "tsumugi-v1-with-velocity" {
            let stem_class = text("stem_class").map_err(|_| {
                invalid("combined graph requires a stem class embedded with --stem")
            })?;
            let classes: BTreeMap<String, i64> = serde_json::from_str(&text("stem_classes")?)
                .map_err(Error::ParseTsumugiVelocityStems)?;
            let expected_id = if stem_class == "unknown" {
                text("unknown_stem_class")?.parse::<i64>().ok()
            } else {
                classes.get(&stem_class).copied()
            };
            let stem_class_id = text("stem_class_id")?
                .parse::<i64>()
                .ok()
                .filter(|id| *id >= 0 && Some(*id) == expected_id)
                .ok_or_else(|| invalid("stem_class_id"))?;
            let min_samples = integer("velocity_min_samples")?;
            if min_samples > window.chunk_samples {
                return Err(invalid(
                    "velocity minimum exceeds the transcription chunk size",
                ));
            }
            Some(VelocityModel {
                checkpoint: text("velocity_checkpoint")?,
                min_samples,
                stem_class,
                stem_class_id,
            })
        } else {
            None
        };
        if integer("min_midi_pitch")? != MIN_PITCH as usize
            || integer("pitch_count")? != PITCH_COUNT
        {
            return Err(invalid("expected MIDI pitches 21–108"));
        }
        let tracks = PITCH_COUNT
            .checked_mul(window.pitch_slots)
            .and_then(|count| i64::try_from(count).ok())
            .ok_or_else(|| invalid("pitch_slots"))?;
        let names: Vec<String> = serde_json::from_str(&text("instrument_classes")?)
            .map_err(Error::ParseTsumugiInstruments)?;
        let mut instruments = Vec::with_capacity(names.len());
        for name in names {
            let instrument =
                midi::instrument(&name).ok_or_else(|| invalid("unknown instrument class"))?;
            if instruments.contains(&instrument) {
                return Err(invalid("duplicate instrument class"));
            }
            instruments.push(instrument);
        }
        if instruments.is_empty() {
            return Err(invalid("expected at least one instrument class"));
        }
        use TensorElementType::{Bool, Float32, Int64};
        validate_outlets(
            session.inputs(),
            &[
                ("waveform", Float32, &[1, 2, window.chunk_samples as i64]),
                ("valid_audio_samples", Int64, &[]),
                ("start_frames", Int64, &[tracks]),
            ],
            invalid,
        )?;
        let outputs: [(_, _, &[i64]); 5] = [
            ("intervals", Int64, &[-1, 4]),
            ("boundary_flags", Bool, &[-1, 2]),
            ("timing_offsets", Float32, &[-1, 2]),
            (
                "instrument_logits",
                Float32,
                &[-1, instruments.len() as i64],
            ),
            ("velocities", Int64, &[-1]),
        ];
        let output_count = outputs.len() - usize::from(velocity.is_none());
        validate_outlets(session.outputs(), &outputs[..output_count], invalid)?;
        Ok(Self {
            window,
            model_type: text("model_type")?,
            checkpoint: text("checkpoint")?,
            instruments,
            velocity,
        })
    }
}

fn prepare_waveform(source: &[f32], channels: usize, waveform: &mut [f32]) -> f64 {
    let chunk = waveform.len() / 2;
    let (left, right) = waveform.split_at_mut(chunk);
    let frames = source.len() / channels;
    left[frames..].fill(0.0);
    right[frames..].fill(0.0);
    let mut energy = 0.0;
    for ((left, right), samples) in left
        .iter_mut()
        .zip(right)
        .zip(source.chunks_exact(channels))
    {
        *left = samples[0];
        *right = samples[channels - 1];
        let mono = (f64::from(*left) + f64::from(*right)) * 0.5;
        energy += mono * mono;
    }
    energy / chunk as f64
}

fn decode_window(
    outputs: &SessionOutputs<'_>,
    class_count: usize,
    predicts_velocity: bool,
    mut consume: impl FnMut(WindowNote) -> Result<(), Error>,
) -> Result<(), Error> {
    let invalid = Error::InvalidTsumugiOutput;
    let (interval_shape, intervals) = tensor_output::<i64>(outputs, "intervals", invalid)?;
    let (flag_shape, flags) = tensor_output::<bool>(outputs, "boundary_flags", invalid)?;
    let (offset_shape, offsets) = tensor_output::<f32>(outputs, "timing_offsets", invalid)?;
    let (logit_shape, logits) = tensor_output::<f32>(outputs, "instrument_logits", invalid)?;
    let count = (intervals.len() / 4) as i64;
    if **interval_shape != [count, 4]
        || **flag_shape != [count, 2]
        || **offset_shape != [count, 2]
        || **logit_shape != [count, class_count as i64]
    {
        return Err(invalid("inconsistent note tensor shapes"));
    }
    let velocities = if predicts_velocity {
        let (shape, values) = tensor_output::<i64>(outputs, "velocities", invalid)?;
        if **shape != [count] {
            return Err(invalid("expected one velocity per interval"));
        }
        Some(values)
    } else {
        None
    };
    for (row, (((&[pitch, slot, begin, end], &[has_onset, has_offset]), &timing), scores)) in
        intervals
            .as_chunks::<4>()
            .0
            .iter()
            .zip(flags.as_chunks::<2>().0)
            .zip(offsets.as_chunks::<2>().0)
            .zip(logits.chunks_exact(class_count))
            .enumerate()
    {
        let mut best = (0, f32::NEG_INFINITY);
        for (index, &score) in scores.iter().enumerate() {
            if !score.is_finite() {
                return Err(invalid("nonfinite instrument score"));
            }
            // Both sigmoid and softmax preserve the ordering of finite logits.
            if score > best.1 {
                best = (index, score);
            }
        }
        let velocity = velocities.map_or(i64::from(DEFAULT_VELOCITY), |values| values[row]);
        if !(1..=127).contains(&velocity) {
            return Err(invalid("velocity is outside 1–127"));
        }
        consume(WindowNote {
            pitch,
            slot,
            begin,
            end,
            has_onset,
            has_offset,
            timing,
            instrument: best.0,
            velocity: velocity as u8,
        })?;
    }
    Ok(())
}
