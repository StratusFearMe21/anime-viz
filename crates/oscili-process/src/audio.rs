use std::{borrow::Cow, fs::File, io::BufReader, num::NonZeroU32, path::Path};

use fixed_resample::{
    LastPacketInfo, PacketResampler, Sequential,
    audioadapter_buffers::direct::{InterleavedSlice, SequentialSliceOfVecs},
    rubato::{
        Fft, FixedSync, WindowFunction,
        audioadapter::{Adapter, AdapterMut},
    },
};
use rodio::{Decoder, Source};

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
    let source_rate =
        NonZeroU32::new(source_rate).ok_or(Error::InvalidAudio("sample rate must be positive"))?;
    let target_rate =
        NonZeroU32::new(target_rate).ok_or(Error::InvalidAudio("sample rate must be positive"))?;
    let channels = usize::from(channels);
    if channels == 0 || samples.is_empty() || !samples.len().is_multiple_of(channels) {
        return Err(Error::InvalidAudio("expected complete sample frames"));
    }
    let input_frames = samples.len() / channels;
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
        .checked_mul(channels)
        .ok_or(Error::AudioTooLarge)?;

    let mut output = zeroed_samples(capacity)?;
    let input = InterleavedSlice::new(samples, channels, input_frames)
        .expect("input contains complete frames");
    let mut destination = InterleavedSlice::new_mut(&mut output, channels, target_frames)
        .expect("output allocated for complete frames");
    resample_pcm(&input, &mut destination, source_rate, target_rate)?;
    Ok(output)
}

/// Resample planar PCM to a specified frame count while preserving channel order and alignment.
pub fn resample_planar(
    samples: &[Vec<f32>],
    source_rate: NonZeroU32,
    target_rate: NonZeroU32,
    target_frames: usize,
) -> Result<Vec<Vec<f32>>, Error> {
    let channels = samples.len();
    let frames = samples.first().map_or(0, Vec::len);
    if frames == 0
        || samples
            .iter()
            .any(|channel| channel.len() != frames || channel.iter().any(|v| !v.is_finite()))
    {
        return Err(Error::InvalidAudio(
            "expected finite PCM with equal channel lengths",
        ));
    }
    let input = SequentialSliceOfVecs::new(samples, channels, frames)
        .expect("input channels contain complete frames");
    let mut output = (0..channels)
        .map(|_| zeroed_samples(target_frames))
        .collect::<Result<Vec<_>, _>>()?;
    let mut destination = SequentialSliceOfVecs::new_mut(&mut output, channels, target_frames)
        .expect("output channels allocated for complete frames");
    resample_pcm(&input, &mut destination, source_rate, target_rate)?;
    Ok(output)
}

fn resample_pcm(
    input: &dyn Adapter<f32>,
    output: &mut dyn AdapterMut<f32>,
    source_rate: NonZeroU32,
    target_rate: NonZeroU32,
) -> Result<(), Error> {
    let frames = output.frames();
    if frames == 0 {
        return Ok(());
    }
    if source_rate == target_rate {
        let copied = frames.min(input.frames());
        output.copy_from_other(input, 0, 0, copied);
        for channel in 0..input.channels() {
            let last = input.read_sample(channel, copied - 1).unwrap();
            for frame in copied..frames {
                output.write_sample(channel, frame, &last);
            }
        }
        return Ok(());
    }

    // SoXR HQ is linear phase with a passband through about 91.4% of the lower
    // Nyquist frequency. A 320-frame Blackman-Harris-squared FFT block at the
    // lower rate gives a similar transition band in Rubato.
    const LOWER_RATE_BLOCK_FRAMES: u64 = 320;
    const MAX_FFT_FRAMES: u64 = 1 << 20;
    let divisor = gcd::binary_nonzero_u32(source_rate, target_rate).get();
    let input_unit = u64::from(source_rate.get() / divisor);
    let output_unit = u64::from(target_rate.get() / divisor);
    let lower_unit = input_unit.min(output_unit);
    let max_units = MAX_FFT_FRAMES / input_unit.max(output_unit) / 2;
    if max_units == 0 {
        return Err(Error::Resample(format!(
            "FFT block is too large for {source_rate} Hz to {target_rate} Hz"
        )));
    }
    // Use even FFT lengths so the group delay is an exact number of output frames.
    let units =
        ((LOWER_RATE_BLOCK_FRAMES / 2 + lower_unit / 2) / lower_unit).clamp(1, max_units) * 2;
    let fft = Fft::new_custom(
        input_unit as usize,
        output_unit as usize,
        (input_unit * units) as usize,
        1,
        input.channels(),
        WindowFunction::BlackmanHarris2,
        FixedSync::Both,
    )
    .map_err(|error| Error::Resample(error.to_string()))?;

    // Sequential packets let fixed-resample trim the filter delay before copying
    // into either storage layout. Flush at EOF and retain the caller's frame count.
    let mut resampler = PacketResampler::<f32, Sequential<f32>>::from_custom(Box::new(fft));
    let mut written = 0;
    resampler.process(
        input,
        None,
        None,
        |packet, packet_frames| {
            let take = packet_frames.min(frames - written);
            output.copy_from_other(packet, 0, written, take);
            written += take;
        },
        Some(LastPacketInfo {
            desired_output_frames: Some(frames as u64),
        }),
        true,
    );
    if written != frames {
        return Err(Error::Resample(
            "resampler returned an incomplete buffer".into(),
        ));
    }
    Ok(())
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
    fn resampling_keeps_short_clips_and_restores_the_requested_tail() {
        let converted = resample(&[1.5], 1, 192_000, 44_100, None).unwrap();
        assert_eq!(converted.len(), 1);
        assert!(converted[0].is_finite() && converted[0] > 0.0);

        let stereo = [0.75, -0.5].repeat(6);
        let converted = resample(&stereo, 2, 192_000, 44_100, None).unwrap();
        assert_eq!(converted.len(), 2);
        let restored = resample(&converted, 2, 44_100, 192_000, Some(6)).unwrap();
        assert_eq!(restored.len(), stereo.len());
        for &[left, right] in restored.as_chunks::<2>().0 {
            assert!((right + left * (2.0 / 3.0)).abs() < 1e-6);
        }
    }

    #[test]
    fn resampling_rejects_oversized_fft_blocks() {
        let error = resample(&[1.0], 1, u32::MAX, 48_000, None).unwrap_err();
        assert!(matches!(error, Error::Resample(_)));
    }

    #[test]
    fn resampling_preserves_passband_and_rejects_aliasing() {
        let make_tone = |hz: f64| {
            (0..44_100)
                .map(|n| (std::f64::consts::TAU * hz * f64::from(n) / 44_100.0).sin() as f32)
                .collect::<Vec<_>>()
        };
        let expected = make_tone(1_000.0);
        let passband = resample(&expected, 1, 44_100, 22_050, None).unwrap();
        let stopband = resample(&make_tone(15_000.0), 1, 44_100, 22_050, None).unwrap();
        for n in 512..passband.len() - 512 {
            assert!((passband[n] - expected[2 * n]).abs() < 1e-4);
            assert!(stopband[n].abs() < 1e-4);
        }
    }
}
