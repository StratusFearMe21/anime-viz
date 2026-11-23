mod drumsep;
mod loudness;
mod midi;
mod onsets;

use std::{num::NonZeroUsize, path::Path};

use ort::{environment::Environment, session::Session};

use crate::{
    Audio, Error, ProgressReporter,
    progress::with_spinner,
    session::{InferenceSession, SessionConfig},
};

use drumsep::{DrumSepModel, STEMS};

const SAMPLE_RATE: u32 = 44_100;
const HOP: usize = 441;

/// A percussion note on the original audio timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrumNote {
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// General MIDI percussion key.
    pub pitch: u8,
    pub velocity: u8,
}

/// An ordered drum transcription with the original input duration.
#[derive(Debug)]
pub struct DrumTranscription {
    notes: Vec<DrumNote>,
    duration_seconds: f64,
}

impl DrumTranscription {
    pub fn notes(&self) -> &[DrumNote] {
        &self.notes
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration_seconds
    }
}

/// Transcribe an isolated mono or stereo drum kit using the two exported ONNX models.
pub fn transcribe_drums(
    audio: &Audio,
    drumsep_path: &Path,
    adtof_path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<DrumTranscription, Error> {
    with_spinner(progress, "Load MDX23C DrumSep and ADTOF", || {
        DrumTranscriber::load(drumsep_path, adtof_path, environment, threads)
    })?
    .transcribe(audio, progress)
}

/// Reusable MDX23C DrumSep and ADTOF Frame_RNN sessions.
pub struct DrumTranscriber {
    drumsep: InferenceSession<DrumSepModel>,
    adtof: InferenceSession<()>,
}

impl DrumTranscriber {
    /// Load the models exported by `tools/export_mdx23c_onnx.py` and `tools/export_adtof_onnx.py`.
    /// Try CoreML on macOS, or CUDA and OpenVINO where available, before CPU.
    pub fn load(
        drumsep_path: &Path,
        adtof_path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Ok(Self {
            drumsep: InferenceSession::load(
                SessionConfig::new(drumsep_path, environment, threads)?,
                drumsep::inspect_model,
            )?,
            adtof: InferenceSession::load(
                SessionConfig::new(adtof_path, environment, threads)?,
                onsets::inspect_model,
            )?,
        })
    }

    /// Load both models with the CPU execution provider.
    pub fn load_cpu(
        drumsep_path: &Path,
        adtof_path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Self::from_sessions(
            SessionConfig::new(drumsep_path, environment, threads)?.open_cpu()?,
            SessionConfig::new(adtof_path, environment, threads)?.open_cpu()?,
        )
    }

    /// Use sessions with caller-selected execution providers or options.
    pub fn from_sessions(drumsep: Session, adtof: Session) -> Result<Self, Error> {
        Ok(Self {
            drumsep: InferenceSession::from_session(drumsep, drumsep::inspect_model)?,
            adtof: InferenceSession::from_session(adtof, onsets::inspect_model)?,
        })
    }

    /// Separate one isolated kit and transcribe the five drum stems on the input timeline.
    pub fn transcribe(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<DrumTranscription, Error> {
        let duration_seconds = audio.frames() as f64 / f64::from(audio.sample_rate());
        let stems = drumsep::separate(&mut self.drumsep, audio, progress)?;
        let task = progress.start("Transcribe drum stems with ADTOF", Some(STEMS.len()));
        let mut notes = Vec::new();
        for (index, waveform) in stems.into_iter().enumerate() {
            let peaks = onsets::predict(&mut self.adtof, &waveform, index)?;
            onsets::append_notes(&mut notes, &waveform, peaks, index, duration_seconds);
            task.inc(1);
        }
        notes.sort_unstable_by(|a, b| {
            a.start_seconds
                .total_cmp(&b.start_seconds)
                .then_with(|| a.pitch.cmp(&b.pitch))
                .then_with(|| b.velocity.cmp(&a.velocity))
        });
        // Toms can be detected on several stems. Keep the strongest simultaneous hit.
        notes.dedup_by_key(|note| (note.start_seconds.to_bits(), note.pitch));
        task.finish();
        Ok(DrumTranscription {
            notes,
            duration_seconds,
        })
    }
}

#[cfg(test)]
mod tests;
