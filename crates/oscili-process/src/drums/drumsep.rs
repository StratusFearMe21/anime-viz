use ort::{
    session::Session,
    value::{TensorElementType::Float32, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter,
    audio::{resample, zeroed_samples},
    session::{InferenceSession, validate_outlets},
};

use super::SAMPLE_RATE;

pub(super) const STEMS: [&str; 5] = ["kick", "snare", "toms", "hh", "cymbals"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DrumSepModel {
    chunk: usize,
    overlap: usize,
}

pub(super) fn inspect_model(session: &Session) -> Result<DrumSepModel, Error> {
    let invalid = Error::InvalidDrumSepModel;
    let metadata = session.metadata()?;
    let integer = |key| {
        metadata
            .custom(key)
            .and_then(|text| text.parse::<usize>().ok())
            .ok_or_else(|| invalid(key))
    };
    if metadata.custom("model").as_deref() != Some("mdx23c-drumsep") {
        return Err(invalid("expected model metadata of mdx23c-drumsep"));
    }
    if integer("sample_rate")? != SAMPLE_RATE as usize {
        return Err(invalid("expected a 44100 Hz model"));
    }
    let names: [String; STEMS.len()] = serde_json::from_str(
        &metadata
            .custom("stem_names")
            .ok_or_else(|| invalid("stem_names"))?,
    )
    .map_err(|_| invalid("stem_names"))?;
    if names != STEMS {
        return Err(invalid("unexpected stem order"));
    }

    let chunk = integer("chunk_samples")?;
    let overlap = integer("num_overlap")?;
    let dimension = i64::try_from(chunk).map_err(|_| invalid("chunk_samples"))?;
    if chunk < 2 || !(1..=chunk).contains(&overlap) {
        return Err(invalid(
            "expected a chunk of at least two samples and a positive overlap count",
        ));
    }
    validate_outlets(
        session.inputs(),
        &[("waveform", Float32, &[1, 2, dimension])],
        invalid,
    )?;
    validate_outlets(
        session.outputs(),
        &[("stems", Float32, &[1, STEMS.len() as i64, 2, dimension])],
        invalid,
    )?;
    Ok(DrumSepModel { chunk, overlap })
}

pub(super) fn separate(
    session: &mut InferenceSession<DrumSepModel>,
    audio: &Audio,
    progress: &dyn ProgressReporter,
) -> Result<[Vec<f32>; STEMS.len()], Error> {
    let converted;
    let pcm = if audio.sample_rate() == SAMPLE_RATE {
        audio.samples()
    } else {
        converted = resample(
            audio.samples(),
            audio.channels(),
            audio.sample_rate(),
            SAMPLE_RATE,
            None,
        )?;
        &converted
    };
    let channels = usize::from(audio.channels());
    let frames = pcm.len() / channels;
    let model = session.model();
    let layout = Chunks::new(model, frames)?;
    let planar_len = model.chunk.checked_mul(2).ok_or(Error::AudioTooLarge)?;
    let mut waveform = zeroed_samples(planar_len)?;
    let mut weights = zeroed_samples(frames)?;
    let mut stems = [const { Vec::new() }; STEMS.len()];
    for stem in &mut stems {
        *stem = zeroed_samples(frames)?;
    }

    // Windows starting in the right reflection can only contribute to the trimmed tail.
    let total = layout.source_end.div_ceil(layout.step);
    let task = progress.start("Separate drum stems with MDX23C DrumSep", Some(total));
    for (index, start) in (0..layout.source_end).step_by(layout.step).enumerate() {
        let length = layout.prepare(pcm, channels, start, &mut waveform);
        let begin = layout.border.saturating_sub(start);
        let end = length.min(layout.source_end - start);
        let target_start = start + begin - layout.border;
        let target_end = start + end - layout.border;
        let window = &mut weights[target_start..target_end];
        let input = TensorRef::from_array_view(([1, 2, model.chunk], waveform.as_slice()))?;
        let chunk = index + 1;
        let output = session.run(
            chunk,
            total,
            |session| {
                Ok(session
                    .run(ort::inputs!["waveform" => &*input])?
                    .remove("stems"))
            },
            |source| Error::DrumSepInference {
                chunk,
                total,
                source,
            },
        )?;
        let invalid = Error::InvalidDrumSepOutput;
        let output = output.ok_or_else(|| invalid("missing stems tensor"))?;
        let (shape, predictions) = output.try_extract_tensor::<f32>()?;
        if **shape != [1, STEMS.len() as i64, 2, model.chunk as i64] {
            return Err(invalid("unexpected stems shape"));
        }
        if predictions.iter().any(|sample| !sample.is_finite()) {
            return Err(invalid("nonfinite PCM sample"));
        }

        for (offset, total_weight) in (begin..end).zip(window) {
            let weight = layout.weight(start, offset);
            *total_weight += weight;
            let target = start + offset - layout.border;
            for (stem, planar) in stems.iter_mut().zip(predictions.chunks_exact(planar_len)) {
                // Downmix while accumulating, since all channels share the same weights.
                let mono = 0.5 * planar[offset] + 0.5 * planar[model.chunk + offset];
                stem[target] += mono * weight;
            }
        }
        task.inc(1);
    }

    for stem in &mut stems {
        for (sample, &weight) in stem.iter_mut().zip(&weights) {
            *sample /= weight;
            if !sample.is_finite() {
                return Err(Error::InvalidDrumSepOutput("nonfinite blended sample"));
            }
        }
    }
    task.finish();
    Ok(stems)
}

struct Chunks {
    chunk: usize,
    step: usize,
    border: usize,
    source_end: usize,
    padded_frames: usize,
    fade: usize,
}

impl Chunks {
    fn new(model: DrumSepModel, frames: usize) -> Result<Self, Error> {
        let step = model.chunk / model.overlap;
        let overlap = model.chunk - step;
        let border = if frames > overlap.saturating_mul(2) {
            overlap
        } else {
            0
        };
        let source_end = frames.checked_add(border).ok_or(Error::AudioTooLarge)?;
        Ok(Self {
            chunk: model.chunk,
            step,
            border,
            source_end,
            padded_frames: source_end.checked_add(border).ok_or(Error::AudioTooLarge)?,
            fade: (model.chunk / 10).min(overlap),
        })
    }

    fn prepare(&self, pcm: &[f32], channels: usize, start: usize, output: &mut [f32]) -> usize {
        let frames = pcm.len() / channels;
        let length = self.chunk.min(self.padded_frames - start);
        let (left, right) = output.split_at_mut(self.chunk);
        for offset in 0..length {
            let padded = start + offset;
            let source = if padded < self.border {
                self.border - padded
            } else if padded >= self.source_end {
                frames - 2 - (padded - self.source_end)
            } else {
                padded - self.border
            };
            left[offset] = pcm[source * channels];
            right[offset] = pcm[(source + 1) * channels - 1];
        }
        if length > self.chunk / 2 {
            for offset in length..self.chunk {
                let source = length - 2 - (offset - length);
                left[offset] = left[source];
                right[offset] = right[source];
            }
        } else {
            left[length..].fill(0.0);
            right[length..].fill(0.0);
        }
        length
    }

    fn weight(&self, start: usize, offset: usize) -> f32 {
        let from_end = self.chunk - 1 - offset;
        if self.fade <= 1 {
            1.0
        } else if start > 0 && offset < self.fade {
            offset as f32 / (self.fade - 1) as f32
        } else if self.padded_frames - start > self.step && from_end < self.fade {
            from_end as f32 / (self.fade - 1) as f32
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflects_song_borders_and_prepares_both_kinds_of_tail_padding() {
        let model = DrumSepModel {
            chunk: 8,
            overlap: 2,
        };
        let pcm = [0., 1., 2., 3., 4., 5., 6., 7., 8.];
        let mut output = [0.; 16];
        let layout = Chunks::new(model, pcm.len()).unwrap();
        assert_eq!(layout.prepare(&pcm, 1, 0, &mut output), 8);
        assert_eq!(&output[..8], &[4., 3., 2., 1., 0., 1., 2., 3.]);
        assert_eq!(&output[..8], &output[8..]);
        assert_eq!(layout.prepare(&pcm, 1, 12, &mut output), 5);
        assert_eq!(&output[..8], &[8., 7., 6., 5., 4., 5., 6., 7.]);

        let pcm = [1., 11., 2., 12., 3., 13.];
        let layout = Chunks::new(model, 3).unwrap();
        assert_eq!(layout.prepare(&pcm, 2, 0, &mut output), 3);
        assert_eq!(&output[..8], &[1., 2., 3., 0., 0., 0., 0., 0.]);
        assert_eq!(&output[8..], &[11., 12., 13., 0., 0., 0., 0., 0.]);
    }
}
