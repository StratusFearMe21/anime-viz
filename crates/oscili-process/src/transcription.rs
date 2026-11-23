mod midi;
mod stitch;

use std::{num::NonZeroUsize, path::Path};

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
use stitch::{ChunkEvent, Stitcher};

const PITCH_COUNT: usize = 90;

/// A piano note or pedal interval on the original audio timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PianoEvent {
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// MIDI key (21–108), or the negative controller number for a pedal (-64 or -67).
    pub pitch: i8,
    pub velocity: u8,
}

/// An ordered piano transcription with the original input duration.
#[derive(Debug)]
pub struct PianoTranscription {
    events: Vec<PianoEvent>,
    duration_seconds: f64,
}

impl PianoTranscription {
    pub fn events(&self) -> &[PianoEvent] {
        &self.events
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration_seconds
    }
}

/// Run Transkun V2 once on an entire mono or stereo track using ONNX Runtime.
/// Reports progress by completed inference chunk.
pub fn transcribe_piano(
    audio: &Audio,
    model_path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<PianoTranscription, Error> {
    with_spinner(progress, "Load Transkun", || {
        Transkun::load(model_path, environment, threads)
    })?
    .transcribe(audio, progress)
}

/// A reusable Transkun V2 waveform-to-events inference session.
pub struct Transkun {
    session: InferenceSession<Window>,
}

impl Transkun {
    /// Load the ONNX model produced by `tools/export_transkun_onnx.py`.
    /// Try CoreML on macOS, or CUDA and OpenVINO where available, before CPU.
    pub fn load(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::load(
                SessionConfig::new(path, environment, threads)?,
                Self::inspect_model,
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

    /// Use a session with caller-selected execution providers or options.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, Self::inspect_model)?,
        })
    }

    fn inspect_model(session: &Session) -> Result<Window, Error> {
        let window = Window::from_session(session)?;
        use TensorElementType::{Bool, Float32, Int64};
        validate_outlets(
            session.inputs(),
            &[
                ("waveform", Float32, &[-1, window.chunk_samples as i64]),
                ("start_frames", Int64, &[PITCH_COUNT as i64]),
            ],
            Error::InvalidTranskunModel,
        )?;
        validate_outlets(
            session.outputs(),
            &[
                ("intervals", Int64, &[-1, 3]),
                ("velocities", Int64, &[-1]),
                ("timing_offsets", Float32, &[-1, 2]),
                ("boundary_flags", Bool, &[-1, 2]),
            ],
            Error::InvalidTranskunModel,
        )?;
        Ok(window)
    }

    /// Transcribe an entire track, retaining leading silence and clipping to the source duration.
    /// The session can be reused independently for subsequent tracks.
    pub fn transcribe(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<PianoTranscription, Error> {
        let window = self.session.model();
        let channels = usize::from(audio.channels());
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
        let frames = samples.len() / channels;
        let padded_frames = window
            .padding
            .checked_mul(2)
            .and_then(|padding| frames.checked_add(padding))
            .ok_or(Error::AudioTooLarge)?;
        let total = padded_frames.div_ceil(window.step_samples);
        let sample_buffer_len = channels
            .checked_mul(window.chunk_samples)
            .ok_or(Error::AudioTooLarge)?;
        let mut waveform = Vec::new();
        waveform.try_reserve_exact(sample_buffer_len)?;
        waveform.resize(sample_buffer_len, 0.0);
        let duration_seconds = audio.frames() as f64 / f64::from(audio.sample_rate());
        let mut stitcher = Stitcher::new(window, duration_seconds);

        let task = progress.start("Transcribe piano with Transkun", Some(total));
        for (index, padded_start) in (0..padded_frames).step_by(window.step_samples).enumerate() {
            window.prepare_waveform(samples, &mut waveform, channels, padded_start);
            let waveform = TensorRef::from_array_view((
                [channels, window.chunk_samples],
                waveform.as_slice(),
            ))?;
            let chunk_start_frames = *stitcher.start_frames();
            let start_frames =
                TensorRef::from_array_view(([PITCH_COUNT], chunk_start_frames.as_slice()))?;
            let chunk_start =
                (padded_start as f64 - window.padding as f64) / f64::from(window.sample_rate);
            self.session.run(
                index + 1,
                total,
                |session| {
                    let outputs = session.run(
                        ort::inputs!["waveform" => &*waveform, "start_frames" => &*start_frames],
                    )?;
                    Ok(chunk_events(&outputs)
                        .and_then(|events| stitcher.push_chunk(chunk_start, events)))
                },
                |source| Error::TranskunInference {
                    chunk: index + 1,
                    total,
                    source,
                },
            )??;
            task.inc(1);
        }

        let transcription = stitcher.finish();
        task.finish();
        Ok(transcription)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    sample_rate: u32,
    chunk_samples: usize,
    hop_samples: usize,
    frame_count: i64,
    step_samples: usize,
    padding: usize,
}

impl Window {
    fn from_session(session: &Session) -> Result<Self, Error> {
        let metadata = session.metadata()?;
        if metadata.custom("model").as_deref() != Some("transkun-v2") {
            return Err(Error::InvalidTranskunModel(
                "expected model metadata of transkun-v2",
            ));
        }
        let integer = |name| {
            metadata
                .custom(name)
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|&value| value > 0 && i64::try_from(value).is_ok())
                .ok_or(Error::InvalidTranskunModel(name))
        };
        let sample_rate = u32::try_from(integer("sample_rate")?)
            .map_err(|_| Error::InvalidTranskunModel("sample_rate"))?;
        let chunk_samples = integer("chunk_samples")?;
        let hop_samples = integer("hop_samples")?;
        let frame_count = integer("frame_count")?;
        if hop_samples > chunk_samples
            || chunk_samples.div_ceil(hop_samples).checked_add(1) != Some(frame_count)
        {
            return Err(Error::InvalidTranskunModel(
                "inconsistent chunk, hop and frame count",
            ));
        }

        let pitch_order: [i8; PITCH_COUNT] = {
            let pitches = metadata
                .custom("pitch_order")
                .ok_or(Error::InvalidTranskunModel("missing pitch_order"))?;
            serde_json::from_str::<Vec<i8>>(&pitches)
                .map_err(Error::ParseTranskunPitches)?
                .try_into()
                .map_err(|_| Error::InvalidTranskunModel("expected 90 pitches"))?
        };
        if !pitch_order
            .into_iter()
            .eq([-64, -67].into_iter().chain(21..=108))
        {
            return Err(Error::InvalidTranskunModel("unexpected pitch_order"));
        }

        let step = metadata
            .custom("segment_hop_seconds")
            .and_then(|value| value.parse::<f64>().ok())
            .map(|seconds| seconds * f64::from(sample_rate))
            .filter(|&samples| samples.is_finite() && samples > 0.0)
            .ok_or(Error::InvalidTranskunModel("segment_hop_seconds"))?;
        let (step_samples, padding) = window_stride(chunk_samples, hop_samples, step);
        Ok(Self {
            sample_rate,
            chunk_samples,
            hop_samples,
            frame_count: frame_count as i64,
            step_samples,
            padding,
        })
    }

    fn prepare_waveform(
        self,
        samples: &[f32],
        waveform: &mut [f32],
        channels: usize,
        padded_start: usize,
    ) {
        waveform.fill(0.0);
        let source_start = padded_start.saturating_sub(self.padding);
        let target_start = self.padding.saturating_sub(padded_start);
        let frames = samples.len() / channels;
        let length = frames
            .saturating_sub(source_start)
            .min(self.chunk_samples - target_start);
        if length == 0 {
            return;
        }
        let source = &samples[source_start * channels..(source_start + length) * channels];
        for (channel, target) in waveform.chunks_exact_mut(self.chunk_samples).enumerate() {
            for (slot, &sample) in target[target_start..target_start + length]
                .iter_mut()
                .zip(source.iter().skip(channel).step_by(channels))
            {
                *slot = sample;
            }
        }
    }
}

fn window_stride(chunk: usize, hop: usize, requested: f64) -> (usize, usize) {
    let frames = (requested / hop as f64).ceil() as usize;
    if requested < chunk as f64
        && let Some(step) = frames
            .checked_mul(hop)
            .filter(|&step| (1..=chunk).contains(&step))
    {
        // Upstream aligns the step to a whole frame but pads by the nominal overlap.
        return (step, chunk.saturating_sub(requested.floor() as usize));
    }
    // Short custom exports can retain the original model's longer configured step.
    let step = (chunk / hop / 2).max(1) * hop;
    (step, chunk - step)
}

fn pitch_index(pitch: i64) -> Option<usize> {
    match pitch {
        -64 => Some(0),
        -67 => Some(1),
        21..=108 => Some((pitch - 21) as usize + 2),
        _ => None,
    }
}

fn chunk_events<'a>(
    outputs: &'a SessionOutputs<'_>,
) -> Result<impl Iterator<Item = ChunkEvent> + 'a, Error> {
    let invalid = Error::InvalidTranskunOutput;
    let (interval_shape, intervals) = tensor_output::<i64>(outputs, "intervals", invalid)?;
    let (velocity_shape, velocities) = tensor_output::<i64>(outputs, "velocities", invalid)?;
    let (offset_shape, offsets) = tensor_output::<f32>(outputs, "timing_offsets", invalid)?;
    let (flag_shape, flags) = tensor_output::<bool>(outputs, "boundary_flags", invalid)?;
    let count = velocities.len() as i64;
    // Some CPU ArgMax builds return the input shape when there are no events.
    let valid_velocities =
        **velocity_shape == [count] || (count == 0 && **velocity_shape == [0, 128]);
    if **interval_shape != [count, 3]
        || !valid_velocities
        || **offset_shape != [count, 2]
        || **flag_shape != [count, 2]
    {
        return Err(Error::InvalidTranskunOutput(
            "inconsistent event tensor shapes",
        ));
    }
    Ok(intervals
        .as_chunks::<3>()
        .0
        .iter()
        .zip(velocities)
        .zip(offsets.as_chunks::<2>().0)
        .zip(flags.as_chunks::<2>().0)
        .map(
            |(((&[pitch, start, end], &velocity), &timing), &[has_onset, has_offset])| ChunkEvent {
                pitch,
                start,
                end,
                velocity,
                timing,
                has_onset,
                has_offset,
            },
        ))
}

#[cfg(test)]
mod tests;
