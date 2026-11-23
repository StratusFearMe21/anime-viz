mod midi;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, num::NonZeroUsize, path::Path};

use ort::{
    environment::Environment,
    session::{OutputSelector, RunOptions, Session, SessionOutputs},
    value::{TensorElementType, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter, STEM_NAMES,
    audio::{resample, zeroed_samples},
    progress::with_spinner,
    session::{InferenceSession, SessionConfig, tensor_output, validate_outlets},
};

use midi::Note;

/// Predict MIDI Note On velocities for one isolated stem and return updated MIDI bytes.
/// The model is exported by `tools/export_tsumugi_velocity_onnx.py`.
pub fn predict_tsumugi_velocity(
    audio: &Audio,
    midi: &[u8],
    stem: &str,
    model_path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<Vec<u8>, Error> {
    with_spinner(progress, "Load Tsumugi velocity model", || {
        TsumugiVelocity::load(model_path, environment, threads)
    })?
    .predict(audio, midi, stem, progress)
}

/// A reusable velocity prediction session for isolated stems and their transcribed notes.
pub struct TsumugiVelocity {
    session: InferenceSession<Model>,
}

impl TsumugiVelocity {
    /// Use the crate's default ONNX Runtime provider order and fallback.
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

    /// Load the model with the CPU execution provider.
    pub fn load_cpu(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Self::from_session(SessionConfig::new(path, environment, threads)?.open_cpu()?)
    }

    /// Use a session configured by the caller.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, Model::inspect)?,
        })
    }

    /// Pair the template MIDI with its mono or stereo stem on the same timeline.
    /// `stem` is one of `bass`, `drums`, `guitar`, `other`, `piano`, `vocals` or `unknown`.
    /// Only velocity bytes for matched notes starting within the audio are replaced.
    /// Progress includes windows without notes to update.
    pub fn predict(
        &mut self,
        audio: &Audio,
        midi: &[u8],
        stem: &str,
        progress: &dyn ProgressReporter,
    ) -> Result<Vec<u8>, Error> {
        let model = self.session.model_ref();
        let stem_class = model.stem_class(stem)?;
        let Model {
            sample_rate,
            window_samples,
            min_samples,
            ..
        } = *model;
        let mut notes = midi::notes(midi)?;
        let mut output = midi.to_vec();
        let duration = audio.frames() as f64 / f64::from(audio.sample_rate());
        notes.truncate(notes.partition_point(|note| note.start_seconds < duration));
        let converted;
        let samples = if audio.sample_rate() == sample_rate {
            audio.samples()
        } else {
            converted = resample(
                audio.samples(),
                audio.channels(),
                audio.sample_rate(),
                sample_rate,
                None,
            )?;
            &converted
        };
        let channels = usize::from(audio.channels());
        let window_len = window_samples * channels;
        let total = samples.len().div_ceil(window_len);
        let mut pending = notes.as_slice();
        let task = progress.start(
            &format!("Predict {stem} note velocities with Tsumugi"),
            Some(total),
        );
        for (index, source) in samples.chunks(window_len).enumerate() {
            let done = index + 1;
            let start = (index * window_samples) as f64 / f64::from(sample_rate);
            let count = if done == total {
                pending.len()
            } else {
                let end = (done * window_samples) as f64 / f64::from(sample_rate);
                pending.partition_point(|note| note.start_seconds < end)
            };
            let (queries, remaining) = pending.split_at(count);
            pending = remaining;
            if !queries.is_empty() {
                let frames = (source.len() / channels).max(min_samples);
                let waveform = prepare_waveform(source, channels, frames)?;
                let velocities =
                    self.predict_window(&waveform, stem_class, queries, start, (done, total))?;
                for (note, velocity) in queries.iter().zip(velocities) {
                    output[note.velocity_byte] = velocity;
                }
            }
            task.inc(1);
        }
        task.finish();
        Ok(output)
    }

    fn predict_window(
        &mut self,
        waveform: &[f32],
        stem_class: i64,
        notes: &[Note],
        start_seconds: f64,
        (window, total): (usize, usize),
    ) -> Result<Vec<u8>, Error> {
        let batch = NoteBatch::new(notes, start_seconds);
        let waveform = TensorRef::from_array_view(([2, waveform.len() / 2], waveform))?;
        let start = TensorRef::from_array_view(([notes.len()], batch.start.as_slice()))?;
        let end = TensorRef::from_array_view(([notes.len()], batch.end.as_slice()))?;
        let pitch = TensorRef::from_array_view(([notes.len()], batch.pitch.as_slice()))?;
        let program = TensorRef::from_array_view(([notes.len()], batch.program.as_slice()))?;
        let drums = TensorRef::from_array_view(([notes.len()], batch.drums.as_slice()))?;
        let class = [stem_class];
        let class = TensorRef::from_array_view(([0_usize; 0], class.as_slice()))?;
        let options =
            RunOptions::new()?.with_outputs(OutputSelector::no_default().with("velocities"));
        self.session.run(
            window,
            total,
            |session| {
                let outputs = session.run_with_options(
                    ort::inputs![
                        "waveform" => &*waveform,
                        "note_start_seconds" => &*start,
                        "note_end_seconds" => &*end,
                        "note_pitch" => &*pitch,
                        "note_program" => &*program,
                        "note_is_drum" => &*drums,
                        "stem_class_id" => &*class,
                    ],
                    &options,
                )?;
                Ok(decode_velocities(&outputs, notes.len()))
            },
            |source| Error::TsumugiVelocityInference {
                window,
                total,
                source,
            },
        )?
    }
}

#[derive(Eq, PartialEq)]
struct Model {
    sample_rate: u32,
    hop_samples: usize,
    min_samples: usize,
    window_samples: usize,
    checkpoint: String,
    stem_classes: BTreeMap<String, i64>,
    unknown_stem_class: i64,
}

impl Model {
    fn inspect(session: &Session) -> Result<Self, Error> {
        let metadata = session.metadata()?;
        let invalid = Error::InvalidTsumugiVelocityModel;
        if metadata.custom("model").as_deref() != Some("tsumugi-velocity") {
            return Err(invalid("expected model metadata of tsumugi-velocity"));
        }
        let text = |name| {
            metadata
                .custom(name)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| invalid(name))
        };
        let positive = |name| {
            text(name)?
                .parse::<NonZeroUsize>()
                .ok()
                .map(NonZeroUsize::get)
                .ok_or_else(|| invalid(name))
        };
        let sample_rate =
            u32::try_from(positive("sample_rate")?).map_err(|_| invalid("sample_rate"))?;
        let window_samples = positive("window_seconds")?
            .checked_mul(sample_rate as usize)
            .filter(|&count| count <= (isize::MAX as usize) / 2)
            .ok_or_else(|| invalid("window_seconds"))?;
        let min_samples = positive("min_samples")?;
        let hop_samples = positive("hop_samples")?;
        if !(hop_samples <= min_samples && min_samples <= window_samples) {
            return Err(invalid("inconsistent minimum, hop and window length"));
        }
        let stem_classes: BTreeMap<String, i64> = serde_json::from_str(&text("stem_classes")?)
            .map_err(Error::ParseTsumugiVelocityStems)?;
        let unknown_stem_class = text("unknown_stem_class")?
            .parse::<i64>()
            .map_err(|_| invalid("unknown_stem_class"))?;
        let mut ids: Vec<_> = stem_classes
            .values()
            .copied()
            .chain([unknown_stem_class])
            .collect();
        ids.sort_unstable();
        if stem_classes.len() != STEM_NAMES.len()
            || !STEM_NAMES
                .iter()
                .all(|name| stem_classes.contains_key(*name))
            || ids.into_iter().ne(0..=STEM_NAMES.len() as i64)
        {
            return Err(invalid(
                "expected distinct class IDs for the six stems and unknown",
            ));
        }

        use TensorElementType::{Float32, Int64};
        validate_outlets(
            session.inputs(),
            &[
                ("waveform", Float32, &[2, -1]),
                ("note_start_seconds", Float32, &[-1]),
                ("note_end_seconds", Float32, &[-1]),
                ("note_pitch", Int64, &[-1]),
                ("note_program", Int64, &[-1]),
                ("note_is_drum", Int64, &[-1]),
                ("stem_class_id", Int64, &[]),
            ],
            invalid,
        )?;
        validate_outlets(
            session.outputs(),
            &[
                ("velocity_logits", Float32, &[-1, 127]),
                ("velocity_expected", Float32, &[-1]),
                ("velocities", Int64, &[-1]),
            ],
            invalid,
        )?;
        Ok(Self {
            sample_rate,
            hop_samples,
            min_samples,
            window_samples,
            checkpoint: text("checkpoint")?,
            stem_classes,
            unknown_stem_class,
        })
    }

    fn stem_class(&self, stem: &str) -> Result<i64, Error> {
        if stem == "unknown" {
            return Ok(self.unknown_stem_class);
        }
        self.stem_classes
            .get(stem)
            .copied()
            .ok_or_else(|| Error::InvalidTsumugiVelocityStem(stem.into()))
    }
}

fn decode_velocities(outputs: &SessionOutputs<'_>, count: usize) -> Result<Vec<u8>, Error> {
    let invalid = Error::InvalidTsumugiVelocityOutput;
    let (shape, values) = tensor_output::<i64>(outputs, "velocities", invalid)?;
    if shape.as_ref() != [count as i64] {
        return Err(invalid("expected one velocity per note"));
    }
    values
        .iter()
        .map(|&value| {
            if (1..=127).contains(&value) {
                Ok(value as u8)
            } else {
                Err(invalid("velocity is outside 1–127"))
            }
        })
        .collect()
}

fn prepare_waveform(source: &[f32], channels: usize, frames: usize) -> Result<Vec<f32>, Error> {
    let mut waveform = zeroed_samples(frames * 2)?;
    let (left, right) = waveform.split_at_mut(frames);
    for ((left, right), source) in left
        .iter_mut()
        .zip(right)
        .zip(source.chunks_exact(channels))
    {
        *left = source[0];
        *right = source[channels - 1];
    }
    Ok(waveform)
}

struct NoteBatch {
    start: Vec<f32>,
    end: Vec<f32>,
    pitch: Vec<i64>,
    program: Vec<i64>,
    drums: Vec<i64>,
}

impl NoteBatch {
    fn new(notes: &[Note], start: f64) -> Self {
        let len = notes.len();
        let mut batch = Self {
            start: Vec::with_capacity(len),
            end: Vec::with_capacity(len),
            pitch: Vec::with_capacity(len),
            program: Vec::with_capacity(len),
            drums: Vec::with_capacity(len),
        };
        for note in notes {
            batch.start.push((note.start_seconds - start) as f32);
            batch.end.push((note.end_seconds - start) as f32);
            batch.pitch.push(i64::from(note.pitch));
            batch.program.push(i64::from(note.program));
            batch.drums.push(i64::from(note.is_drum));
        }
        batch
    }
}
