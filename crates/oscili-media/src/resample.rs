//! Delay-compensated offline PCM resampling for processing and MP4 export.

use std::{collections::TryReserveError, num::NonZeroU32};

use fixed_resample::{
    LastPacketInfo, PacketResampler, Sequential,
    audioadapter_buffers::direct::{InterleavedSlice, SequentialSliceOfVecs},
    rubato::{
        Fft, FixedSync, WindowFunction,
        audioadapter::{Adapter, AdapterMut},
    },
};

#[derive(Debug, thiserror::Error)]
pub enum ResampleError {
    #[error("invalid audio: {0}")]
    InvalidAudio(&'static str),
    #[error("audio buffer is too large")]
    AudioTooLarge,
    #[error("allocate audio buffer")]
    AllocateAudio(#[from] TryReserveError),
    #[error("resample audio: {0}")]
    Resample(String),
}

pub fn zeroed_samples(len: usize) -> Result<Vec<f32>, TryReserveError> {
    let mut samples = Vec::new();
    samples.try_reserve_exact(len)?;
    samples.resize(len, 0.0);
    Ok(samples)
}

pub fn resample_interleaved(
    samples: &[f32],
    channels: u16,
    source_rate: u32,
    target_rate: u32,
    target_frames: Option<usize>,
) -> Result<Vec<f32>, ResampleError> {
    let source_rate = NonZeroU32::new(source_rate)
        .ok_or(ResampleError::InvalidAudio("sample rate must be positive"))?;
    let target_rate = NonZeroU32::new(target_rate)
        .ok_or(ResampleError::InvalidAudio("sample rate must be positive"))?;
    let channels = usize::from(channels);
    if channels == 0 || samples.is_empty() || !samples.len().is_multiple_of(channels) {
        return Err(ResampleError::InvalidAudio(
            "expected complete sample frames",
        ));
    }
    let input_frames = samples.len() / channels;
    let target_frames = match target_frames {
        Some(frames) => frames,
        None => {
            let source = u128::from(source_rate.get());
            let rounded =
                (input_frames as u128 * u128::from(target_rate.get()) + source / 2) / source;
            usize::try_from(rounded.max(1)).map_err(|_| ResampleError::AudioTooLarge)?
        }
    };
    let capacity = target_frames
        .checked_mul(channels)
        .ok_or(ResampleError::AudioTooLarge)?;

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
) -> Result<Vec<Vec<f32>>, ResampleError> {
    let channels = samples.len();
    let frames = samples.first().map_or(0, Vec::len);
    if frames == 0
        || samples
            .iter()
            .any(|channel| channel.len() != frames || channel.iter().any(|v| !v.is_finite()))
    {
        return Err(ResampleError::InvalidAudio(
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
) -> Result<(), ResampleError> {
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
        return Err(ResampleError::Resample(format!(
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
    .map_err(|error| ResampleError::Resample(error.to_string()))?;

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
        return Err(ResampleError::Resample(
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

        let converted = resample_interleaved(&samples, 2, 48_000, 44_100, None).unwrap();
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
        let restored = resample_interleaved(&converted, 2, 44_100, 48_000, Some(frames)).unwrap();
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
        let converted = resample_interleaved(&[1.5], 1, 192_000, 44_100, None).unwrap();
        assert_eq!(converted.len(), 1);
        assert!(converted[0].is_finite() && converted[0] > 0.0);

        let stereo = [0.75, -0.5].repeat(6);
        let converted = resample_interleaved(&stereo, 2, 192_000, 44_100, None).unwrap();
        assert_eq!(converted.len(), 2);
        let restored = resample_interleaved(&converted, 2, 44_100, 192_000, Some(6)).unwrap();
        assert_eq!(restored.len(), stereo.len());
        for &[left, right] in restored.as_chunks::<2>().0 {
            assert!((right + left * (2.0 / 3.0)).abs() < 1e-6);
        }
    }

    #[test]
    fn resampling_rejects_oversized_fft_blocks() {
        let error = resample_interleaved(&[1.0], 1, u32::MAX, 48_000, None).unwrap_err();
        assert!(matches!(error, ResampleError::Resample(_)));
    }

    #[test]
    fn resampling_preserves_passband_and_rejects_aliasing() {
        let make_tone = |hz: f64| {
            (0..44_100)
                .map(|n| (std::f64::consts::TAU * hz * f64::from(n) / 44_100.0).sin() as f32)
                .collect::<Vec<_>>()
        };
        let expected = make_tone(1_000.0);
        let passband = resample_interleaved(&expected, 1, 44_100, 22_050, None).unwrap();
        let stopband = resample_interleaved(&make_tone(15_000.0), 1, 44_100, 22_050, None).unwrap();
        for n in 512..passband.len() - 512 {
            assert!((passband[n] - expected[2 * n]).abs() < 1e-4);
            assert!(stopband[n].abs() < 1e-4);
        }
    }
}
