//! Native PCM decoding and AAC-LC encoding, including sample-accurate priming edits.

use std::{
    fs::File,
    io::{Seek, SeekFrom, Write},
    num::NonZeroU32,
    path::Path,
};

use crate::export::Bitrate;
use crate::export::audio_decode::{DecodedAudio, decode_file};
use crate::export::options::{AAC_RATES, AudioChannels, AudioEncoderOptions};
use fdk_aac::enc::{
    AudioObjectType as FdkObjectType, BitRate, ChannelMode, Encoder, EncoderParams, Transport,
};
use mp4::{
    AacConfig, AudioObjectType, ChannelConfig, Mp4Box, Mp4Reader, Mp4Sample, Mp4Writer,
    SampleFreqIndex, TrackConfig, WriteBox,
};

pub(super) struct SongAudio {
    pcm: DecodedAudio,
    encoder: Encoder,
    config: AacConfig,
    bit_rate: BitRate,
}

impl SongAudio {
    pub fn load(
        path: &Path,
        bitrate: Bitrate,
        options: &AudioEncoderOptions,
    ) -> Result<Self, String> {
        Self::from_pcm(decode_file(path)?, bitrate, options)
    }

    pub(super) fn from_pcm(
        mut pcm: DecodedAudio,
        bitrate: Bitrate,
        options: &AudioEncoderOptions,
    ) -> Result<Self, String> {
        let channels = pcm.data.len();
        let frames = pcm.data.first().map_or(0, Vec::len);
        if frames == 0
            || pcm.data.iter().any(|channel| {
                channel.len() != frames || channel.iter().any(|sample| !sample.is_finite())
            })
        {
            return Err("Audio is empty, nonfinite, or has inconsistent channel lengths".into());
        }
        if !matches!(channels, 1 | 2) {
            return Err("fdk-aac supports mono or stereo music files".into());
        }
        match (channels, options.audio_channels) {
            (2, Some(AudioChannels::Mono)) => {
                let right = pcm.data.pop().unwrap();
                for (left, right) in pcm.data[0].iter_mut().zip(right) {
                    *left = *left * 0.5 + right * 0.5;
                }
            }
            (1, Some(AudioChannels::Stereo)) => pcm.data.push(pcm.data[0].clone()),
            _ => {}
        }
        // Preserve the source rate whenever AAC supports it, unless explicitly overridden.
        let native_rate = pcm.sample_rate.get();
        let rate = options.audio_sample_rate.unwrap_or_else(|| {
            if AAC_RATES.contains(&native_rate) {
                pcm.sample_rate
            } else {
                NonZeroU32::new(48_000).unwrap()
            }
        });
        let pcm = pcm.resample(rate)?;
        let channels = pcm.data.len();
        let channel_mode = match channels {
            1 => ChannelMode::Mono,
            2 => ChannelMode::Stereo,
            _ => return Err("fdk-aac supports mono or stereo music files".into()),
        };
        let sample_rate = pcm.sample_rate.get();
        let freq_index = AAC_RATES
            .iter()
            .position(|&rate| rate == sample_rate)
            .ok_or_else(|| {
                format!("AAC-LC export does not support the source sample rate {sample_rate} Hz")
            })? as u8;
        let bitrate = bitrate.bits_per_second();
        // AAC-LC permits 6144 bits per channel in a 1024-sample frame.
        // Reject impossible requests rather than let FDK silently clamp them.
        let maximum = sample_rate * channels as u32 * 6;
        if options.audio_vbr.is_none() && bitrate > maximum {
            return Err(format!(
                "AAC bitrate {bitrate} bits/s exceeds the {maximum} bits/s limit for {sample_rate} Hz, {channels} channel(s); lower --audio-bitrate"
            ));
        }
        let bit_rate = match options.audio_vbr {
            None => BitRate::Cbr(bitrate),
            Some(1) => BitRate::VbrVeryLow,
            Some(2) => BitRate::VbrLow,
            Some(3) => BitRate::VbrMedium,
            Some(4) => BitRate::VbrHigh,
            Some(5) => BitRate::VbrVeryHigh,
            _ => return Err("--audio-vbr must be between 1 and 5".into()),
        };
        let encoder = Encoder::new(EncoderParams {
            bit_rate,
            sample_rate,
            transport: Transport::Raw,
            channels: channel_mode,
            audio_object_type: FdkObjectType::Mpeg4LowComplexity,
        })
        .map_err(|error| format!("Configure FDK AAC encoder with {bit_rate:?} for {sample_rate} Hz, {channels} channel(s): {error}"))?;
        let config = AacConfig {
            // MPEG-4 uses zero for an unspecified VBR average; do not advertise
            // the CBR default as though it were the selected VBR rate.
            bitrate: if options.audio_vbr.is_some() {
                0
            } else {
                bitrate
            },
            profile: AudioObjectType::AacLowComplexity,
            freq_index: SampleFreqIndex::try_from(freq_index).map_err(|error| error.to_string())?,
            chan_conf: ChannelConfig::try_from(channels as u8)
                .map_err(|error| error.to_string())?,
        };
        Ok(Self {
            pcm,
            encoder,
            config,
            bit_rate,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.pcm.sample_rate.get()
    }
    pub fn frames(&self) -> u64 {
        self.pcm.data[0].len() as u64
    }
    pub fn duration(&self) -> f64 {
        self.frames() as f64 / f64::from(self.sample_rate())
    }

    /// CBR budget including AAC frames needed for priming and the padded tail.
    pub fn estimated_cbr_bytes(&self) -> Result<u64, String> {
        let BitRate::Cbr(bitrate) = self.bit_rate else {
            return Err("--target-size requires CBR audio; omit --audio-vbr".into());
        };
        let info = self
            .encoder
            .info()
            .map_err(|error| format!("Read FDK AAC size budget: {error}"))?;
        let hop = u64::from(info.frameLength);
        if hop == 0 {
            return Err("FDK returned a zero AAC frame length".into());
        }
        let samples = (self.frames() + u64::from(info.nDelay)).div_ceil(hop) * hop;
        let bytes = (u128::from(samples) * u128::from(bitrate))
            .div_ceil(u128::from(self.sample_rate()) * 8);
        u64::try_from(bytes).map_err(|_| "AAC size budget exceeds u64".into())
    }

    pub fn delay(&self) -> Result<u64, String> {
        self.encoder
            .info()
            .map(|info| u64::from(info.nDelayCore))
            .map_err(|error| format!("Read FDK AAC delay: {error}"))
    }

    pub fn write_track<W: Write + Seek>(
        self,
        writer: &mut Mp4Writer<W>,
        track_id: u32,
    ) -> Result<(), String> {
        eprintln!(
            "Encoding AAC audio at {} Hz, {} channels, {:?}…",
            self.sample_rate(),
            self.pcm.data.len(),
            self.bit_rate,
        );
        let mut track = TrackConfig::from(self.config.clone());
        track.timescale = self.sample_rate();
        writer
            .add_track(&track)
            .map_err(|error| format!("Add AAC track: {error}"))?;
        let info = self.encoder.info().map_err(|error| error.to_string())?;
        let channels = self.pcm.data.len();
        let hop = info.frameLength as usize;
        if hop == 0 {
            return Err("FDK returned a zero AAC frame length".into());
        }
        let mut interleaved = vec![0; hop * channels];
        let mut encoded = vec![0; info.maxOutBufBytes as usize];
        let frames = self.frames() as usize;
        let required = (self.frames() + u64::from(info.nDelay)).div_ceil(hop as u64);
        let progress = super::progress_bar(required, "Audio");
        let mut written = 0;
        let mut start = 0;
        // The safe fdk-aac wrapper has no EOF/flush operation. Feed silence until
        // enough output covers every source sample plus the reported codec delay.
        // An MP4 edit list removes that priming and all padded samples.
        while written < required {
            for (offset, value) in interleaved.iter_mut().enumerate() {
                let frame = start + offset / channels;
                let sample = self.pcm.data[offset % channels]
                    .get(frame)
                    .copied()
                    .unwrap_or(0.0);
                *value = (sample.clamp(-1.0, 1.0) * 32768.0)
                    .round()
                    .clamp(-32768.0, 32767.0) as i16;
            }
            let mut consumed = 0;
            while consumed < interleaved.len() && written < required {
                let result = self
                    .encoder
                    .encode(&interleaved[consumed..], &mut encoded)
                    .map_err(|error| format!("Encode FDK AAC: {error}"))?;
                if result.input_consumed == 0 && result.output_size == 0 {
                    return Err("FDK AAC encoder stopped making progress".into());
                }
                consumed += result.input_consumed;
                if result.output_size > 0 {
                    writer
                        .write_sample(
                            track_id,
                            &Mp4Sample {
                                start_time: written * hop as u64,
                                duration: (self.frames() + u64::from(info.nDelay)
                                    - written * hop as u64)
                                    .min(hop as u64)
                                    as u32,
                                rendering_offset: 0,
                                is_sync: true,
                                bytes: encoded[..result.output_size].to_vec().into(),
                            },
                        )
                        .map_err(|error| format!("Write AAC sample: {error}"))?;
                    written += 1;
                    progress.inc(1);
                }
            }
            start += hop;
            if start > frames + (info.nDelay as usize + hop * 8) {
                return Err("FDK did not produce the complete AAC tail".into());
            }
        }
        progress.finish_and_clear();
        Ok(())
    }
}

/// mp4 0.14 exposes edit lists through its parsed boxes, but not its writer.
/// Its intermediate moov is last: install timing edits before the progressive
/// remux relocates metadata and chunks. Keep the priming frame for correct decoder
/// overlap, while the edit presents the original PCM samples starting at zero.
pub(super) fn trim_encoder_delay(mut file: File, samples: u64, delay: u64) -> Result<(), String> {
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let size = file.metadata()?.len();
        file.rewind()?;
        let mut reader = Mp4Reader::read_header(&mut file, size)?;
        let original_moov_size = reader.moov.box_size();
        reader.moov.mvhd.duration = samples;
        if samples > u64::from(u32::MAX) {
            reader.moov.mvhd.version = 1;
        }
        for track in &mut reader.moov.traks {
            track.tkhd.duration = samples;
            if samples > u64::from(u32::MAX) {
                track.tkhd.version = 1;
            }
            let edits = track.edts.get_or_insert_with(Default::default);
            let list = edits.elst.get_or_insert_with(Default::default);
            list.version = 1;
            list.entries.clear();
            list.entries.push(Default::default());
            let entry = &mut list.entries[0];
            entry.segment_duration = samples;
            entry.media_time = if track.mdia.hdlr.handler_type == "soun".parse()? {
                delay
            } else {
                0
            };
            entry.media_rate = 1;
        }
        let moov = reader.moov;
        file.seek(SeekFrom::Start(size - original_moov_size))?;
        moov.write_box(&mut file)?;
        let end = file.stream_position()?;
        file.set_len(end)?;
        file.sync_all()?;
        Ok(())
    })();
    result.map_err(|error| format!("Finalize MP4 audio timing: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, io::BufWriter};

    #[test]
    fn loading_keeps_supported_rates_and_resamples_other_rates_without_changing_duration() {
        let temporary = super::super::TemporaryExport::new(&std::env::temp_dir()).unwrap();
        let path = temporary.0.join("source.wav");
        for (rate, expected_rate) in [
            (8000u32, 8000),
            (44100, 44100),
            (48000, 48000),
            (50000, 48000),
            (64000, 64000),
            (88200, 88200),
            (96000, 96000),
            (192000, 48000),
        ] {
            let frames = 100003usize;
            let samples: Vec<u8> = (0..frames)
                .flat_map(|_| [16384i16, -8192])
                .flat_map(i16::to_le_bytes)
                .collect();
            let mut bytes = Vec::from(*b"RIFF");
            bytes.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&2u16.to_le_bytes());
            bytes.extend_from_slice(&rate.to_le_bytes());
            bytes.extend_from_slice(&(rate * 4).to_le_bytes());
            bytes.extend_from_slice(&4u16.to_le_bytes());
            bytes.extend_from_slice(&16u16.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(samples.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&samples);
            std::fs::write(&path, bytes).unwrap();
            let song =
                SongAudio::load(&path, Bitrate(32000), &AudioEncoderOptions::default()).unwrap();
            assert_eq!(song.sample_rate(), expected_rate);
            assert_eq!(song.config.freq_index.freq(), expected_rate);
            assert_eq!(song.pcm.channels(), 2);
            assert!(
                (song.duration() - frames as f64 / f64::from(rate)).abs()
                    <= 0.5 / f64::from(expected_rate)
            );
            let [left, right] = song.pcm.data.as_slice() else {
                panic!("expected stereo PCM");
            };
            for (&l, &r) in left.iter().zip(right) {
                assert!(l.is_finite());
                assert!((r + 0.5 * l).abs() < 1e-6);
            }
            // A band-limited filter responds to the steps at both file edges.
            let edge = if rate == expected_rate { 0 } else { 512 };
            assert!(
                left[edge..left.len() - edge]
                    .iter()
                    .all(|sample| (sample - 0.5).abs() < 1e-6)
            );
        }
    }

    #[test]
    fn aac_roundtrip_preserves_channels_audio_alignment_and_partial_tail() {
        for (rate, channels, frames, bitrate, quality) in [
            (44100, 1, 8329, 96000, None),
            (48000, 2, 8329, 192000, None),
            (8000, 1, 137, 32000, None),
            (48000, 2, 8329, 0, Some(1)),
            (44100, 1, 8329, 0, Some(2)),
            (32000, 2, 8329, 0, Some(3)),
            (88200, 1, 8329, 0, Some(4)),
            (96000, 2, 8329, 0, Some(5)),
        ] {
            let data: Vec<Vec<f32>> = (0..channels)
                .map(|channel| {
                    (0..frames)
                        .map(|index| {
                            if index < frames / 4 {
                                0.0
                            } else {
                                0.3 * (std::f32::consts::TAU
                                    * (400.0 + channel as f32 * 300.0)
                                    * index as f32
                                    / rate as f32)
                                    .sin()
                            }
                        })
                        .collect()
                })
                .collect();
            let rate = NonZeroU32::new(rate).unwrap();
            let options = AudioEncoderOptions {
                audio_vbr: quality,
                ..Default::default()
            };
            let song = SongAudio::from_pcm(
                DecodedAudio::new(data.clone(), rate),
                Bitrate(if quality.is_some() { 192000 } else { bitrate }),
                &options,
            )
            .unwrap();
            let info = song.encoder.info().unwrap();
            let estimated_bytes = if quality.is_none() {
                let bytes = song.estimated_cbr_bytes().unwrap();
                assert!(bytes > (frames as u64 * u64::from(bitrate) / u64::from(rate.get()) / 8));
                Some(bytes)
            } else {
                assert!(song.estimated_cbr_bytes().is_err());
                None
            };
            let delay = song.delay().unwrap();
            let temporary = super::super::TemporaryExport::new(&std::env::temp_dir()).unwrap();
            let path = temporary.0.join("audio.mp4");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            let mut writer = Mp4Writer::write_start(
                BufWriter::new(file),
                &mp4::Mp4Config {
                    major_brand: "isom".parse().unwrap(),
                    minor_version: 512,
                    compatible_brands: vec!["isom".parse().unwrap()],
                    timescale: rate.get(),
                },
            )
            .unwrap();
            song.write_track(&mut writer, 1).unwrap();
            writer.write_end().unwrap();
            let file = writer.into_writer().into_inner().unwrap();
            trim_encoder_delay(file, frames as u64, delay).unwrap();
            let progressive = temporary.0.join("progressive.mp4");
            super::super::mux::make_progressive(&path, &progressive).unwrap();
            let path = progressive;
            let file = File::open(&path).unwrap();
            let length = file.metadata().unwrap().len();
            let mut reader = Mp4Reader::read_header(file, length).unwrap();
            assert_eq!(reader.moov.mvhd.duration, frames as u64);
            let audio = &reader.moov.traks[0];
            let edit = &audio.edts.as_ref().unwrap().elst.as_ref().unwrap().entries[0];
            assert_eq!(edit.media_time, delay);
            assert_eq!(edit.segment_duration, frames as u64);
            assert_eq!(audio.mdia.mdhd.timescale, rate.get());
            let track = &reader.tracks()[&1];
            assert_eq!(
                track.bitrate(),
                bitrate,
                "requested AAC bitrate must reach the MP4 configuration"
            );
            let profile = track.audio_profile().unwrap() as u8;
            let frequency = track.sample_freq_index().unwrap() as u8;
            let channel_config = track.channel_config().unwrap() as u8;
            let configuration = [
                profile << 3 | frequency >> 1,
                (frequency & 1) << 7 | channel_config << 3,
            ];
            assert_eq!(track.sample_freq_index().unwrap().freq(), rate.get());
            assert_eq!(&configuration, &info.confBuf[..2]);
            let mut decoder = fdk_aac::dec::Decoder::new(fdk_aac::dec::Transport::Raw);
            decoder.config_raw(&configuration).unwrap();
            let mut decoded = Vec::new();
            let mut last_packet = Vec::new();
            let mut encoded_bytes = 0u64;
            for index in 1..=reader.sample_count(1).unwrap() {
                let sample = reader.read_sample(1, index).unwrap().unwrap();
                encoded_bytes += sample.bytes.len() as u64;
                assert_eq!(decoder.fill(&sample.bytes).unwrap(), sample.bytes.len());
                last_packet = sample.bytes.to_vec();
                let mut pcm = vec![0; info.frameLength as usize * channels];
                decoder.decode_frame(&mut pcm).unwrap();
                decoded.extend(pcm);
            }
            if let Some(estimated_bytes) = estimated_bytes {
                let frame_bytes = (u64::from(bitrate) * u64::from(info.frameLength))
                    .div_ceil(u64::from(rate.get()) * 8);
                assert!(
                    estimated_bytes.abs_diff(encoded_bytes) <= frame_bytes,
                    "AAC size budget {estimated_bytes} differs from encoded size {encoded_bytes}"
                );
            }
            // FDK's decoder reports its own additional output buffering delay.
            // It is separate from the encoder priming in the container. Drain
            // that buffering before comparing PCM, without changing MP4 edits.
            assert_eq!(decoder.stream_info().sampleRate as u32, rate.get());
            let decoder_delay = decoder.stream_info().outputDelay as usize;
            let offset = delay as usize + decoder_delay;
            while decoded.len() < (offset + frames) * channels {
                decoder.fill(&last_packet).unwrap();
                let mut pcm = vec![0; info.frameLength as usize * channels];
                decoder.decode_frame(&mut pcm).unwrap();
                decoded.extend(pcm);
            }
            let aligned = &decoded[offset * channels..(offset + frames) * channels];
            eprintln!(
                "FDK {} Hz, {channels} channels: encoder delay {delay}, hop {}, decoder buffering {decoder_delay}",
                rate.get(),
                info.frameLength
            );
            if std::env::var_os("OSCILI_KEEP_EXPORT_AUDIO_TEST").is_some() {
                std::fs::copy(
                    &path,
                    format!("/tmp/oscili-export-audio-{}-{channels}.mp4", rate.get()),
                )
                .unwrap();
            }
            let mut squared_error = 0.0;
            let mut squared_signal = 0.0;
            for (index, &actual) in aligned.iter().enumerate() {
                let expected = data[index % channels][index / channels] as f64;
                squared_signal += expected * expected;
                squared_error += (f64::from(actual) / 32768.0 - expected).powi(2);
            }
            assert!(
                (squared_error / squared_signal).sqrt() < 0.25,
                "AAC audio shifted or lost: rate {}, channels {channels}, error {}",
                rate.get(),
                (squared_error / squared_signal).sqrt()
            );
            assert!(
                aligned[(frames * 3 / 4) * channels..]
                    .iter()
                    .any(|sample| sample.abs() > 1000),
                "audio tail was lost"
            );
        }
    }

    #[test]
    fn cli_audio_conversion_changes_pcm_and_encoder_configuration_together() {
        for (source, channel_arg, expected_channels, expected_sample) in [
            (vec![vec![0.25; 105], vec![0.75; 105]], "mono", 1, 0.5),
            (vec![vec![0.25; 105]], "stereo", 2, 0.25),
        ] {
            let options = crate::export::tests::parse_render(&[
                "--audio-sample-rate",
                "32000",
                "--audio-channels",
                channel_arg,
                "--audio-bitrate",
                "64K",
            ])
            .unwrap();
            let audio = SongAudio::from_pcm(
                DecodedAudio::new(source, NonZeroU32::new(44100).unwrap()),
                options.audio_bitrate,
                &options.audio_encoder,
            )
            .unwrap();
            assert_eq!(audio.sample_rate(), 32000);
            assert_eq!(
                audio.frames(),
                76,
                "round duration on the destination sample clock"
            );
            assert_eq!(audio.pcm.channels(), expected_channels);
            let expected = DecodedAudio::new(
                vec![vec![expected_sample; 105]],
                NonZeroU32::new(44100).unwrap(),
            )
            .resample(NonZeroU32::new(32000).unwrap())
            .unwrap();
            for channel in &audio.pcm.data {
                assert_eq!(channel, &expected.data[0]);
            }
            assert_eq!(
                audio.encoder.info().unwrap().inputChannels as usize,
                expected_channels
            );
            assert_eq!(audio.config.freq_index.freq(), 32000);
            assert_eq!(audio.config.chan_conf as usize, expected_channels);
            assert_eq!(audio.config.bitrate, 64000);
        }
    }

    #[test]
    fn impossible_aac_bitrates_fail_before_fdk_can_clamp_them() {
        let rate = NonZeroU32::new(8000).unwrap();
        let error = SongAudio::from_pcm(
            DecodedAudio::new(vec![vec![0.0; 1024]], rate),
            Bitrate(192000),
            &AudioEncoderOptions::default(),
        )
        .err()
        .expect("192k is above the mono 8 kHz AAC-LC limit");
        assert!(error.contains("48000 bits/s limit"));
        assert!(error.contains("--audio-bitrate"));
    }
}
