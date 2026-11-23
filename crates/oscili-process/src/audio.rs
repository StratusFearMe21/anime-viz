use std::{
    borrow::Cow,
    fs::File,
    io::{BufRead, BufReader, Seek},
    num::NonZeroU32,
    path::Path,
};

use ogg::reading::PacketReader;
use rodio::{Decoder, Source};

pub(crate) use oscili_media::resample::zeroed_samples;
use oscili_media::resample::{self, ResampleError};

use crate::{Error, opus};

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

    /// Decode mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus.
    /// Ogg Opus is identified by its stream header and decoded at 48 kHz.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let read_error = |source| Error::ReadAudio {
            path: path.into(),
            source,
        };
        let file = File::open(path).map_err(read_error)?;
        let length = file.metadata().map_err(read_error)?.len();
        let mut reader = BufReader::new(file);
        if reader.fill_buf().map_err(read_error)?.starts_with(b"OggS") {
            let mut packets = PacketReader::new(&mut reader);
            if let Some(header) = opus::read_packet(&mut packets, path)?
                && header.data.starts_with(opus::OPUS_HEAD)
            {
                return opus::decode(packets, header, path);
            }
            reader.rewind().map_err(read_error)?;
        }

        let mut builder = Decoder::builder()
            .with_byte_len(length)
            .with_gapless(true)
            .with_data(reader);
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

pub(crate) fn resample(
    samples: &[f32],
    channels: u16,
    source_rate: u32,
    target_rate: u32,
    target_frames: Option<usize>,
) -> Result<Vec<f32>, Error> {
    Ok(resample::resample_interleaved(
        samples,
        channels,
        source_rate,
        target_rate,
        target_frames,
    )?)
}

/// Resample planar PCM to a specified frame count while preserving channel order and alignment.
pub fn resample_planar(
    samples: &[Vec<f32>],
    source_rate: NonZeroU32,
    target_rate: NonZeroU32,
    target_frames: usize,
) -> Result<Vec<Vec<f32>>, Error> {
    Ok(resample::resample_planar(
        samples,
        source_rate,
        target_rate,
        target_frames,
    )?)
}

impl From<ResampleError> for Error {
    fn from(error: ResampleError) -> Self {
        match error {
            ResampleError::InvalidAudio(message) => Self::InvalidAudio(message),
            ResampleError::AudioTooLarge => Self::AudioTooLarge,
            ResampleError::AllocateAudio(error) => Self::AllocateAudio(error),
            ResampleError::Resample(message) => Self::Resample(message),
        }
    }
}
