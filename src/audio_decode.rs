//! Offline PCM decoding and sample-rate conversion through Rodio.

use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    num::{NonZeroU16, NonZeroU32},
    path::Path,
};

use rodio::{Decoder, Source, buffer::SamplesBuffer, source::UniformSourceIterator};

const MAX_DECODED_BYTES: usize = 1_000_000_000;

/// Planar PCM retains source gain, channel order and leading silence.
#[derive(Clone)]
pub(crate) struct DecodedAudio {
    pub data: Vec<Vec<f32>>,
    pub sample_rate: NonZeroU32,
}

impl DecodedAudio {
    pub fn new(data: Vec<Vec<f32>>, sample_rate: NonZeroU32) -> Self {
        Self { data, sample_rate }
    }

    pub fn channels(&self) -> usize {
        self.data.len()
    }

    pub fn resample(mut self, sample_rate: NonZeroU32) -> Result<Self, String> {
        if self.sample_rate == sample_rate {
            return Ok(self);
        }
        let frames = self.data.first().map_or(0, Vec::len);
        if frames == 0
            || self.data.iter().any(|channel| {
                channel.len() != frames || channel.iter().any(|sample| !sample.is_finite())
            })
        {
            return Err("Cannot resample empty, nonfinite or inconsistent audio channels".into());
        }
        let output_frames = (frames as u128 * u128::from(sample_rate.get())
            + u128::from(self.sample_rate.get()) / 2)
            / u128::from(self.sample_rate.get());
        let max_frames = MAX_DECODED_BYTES / size_of::<f32>() / self.channels();
        if output_frames == 0 || output_frames > max_frames as u128 {
            return Err("Resampled audio is empty or exceeds the 1 GB PCM limit".into());
        }
        let output_frames = output_frames as usize;
        // Rodio 0.22's converter multiplies reduced rate and phase in u32.
        // Reject unusual ratios that would overflow before entering the iterator.
        let (mut divisor, mut remainder) = (self.sample_rate.get(), sample_rate.get());
        while remainder != 0 {
            (divisor, remainder) = (remainder, divisor % remainder);
        }
        let from = self.sample_rate.get() / divisor;
        let to = sample_rate.get() / divisor;
        let last_phase = (output_frames as u64 - 1).min(u64::from(to - 1));
        if u64::from(from) * last_phase > u64::from(u32::MAX) {
            return Err(format!(
                "Rodio cannot safely convert {} Hz to {} Hz",
                self.sample_rate, sample_rate
            ));
        }
        self.data = self
            .data
            .into_iter()
            .map(|mut channel| {
                // Supply interpolation lookahead, then trim to the rounded source
                // duration so short tails neither disappear nor add playback time.
                channel.push(channel[frames - 1]);
                let source = SamplesBuffer::new(NonZeroU16::MIN, self.sample_rate, channel);
                // Normalize spans without converting first: otherwise Rodio resets
                // its interpolation phase every 32768 input samples.
                let source = UniformSourceIterator::new(source, NonZeroU16::MIN, self.sample_rate);
                UniformSourceIterator::new(source, NonZeroU16::MIN, sample_rate)
                    .take(output_frames)
                    .collect()
            })
            .collect();
        self.sample_rate = sample_rate;
        Ok(self)
    }
}

pub(crate) fn decode_file(path: &Path) -> Result<DecodedAudio, String> {
    let file = File::open(path).map_err(|error| format!("Open audio: {error}"))?;
    decode_source(
        BufReader::new(file),
        path.extension().and_then(|ext| ext.to_str()),
    )
}

fn decode_source<R>(mut source: R, extension: Option<&str>) -> Result<DecodedAudio, String>
where
    R: Read + Seek + Send + Sync + 'static,
{
    let byte_len = source
        .seek(SeekFrom::End(0))
        .map_err(|error| format!("Read audio length: {error}"))?;
    source
        .rewind()
        .map_err(|error| format!("Rewind audio: {error}"))?;
    let mut builder = Decoder::builder()
        .with_data(source)
        .with_byte_len(byte_len)
        .with_gapless(true);
    if let Some(extension) = extension {
        builder = builder.with_hint(extension);
    }
    let mut decoder = builder
        .build()
        .map_err(|error| format!("Decode audio: {error}"))?;
    let first = decoder.next().ok_or("Audio is empty")?;
    let sample_rate = decoder.sample_rate();
    let channel_count = decoder.channels();
    let channels = usize::from(channel_count.get());
    // Rodio can expose codec padding after the declared duration (notably
    // Vorbis). Bound output by that duration on the native sample clock, without
    // accumulating rounded time per sample. Unknown lengths run to decoder EOF.
    let expected_samples = decoder
        .total_duration()
        .map(|duration| {
            let frames =
                (duration.as_nanos() * u128::from(sample_rate.get()) + 500_000_000) / 1_000_000_000;
            let max_frames = MAX_DECODED_BYTES / size_of::<f32>() / channels;
            if frames == 0 {
                return Err("Audio has an invalid duration".to_string());
            }
            if frames > max_frames as u128 {
                return Err("Decoded audio exceeds the 1 GB PCM limit".to_string());
            }
            Ok(frames as usize * channels)
        })
        .transpose()?;
    let mut data = vec![Vec::new(); channels];
    let mut samples = 0;
    let mut next = Some(first);
    while let Some(sample) = next {
        if decoder.sample_rate() != sample_rate || decoder.channels() != channel_count {
            return Err("Audio sample rate or channel layout changed within the stream".into());
        }
        if samples >= MAX_DECODED_BYTES / size_of::<f32>() {
            return Err("Decoded audio exceeds the 1 GB PCM limit".into());
        }
        if !sample.is_finite() {
            return Err("Nonfinite audio sample".into());
        }
        data[samples % channels].push(sample);
        samples += 1;
        if Some(samples) == expected_samples {
            break;
        }
        next = decoder.next();
    }
    if samples == 0 || !samples.is_multiple_of(channels) {
        return Err("Audio is empty or has an incomplete channel frame".into());
    }
    if expected_samples.is_some_and(|expected| samples < expected) {
        return Err("Decoded audio ended before its declared duration".into());
    }
    Ok(DecodedAudio::new(data, sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wav(format: u16, bits: u16, channels: u16, rate: u32, samples: &[u8]) -> Vec<u8> {
        let block = channels * bits / 8;
        let mut bytes = Vec::from(*b"RIFF");
        bytes.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&format.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        bytes.extend_from_slice(&block.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        bytes.extend_from_slice(samples);
        bytes
    }

    #[test]
    fn pcm_decoding_preserves_native_rates_channels_gain_silence_and_partial_packets() {
        for (rate, channels) in [(8000, 1), (44100, 2), (96000, 2)] {
            let samples: Vec<i16> = (0..8329)
                .flat_map(|frame| {
                    (0..channels).map(move |channel| {
                        if frame < 1000 {
                            0
                        } else if channel == 0 {
                            16384
                        } else {
                            -8192
                        }
                    })
                })
                .collect();
            let bytes: Vec<u8> = samples
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            let audio = decode_source(
                Box::new(Cursor::new(wav(1, 16, channels, rate, &bytes))),
                None,
            )
            .unwrap();
            assert_eq!(audio.sample_rate.get(), rate);
            assert_eq!(audio.channels(), channels as usize);
            for (channel, data) in audio.data.iter().enumerate() {
                assert_eq!(data.len(), 8329);
                for (frame, &actual) in data.iter().enumerate() {
                    assert_eq!(
                        actual,
                        f32::from(samples[frame * channels as usize + channel]) / 32768.0
                    );
                }
            }
        }
    }

    #[test]
    fn float_decoding_keeps_unclipped_gain_and_rejects_nonfinite_or_empty_audio() {
        let samples = [0.0f32, 1.5, -2.0, 0.25];
        let bytes: Vec<u8> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let audio = decode_source(
            Box::new(Cursor::new(wav(3, 32, 1, 48000, &bytes))),
            Some("wav"),
        )
        .unwrap();
        assert_eq!(audio.data[0], samples);
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(
                decode_source(
                    Box::new(Cursor::new(wav(3, 32, 1, 48000, &sample.to_le_bytes()))),
                    None
                )
                .is_err()
            );
        }
        assert!(decode_source(Box::new(Cursor::new(wav(1, 16, 1, 48000, &[]))), None).is_err());
        assert!(decode_source(Box::new(Cursor::new(b"not audio".to_vec())), None).is_err());
        let mut truncated = wav(1, 16, 1, 48000, &[0; 128]);
        truncated.truncate(truncated.len() - 8);
        assert!(decode_source(Cursor::new(truncated), Some("wav")).is_err());
    }

    #[test]
    fn compressed_formats_preserve_gapless_duration_channel_order_and_alignment() {
        for (extension, bytes) in [
            (
                "flac",
                include_bytes!("../tests/fixtures/audio/tone.flac").as_slice(),
            ),
            (
                "mp3",
                include_bytes!("../tests/fixtures/audio/tone.mp3").as_slice(),
            ),
            (
                "ogg",
                include_bytes!("../tests/fixtures/audio/tone.ogg").as_slice(),
            ),
        ] {
            let audio = decode_source(Box::new(Cursor::new(bytes)), Some(extension)).unwrap();
            assert_eq!(audio.sample_rate.get(), 48000, "{extension}");
            assert_eq!(audio.channels(), 2, "{extension}");
            for (channel, data) in audio.data.iter().enumerate() {
                assert_eq!(data.len(), 8329, "{extension}");
                assert!(
                    data[..800].iter().all(|sample| sample.abs() < 0.005),
                    "{extension}"
                );
                let mut signal = 0.0;
                let mut error = 0.0;
                for (frame, &actual) in data.iter().enumerate().skip(1200) {
                    let expected = 0.3
                        * (std::f32::consts::TAU * (400.0 + channel as f32 * 300.0) * frame as f32
                            / 48000.0)
                            .sin();
                    signal += expected * expected;
                    error += (actual - expected).powi(2);
                }
                assert!(
                    (error / signal).sqrt() < 0.15,
                    "{extension}: shifted or lost channel {channel}"
                );
            }
        }
    }

    #[test]
    fn resampling_preserves_source_time_channel_order_and_rate_metadata() {
        for (from, to, frames) in [
            (48000, 48000, 137),
            (96000, 48000, 8329),
            (44100, 48000, 137),
            (48000, 44100, 8329),
            (88200, 48000, 100003),
            (192000, 48000, 100003),
            (96001, 48000, 137),
            (96000, 48000, 1),
            (48000, 96000, 1),
        ] {
            let mut data = vec![vec![0.0; frames]; 2];
            // Align the impulse to integer-ratio downsampling so it is retained.
            let impulse = frames / 2 / 4 * 4;
            data[0][impulse] = 1.0;
            data[1][impulse] = -0.5;
            let audio = DecodedAudio::new(data, NonZeroU32::new(from).unwrap())
                .resample(NonZeroU32::new(to).unwrap())
                .unwrap();
            let expected_frames =
                (frames as f64 * f64::from(to) / f64::from(from)).round() as usize;
            assert_eq!(audio.sample_rate.get(), to);
            assert_eq!(audio.channels(), 2);
            assert_eq!(audio.data[0].len(), expected_frames);
            assert_eq!(audio.data[1].len(), expected_frames);
            let peak = audio.data[0]
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()).then_with(|| b.0.cmp(&a.0)))
                .unwrap()
                .0;
            let expected_peak = impulse as f64 * f64::from(to) / f64::from(from);
            assert!(
                (peak as f64 - expected_peak).abs() < 1.0,
                "{from} -> {to}, {frames} frames: peak {peak}, expected {expected_peak}"
            );
            assert!(audio.data[0].iter().any(|&sample| sample > 0.0));
            for (&left, &right) in audio.data[0].iter().zip(&audio.data[1]) {
                assert!((right + 0.5 * left).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn resampling_retains_short_tails_unclipped_gain_and_channel_separation() {
        for (from, to) in [(96000, 48000), (44100, 48000), (48000, 44100)] {
            for frames in [1, 2, 137] {
                let audio = DecodedAudio::new(
                    vec![vec![1.5; frames], vec![-2.0; frames]],
                    NonZeroU32::new(from).unwrap(),
                )
                .resample(NonZeroU32::new(to).unwrap())
                .unwrap();
                let expected = (frames as f64 * f64::from(to) / f64::from(from)).round() as usize;
                for (channel, gain) in audio.data.iter().zip([1.5, -2.0]) {
                    assert_eq!(channel.len(), expected);
                    assert!(channel.iter().all(|sample| (sample - gain).abs() < 1e-6));
                }
            }
        }
    }

    #[test]
    fn resampling_rejects_unsafe_output_sizes_and_converter_arithmetic() {
        let error = DecodedAudio::new(vec![vec![0.5]], NonZeroU32::MIN)
            .resample(NonZeroU32::MAX)
            .err()
            .unwrap();
        assert!(error.contains("1 GB"));
        let error = DecodedAudio::new(vec![vec![0.5; 96001]], NonZeroU32::new(96001).unwrap())
            .resample(NonZeroU32::new(48000).unwrap())
            .err()
            .unwrap();
        assert!(error.contains("cannot safely convert"));
    }
}
