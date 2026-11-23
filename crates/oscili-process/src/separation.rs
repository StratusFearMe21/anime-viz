use std::{num::NonZeroUsize, path::Path};

use ort::{
    environment::Environment,
    session::Session,
    value::{DynValue, Tensor, TensorElementType, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter,
    audio::{resample, zeroed_samples},
    session::{InferenceSession, SessionConfig},
};

pub const MODEL_SAMPLE_RATE: u32 = 44_100;
pub const STEM_NAMES: [&str; 6] = ["bass", "drums", "other", "vocals", "guitar", "piano"];

#[derive(Debug)]
pub struct StemAudio {
    pub name: &'static str,
    pub audio: Audio,
}

/// A reusable BS-Roformer-SW waveform inference session.
pub struct BsRoformer {
    session: InferenceSession<usize>,
}

impl BsRoformer {
    /// Load the ONNX artifact produced by `tools/export_bs_roformer_onnx.py`.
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

    /// Use a session configured by the caller, for example with a different execution provider.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, Self::inspect_model)?,
        })
    }

    fn inspect_model(session: &Session) -> Result<usize, Error> {
        let metadata = session.metadata()?;
        let sample_rate = metadata
            .custom("sample_rate")
            .and_then(|rate| rate.parse::<u32>().ok());
        if sample_rate != Some(MODEL_SAMPLE_RATE) {
            return Err(Error::InvalidModel(
                "expected sample_rate metadata of 44100",
            ));
        }
        let chunk: i64 = metadata
            .custom("chunk_samples")
            .and_then(|chunk| chunk.parse().ok())
            .filter(|&chunk| chunk >= 2)
            .ok_or(Error::InvalidModel(
                "missing or invalid chunk_samples metadata",
            ))?;
        let stem_names: [String; STEM_NAMES.len()] = serde_json::from_str(
            &metadata
                .custom("stem_names")
                .ok_or(Error::InvalidModel("missing stem_names metadata"))?,
        )
        .map_err(Error::ParseStemNames)?;
        if stem_names != STEM_NAMES {
            return Err(Error::InvalidModel("unexpected stem order"));
        }
        for (outlets, name, shape) in [
            (session.inputs(), "waveform", [1, 2, chunk].as_slice()),
            (
                session.outputs(),
                "stems",
                [1, STEM_NAMES.len() as i64, 2, chunk].as_slice(),
            ),
        ] {
            let [outlet] = outlets else {
                return Err(Error::InvalidModel(
                    "expected one waveform input and one stems output",
                ));
            };
            if outlet.name() != name
                || outlet.dtype().tensor_type() != Some(TensorElementType::Float32)
                || outlet
                    .dtype()
                    .tensor_shape()
                    .is_none_or(|actual| &**actual != shape)
            {
                return Err(Error::InvalidModel(
                    "expected float32 waveform [1, 2, N] and stems [1, 6, 2, N]",
                ));
            }
        }
        usize::try_from(chunk).map_err(|_| Error::AudioTooLarge)
    }

    fn run_chunk(
        &mut self,
        waveform: &[f32],
        chunk: usize,
        total: usize,
    ) -> Result<DynValue, Error> {
        let input = TensorRef::from_array_view(([1, 2, self.session.model()], waveform))?;
        self.session
            .run(
                chunk,
                total,
                |session| run_stems(session, &input),
                |source| Error::Inference {
                    chunk,
                    total,
                    source,
                },
            )?
            .ok_or(Error::InvalidInferenceOutput)
    }

    /// Separate a complete track, preserving its sample rate, frame count and channels.
    /// Reports progress by completed inference chunk.
    pub fn separate(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<[StemAudio; STEM_NAMES.len()], Error> {
        let channels = usize::from(audio.channels());
        let converted;
        let mix = if audio.sample_rate() == MODEL_SAMPLE_RATE {
            audio.samples()
        } else {
            converted = resample(
                audio.samples(),
                audio.channels(),
                audio.sample_rate(),
                MODEL_SAMPLE_RATE,
                None,
            )?;
            &converted
        };
        let frames = mix.len() / channels;
        let chunk = self.session.model();
        // Match the upstream two-way overlap and align the last window to the tail.
        let hop = chunk / 2;
        let last_start = frames.saturating_sub(chunk);
        let total = last_start.div_ceil(hop) + 1;
        let window: Vec<f32> = apodize::hamming_iter(chunk)
            .map(|weight| weight as f32)
            .collect();
        let mut weights = zeroed_samples(frames)?;
        let waveform_len = chunk.checked_mul(2).ok_or(Error::AudioTooLarge)?;
        let mut waveform = zeroed_samples(waveform_len)?;
        let mut stems = [const { Vec::new() }; STEM_NAMES.len()];
        for stem in &mut stems {
            *stem = zeroed_samples(mix.len())?;
        }

        let task = progress.start("Separate stems with BS-Roformer-SW", Some(total));
        for index in 0..total {
            let start = (index * hop).min(last_start);
            let length = chunk.min(frames - start);
            waveform.fill(0.0);
            let (left, right) = waveform.split_at_mut(chunk);
            for (frame, samples) in mix[start * channels..(start + length) * channels]
                .chunks_exact(channels)
                .enumerate()
            {
                left[frame] = samples[0];
                right[frame] = samples[channels - 1];
            }

            let output = self.run_chunk(&waveform, index + 1, total)?;
            let (shape, separated) = output.try_extract_tensor::<f32>()?;
            if **shape != [1, STEM_NAMES.len() as i64, 2, chunk as i64] {
                return Err(Error::InvalidInferenceOutput);
            }

            for (stem, prediction) in stems.iter_mut().zip(separated.chunks_exact(2 * chunk)) {
                let (left, right) = prediction.split_at(chunk);
                let destination = &mut stem[start * channels..(start + length) * channels];
                for (frame, samples) in destination.chunks_exact_mut(channels).enumerate() {
                    if channels == 1 {
                        samples[0] += 0.5 * (left[frame] + right[frame]) * window[frame];
                    } else {
                        samples[0] += left[frame] * window[frame];
                        samples[1] += right[frame] * window[frame];
                    }
                }
            }
            for (total_weight, &weight) in weights[start..start + length].iter_mut().zip(&window) {
                *total_weight += weight;
            }
            task.inc(1);
        }

        let mut result = Vec::with_capacity(STEM_NAMES.len());
        for (name, mut samples) in STEM_NAMES.into_iter().zip(stems) {
            for (frame, &weight) in samples.chunks_exact_mut(channels).zip(&weights) {
                for sample in frame {
                    *sample /= weight;
                }
            }
            if audio.sample_rate() != MODEL_SAMPLE_RATE {
                samples = resample(
                    &samples,
                    audio.channels(),
                    MODEL_SAMPLE_RATE,
                    audio.sample_rate(),
                    Some(audio.frames()),
                )?;
            }
            result.push(StemAudio {
                name,
                audio: Audio::new(samples, audio.sample_rate(), audio.channels())?,
            });
        }
        task.finish();
        Ok(result.try_into().expect("one result per stem name"))
    }
}

fn run_stems(session: &mut Session, input: &Tensor<f32>) -> ort::Result<Option<DynValue>> {
    Ok(session
        .run(ort::inputs!["waveform" => input])?
        .remove("stems"))
}

#[cfg(test)]
mod tests;
