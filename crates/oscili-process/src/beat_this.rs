mod dbn;
#[cfg(test)]
mod tests;

use std::{num::NonZeroUsize, path::Path};

use ort::{
    environment::Environment,
    session::{Session, SessionOutputs},
    value::{TensorElementType::Float32, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter,
    progress::with_spinner,
    session::{InferenceSession, SessionConfig, tensor_output, validate_outlets},
};

pub use dbn::{BeatDbnOptions, BeatTimes};

const SAMPLE_RATE: u32 = 22_050;
const HOP_SAMPLES: usize = 441;
const FRAME_RATE: u32 = SAMPLE_RATE / HOP_SAMPLES as u32;
const MIN_SAMPLES: usize = 513;
const BEAT: &str = "beat_logits";
const DOWNBEAT: &str = "downbeat_logits";

/// Raw Beat This! logits on a shared, time-zero-based frame grid.
#[derive(Clone, Debug, PartialEq)]
pub struct BeatLogits {
    pub frame_rate: u32,
    pub beat_logits: Vec<f32>,
    pub downbeat_logits: Vec<f32>,
}

impl BeatLogits {
    /// Decode beats and downbeats in seconds on the logit frame grid.
    pub fn decode(&self, options: &BeatDbnOptions) -> Result<BeatTimes, Error> {
        dbn::decode(self, options)
    }
}

/// Infer beat and downbeat logits from mono or stereo PCM with the default provider order.
pub fn infer_beats(
    audio: &Audio,
    path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<BeatLogits, Error> {
    with_spinner(progress, "Load Beat This!", || {
        BeatThis::load(path, environment, threads)
    })?
    .infer(audio, progress)
}

/// Infer and decode beats and downbeats from mono or stereo PCM.
pub fn track_beats(
    audio: &Audio,
    path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    options: &BeatDbnOptions,
    progress: &dyn ProgressReporter,
) -> Result<BeatTimes, Error> {
    let logits = infer_beats(audio, path, environment, threads, progress)?;
    with_spinner(progress, "Decode beats and downbeats", || {
        logits.decode(options)
    })
}

/// A reusable ONNX Runtime session for the exported Beat This! `final0` model.
pub struct BeatThis {
    session: InferenceSession<()>,
}

impl BeatThis {
    /// Load the graph exported by `tools/export_beat_this_onnx.py`.
    pub fn load(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::load(
                SessionConfig::new(path, environment, threads)?,
                inspect_model,
            )?,
        })
    }

    /// Load the graph with the CPU execution provider.
    pub fn load_cpu(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Self::from_session(SessionConfig::new(path, environment, threads)?.open_cpu()?)
    }

    /// Use an ONNX Runtime session with caller-selected providers and options.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, inspect_model)?,
        })
    }

    /// Run inference and CPU DBN decoding on the full track.
    pub fn track(
        &mut self,
        audio: &Audio,
        options: &BeatDbnOptions,
        progress: &dyn ProgressReporter,
    ) -> Result<BeatTimes, Error> {
        let logits = self.infer(audio, progress)?;
        with_spinner(progress, "Decode beats and downbeats", || {
            logits.decode(options)
        })
    }

    /// Downmix and resample the full track before running the graph's windowed inference.
    /// The graph requires at least 513 samples after conversion to 22,050 Hz.
    pub fn infer(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<BeatLogits, Error> {
        with_spinner(progress, "Run Beat This! inference", || {
            self.infer_logits(audio)
        })
    }

    fn infer_logits(&mut self, audio: &Audio) -> Result<BeatLogits, Error> {
        let waveform = audio.mono_at_rate(SAMPLE_RATE)?;
        if waveform.len() < MIN_SAMPLES {
            return Err(Error::InvalidAudio(
                "Beat This! requires at least 513 samples at 22,050 Hz",
            ));
        }
        let frame_count = 1 + waveform.len() / HOP_SAMPLES;
        let input = TensorRef::from_array_view(([waveform.len()], waveform.as_ref()))?;
        self.session.run(
            1,
            1,
            |session| {
                let outputs = session.run(ort::inputs!["waveform" => &*input])?;
                Ok(read_logits(&outputs, frame_count))
            },
            Error::BeatThisInference,
        )?
    }
}

fn inspect_model(session: &Session) -> Result<(), Error> {
    let invalid = Error::InvalidBeatThisModel;
    let metadata = session.metadata()?;
    for (name, expected) in [
        ("model", "beat-this-final0"),
        ("chunk_frames", "1500"),
        ("border_frames", "6"),
        ("overlap_mode", "keep_first"),
    ] {
        if metadata.custom(name).as_deref() != Some(expected) {
            return Err(invalid(name));
        }
    }
    for (name, expected) in [
        ("sample_rate", SAMPLE_RATE as usize),
        ("hop_samples", HOP_SAMPLES),
        ("frame_rate", FRAME_RATE as usize),
        ("min_samples", MIN_SAMPLES),
    ] {
        if metadata.custom(name).and_then(|value| value.parse().ok()) != Some(expected) {
            return Err(invalid(name));
        }
    }
    validate_outlets(session.inputs(), &[("waveform", Float32, &[-1])], invalid)?;
    validate_outlets(
        session.outputs(),
        &[(BEAT, Float32, &[-1]), (DOWNBEAT, Float32, &[-1])],
        invalid,
    )
}

fn read_logits(outputs: &SessionOutputs<'_>, frame_count: usize) -> Result<BeatLogits, Error> {
    let invalid = Error::InvalidBeatThisOutput;
    let read = |name| {
        let (shape, logits) = tensor_output::<f32>(outputs, name, invalid)?;
        if **shape != [frame_count as i64] || logits.iter().any(|value| !value.is_finite()) {
            return Err(invalid(name));
        }
        Ok(logits.to_vec())
    };
    Ok(BeatLogits {
        frame_rate: FRAME_RATE,
        beat_logits: read(BEAT)?,
        downbeat_logits: read(DOWNBEAT)?,
    })
}
