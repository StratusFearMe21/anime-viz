//! Encoder controls compatible with the GPU NV12 conversion and MP4 container.

use clap::{Args, ValueEnum};
use std::num::NonZeroU32;

#[derive(Args, Debug)]
pub struct VideoEncoderOptions {
    /// H.264 rate control (bitrate is unused for disabled/encoder-default).
    #[arg(
        long,
        value_enum,
        default_value = "vbr",
        value_name = "MODE",
        help_heading = "Video encoding"
    )]
    pub video_rate_control: VideoRateControl,
    /// VBR peak bitrate; defaults to twice --video-bitrate. Accepts K/M/G.
    #[arg(long, value_name = "BITRATE", help_heading = "Video encoding")]
    pub video_max_bitrate: Option<super::Bitrate>,
    /// H.264 profile; omitted selects the highest profile supported by the device.
    #[arg(
        long,
        value_enum,
        value_name = "PROFILE",
        help_heading = "Video encoding"
    )]
    pub video_profile: Option<VideoProfile>,
    /// Encoder quality/latency hint.
    #[arg(
        long,
        value_enum,
        default_value = "high-quality",
        value_name = "PRESET",
        help_heading = "Video encoding"
    )]
    pub video_preset: VideoPreset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VideoRateControl {
    Vbr,
    Cbr,
    Disabled,
    EncoderDefault,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VideoProfile {
    Baseline,
    Main,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VideoPreset {
    HighQuality,
    Balanced,
    LowLatency,
}

impl VideoEncoderOptions {
    pub fn validate(&self, bitrate: super::Bitrate) -> Result<(), String> {
        match self.video_rate_control {
            VideoRateControl::Vbr => {
                if self
                    .video_max_bitrate
                    .is_some_and(|max| max.bits_per_second() < bitrate.bits_per_second())
                {
                    return Err("--video-max-bitrate must be at least --video-bitrate".into());
                }
            }
            _ if self.video_max_bitrate.is_some() => {
                return Err("--video-max-bitrate requires --video-rate-control vbr".into());
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Args, Debug, Default)]
pub struct AudioEncoderOptions {
    /// AAC VBR quality, 1 (very low) to 5 (very high); omitted uses CBR.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=5), conflicts_with = "audio_bitrate", value_name = "QUALITY", help_heading = "Audio encoding")]
    pub audio_vbr: Option<u8>,
    /// Resample audio to this AAC rate in Hz; omitted keeps the source rate if supported, else 48 kHz.
    #[arg(long, value_parser = parse_sample_rate, value_name = "HZ", help_heading = "Audio encoding")]
    pub audio_sample_rate: Option<NonZeroU32>,
    /// Convert audio to mono or stereo; omitted preserves the source channels.
    #[arg(
        long,
        value_enum,
        value_name = "CHANNELS",
        help_heading = "Audio encoding"
    )]
    pub audio_channels: Option<AudioChannels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AudioChannels {
    Mono,
    Stereo,
}

// MPEG-4 Audio samplingFrequencyIndex table, also used by the MP4 config.
pub(super) const AAC_RATES: [u32; 12] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000,
];

fn parse_sample_rate(value: &str) -> Result<NonZeroU32, String> {
    value.parse::<NonZeroU32>().ok().filter(|rate| AAC_RATES.contains(&rate.get()))
        .ok_or_else(|| "AAC sample rate must be 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200 or 96000 Hz".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::parse_render;

    #[test]
    fn cli_rejects_invalid_encoder_values_and_conflicting_aac_rates() {
        for (flag, values) in [
            ("--video-max-bitrate", &["0", "5G", "bad"][..]),
            ("--audio-vbr", &["0", "6", "medium"][..]),
            ("--audio-sample-rate", &["0", "12345", "48000.0"][..]),
            ("--audio-channels", &["0", "surround"][..]),
            ("--video-profile", &["auto", "invalid"][..]),
            ("--video-rate-control", &["invalid"][..]),
            ("--video-preset", &["invalid"][..]),
        ] {
            for value in values {
                assert!(
                    parse_render(&[flag, value]).is_err(),
                    "accepted {flag} {value}"
                );
            }
        }
        for (flag, value) in [
            ("--video-usage", "recording"),
            ("--video-max-in-flight-submissions", "1"),
            ("--video-max-references", "2"),
            ("--video-idr-period", "60"),
            ("--video-buffer-seconds", "1"),
        ] {
            assert_eq!(
                parse_render(&[flag, value]).unwrap_err().kind(),
                clap::error::ErrorKind::UnknownArgument
            );
        }
        assert!(parse_render(&["--audio-vbr", "3", "--audio-bitrate", "128K"]).is_err());
        for quality in 1..=5 {
            let options = parse_render(&["--audio-vbr", &quality.to_string()]).unwrap();
            assert_eq!(options.audio_encoder.audio_vbr, Some(quality));
        }
        for rate in AAC_RATES {
            assert_eq!(
                parse_render(&["--audio-sample-rate", &rate.to_string()])
                    .unwrap()
                    .audio_encoder
                    .audio_sample_rate
                    .unwrap()
                    .get(),
                rate,
            );
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    fn incompatible_video_controls_fail_before_opening_input_or_gpu() {
        for args in [
            vec!["--video-max-bitrate", "4M"],
            vec!["--video-rate-control", "cbr", "--video-max-bitrate", "8M"],
            vec![
                "--video-rate-control",
                "disabled",
                "--video-max-bitrate",
                "8M",
            ],
            vec![
                "--video-rate-control",
                "encoder-default",
                "--video-max-bitrate",
                "8M",
            ],
        ] {
            let options = parse_render(&args).unwrap();
            let error = crate::export::render_song(options, None).unwrap_err();
            assert!(error.starts_with("--video-"), "{error}");
        }
    }
}
