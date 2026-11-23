use std::{
    borrow::Cow,
    fs::File,
    io::BufReader,
    num::{NonZeroU16, NonZeroU32},
    path::Path,
    time::Duration,
};

use rodio::{Decoder, Source, source::UniformSourceIterator};

use crate::Error;

/// Interleaved, finite float PCM with one or two channels.
#[derive(Debug)]
pub struct Audio {
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
}

impl Audio {
    pub fn new(samples: Vec<f32>, sample_rate: u32, channels: u16) -> Result<Self, Error> {
        if sample_rate == 0 {
            return Err(Error::InvalidAudio("sample rate must be positive"));
        }
        if !(1..=2).contains(&channels) {
            return Err(Error::InvalidAudio("expected mono or stereo channels"));
        }
        if samples.is_empty() || !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(Error::InvalidAudio("expected complete sample frames"));
        }
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(Error::InvalidAudio("nonfinite sample"));
        }
        Ok(Self {
            samples,
            sample_rate,
            channels,
        })
    }

    /// Decode a WAV, FLAC, MP3 or Ogg/Vorbis file with Rodio.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let read_error = |source| Error::ReadAudio {
            path: path.into(),
            source,
        };
        let file = File::open(path).map_err(read_error)?;
        let mut builder = Decoder::builder()
            .with_byte_len(file.metadata().map_err(read_error)?.len())
            .with_gapless(true)
            .with_data(BufReader::new(file));
        if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
            builder = builder.with_hint(extension);
        }
        let mut decoder = builder.build().map_err(|source| Error::DecodeAudio {
            path: path.into(),
            source,
        })?;
        let first = decoder.next().ok_or(Error::InvalidAudio("empty stream"))?;
        let sample_rate = decoder.sample_rate();
        let channels = decoder.channels();
        if channels.get() > 2 {
            return Err(Error::InvalidAudio("expected mono or stereo channels"));
        }
        // Gapless duration metadata bounds codec padding on the source clock.
        let expected = decoder
            .total_duration()
            .map(|duration| {
                let frames = (duration.as_nanos() * u128::from(sample_rate.get()) + 500_000_000)
                    / 1_000_000_000;
                usize::try_from(frames * u128::from(channels.get()))
                    .map_err(|_| Error::AudioTooLarge)
            })
            .transpose()?;
        if expected == Some(0) {
            return Err(Error::InvalidAudio("empty stream"));
        }
        let mut samples = vec![first];
        while Some(samples.len()) != expected {
            let Some(sample) = decoder.next() else { break };
            if decoder.sample_rate() != sample_rate || decoder.channels() != channels {
                return Err(Error::InvalidAudio(
                    "sample rate or channel count changed within the stream",
                ));
            }
            samples.push(sample);
        }
        if expected.is_some_and(|expected| samples.len() != expected) {
            return Err(Error::InvalidAudio(
                "stream ended before its declared duration",
            ));
        }
        Self::new(samples, sample_rate.get(), channels.get())
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }

    pub(crate) fn mono_at_rate(&self, sample_rate: u32) -> Result<Cow<'_, [f32]>, Error> {
        let mono = if self.channels == 1 {
            Cow::Borrowed(self.samples())
        } else {
            let mut mono = Vec::new();
            mono.try_reserve_exact(self.frames())?;
            mono.extend(
                self.samples
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|[left, right]| 0.5 * left + 0.5 * right),
            );
            Cow::Owned(mono)
        };
        if self.sample_rate == sample_rate {
            Ok(mono)
        } else {
            Ok(Cow::Owned(resample(
                &mono,
                1,
                self.sample_rate,
                sample_rate,
                None,
            )?))
        }
    }
}

pub(crate) fn zeroed_samples(len: usize) -> Result<Vec<f32>, Error> {
    let mut samples = Vec::new();
    samples.try_reserve_exact(len)?;
    samples.resize(len, 0.0);
    Ok(samples)
}

pub(crate) fn resample(
    samples: &[f32],
    channels: u16,
    source_rate: u32,
    target_rate: u32,
    target_frames: Option<usize>,
) -> Result<Vec<f32>, Error> {
    let channels =
        NonZeroU16::new(channels).ok_or(Error::InvalidAudio("channel count must be positive"))?;
    let source_rate =
        NonZeroU32::new(source_rate).ok_or(Error::InvalidAudio("sample rate must be positive"))?;
    let target_rate =
        NonZeroU32::new(target_rate).ok_or(Error::InvalidAudio("sample rate must be positive"))?;
    let samples_per_frame = usize::from(channels.get());
    if samples.is_empty() || !samples.len().is_multiple_of(samples_per_frame) {
        return Err(Error::InvalidAudio("expected complete sample frames"));
    }
    let input_frames = samples.len() / samples_per_frame;
    let target_frames = match target_frames {
        Some(frames) => frames,
        None => {
            let source = u128::from(source_rate.get());
            let rounded =
                (input_frames as u128 * u128::from(target_rate.get()) + source / 2) / source;
            usize::try_from(rounded.max(1)).map_err(|_| Error::AudioTooLarge)?
        }
    };
    let capacity = target_frames
        .checked_mul(samples_per_frame)
        .ok_or(Error::AudioTooLarge)?;

    // Rodio 0.22 multiplies the reduced source rate by the phase in u32.
    let divisor = gcd::binary_nonzero_u32(source_rate, target_rate).get();
    let from = source_rate.get() / divisor;
    let to = target_rate.get() / divisor;
    let last_phase = (target_frames.saturating_sub(1) as u64).min(u64::from(to - 1));
    if u64::from(from) * last_phase > u64::from(u32::MAX) {
        return Err(Error::Resample(format!(
            "Rodio cannot safely convert {source_rate} Hz to {target_rate} Hz"
        )));
    }

    let mut output = Vec::new();
    output.try_reserve_exact(capacity)?;
    // Repeat the final frame for interpolation lookahead and round-trip length correction.
    let last_frame = &samples[samples.len() - samples_per_frame..];
    let input = PcmSource {
        samples: samples.iter().chain(last_frame.iter().cycle()).copied(),
        channels,
        sample_rate: source_rate,
    };
    output.extend(UniformSourceIterator::new(input, channels, target_rate).take(capacity));
    Ok(output)
}

struct PcmSource<I> {
    samples: I,
    channels: NonZeroU16,
    sample_rate: NonZeroU32,
}

impl<I: Iterator<Item = f32>> Iterator for PcmSource<I> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        self.samples.next()
    }
}

impl<I: Iterator<Item = f32>> Source for PcmSource<I> {
    fn current_span_len(&self) -> Option<usize> {
        // The format is constant, so Rodio can keep one phase for the entire track.
        None
    }

    fn channels(&self) -> NonZeroU16 {
        self.channels
    }

    fn sample_rate(&self) -> NonZeroU32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_48_khz_preserves_channel_alignment_and_original_length() {
        let frames = 131_371;
        let mut samples = vec![0.0; frames * 2];
        samples[2 * 2000] = 1.0;
        samples[2 * 128_200 + 1] = -0.5;

        let converted = resample(&samples, 2, 48_000, 44_100, None).unwrap();
        assert_eq!(converted.len(), 2 * ((frames * 147 + 80) / 160));
        let right_peak = converted
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a[1].total_cmp(&b[1]))
            .unwrap()
            .0;
        assert_eq!(right_peak, (128_200 * 147 + 80) / 160);
        let restored = resample(&converted, 2, 44_100, 48_000, Some(frames)).unwrap();
        assert_eq!(restored.len(), samples.len());

        for (channel, expected_frame) in [(0, 2000usize), (1, 128_200usize)] {
            let (frame, peak) = restored
                .iter()
                .skip(channel)
                .step_by(2)
                .enumerate()
                .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
                .unwrap();
            assert!(frame.abs_diff(expected_frame) <= 1);
            assert_eq!(peak.is_sign_positive(), channel == 0);
        }
    }

    #[test]
    fn resampling_keeps_short_mono_clips_and_restores_the_requested_tail() {
        let converted = resample(&[1.5], 1, 192_000, 44_100, None).unwrap();
        assert_eq!(converted, [1.5]);

        let stereo = [0.75, -0.5].repeat(6);
        let converted = resample(&stereo, 2, 192_000, 44_100, None).unwrap();
        assert_eq!(converted, [0.75, -0.5]);
        let restored = resample(&converted, 2, 44_100, 192_000, Some(6)).unwrap();
        assert_eq!(restored, stereo);
    }

    #[test]
    fn resampling_rejects_rates_that_would_overflow_rodio() {
        let error = resample(&[0.0; 96_001], 1, 96_001, 48_000, None).unwrap_err();
        assert!(matches!(error, Error::Resample(_)));
    }
}
