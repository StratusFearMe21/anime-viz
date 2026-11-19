//! Encoder controls compatible with the GPU NV12 conversion and MP4 container.

use clap::{Args, ValueEnum};
use std::{num::NonZeroU32, time::Duration};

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
    /// VBR/CBR buffer duration in seconds (default: 2; minimum: 0.001).
    #[arg(long, value_parser = parse_buffer_seconds, value_name = "SECONDS", help_heading = "Video encoding")]
    pub video_buffer_seconds: Option<Duration>,
    /// Frames between IDR keyframes; omitted uses the encoder's preferred period.
    #[arg(long, value_name = "FRAMES", help_heading = "Video encoding")]
    pub video_idr_period: Option<NonZeroU32>,
    /// P-frame reference limit; omitted uses the device maximum. Ignored on macOS.
    #[arg(long, value_name = "COUNT", help_heading = "Video encoding")]
    pub video_max_references: Option<NonZeroU32>,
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
    /// Encoder content/usage hint.
    #[arg(
        long,
        value_enum,
        default_value = "default",
        value_name = "USAGE",
        help_heading = "Video encoding"
    )]
    pub video_usage: VideoUsage,
    /// Maximum video submissions in flight (1-3).
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=3), value_name = "COUNT", help_heading = "Video encoding")]
    pub video_max_in_flight_submissions: u32,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VideoUsage {
    Default,
    Transcoding,
    Streaming,
    Recording,
    Conferencing,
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
            VideoRateControl::Disabled | VideoRateControl::EncoderDefault
                if self.video_buffer_seconds.is_some() =>
            {
                return Err(
                    "--video-buffer-seconds requires --video-rate-control vbr or cbr".into(),
                );
            }
            _ => {}
        }
        Ok(())
    }
}

fn parse_buffer_seconds(value: &str) -> Result<Duration, String> {
    let seconds = value
        .parse::<f64>()
        .map_err(|_| "Buffer duration must be a number of seconds")?;
    let duration = Duration::try_from_secs_f64(seconds)
        .map_err(|_| "Buffer duration must be finite and positive")?;
    // Vulkan represents this duration as an unsigned 32-bit millisecond count.
    if !(1..=u128::from(u32::MAX)).contains(&duration.as_millis()) {
        return Err("Buffer duration must be between 0.001 and 4294967.295 seconds".into());
    }
    Ok(duration)
}

#[derive(Args, Debug, Default)]
pub struct AudioEncoderOptions {
    /// AAC VBR quality, 1 (very low) to 5 (very high); omitted uses CBR.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=5), conflicts_with = "audio_bitrate", value_name = "QUALITY", help_heading = "Audio encoding")]
    pub audio_vbr: Option<u8>,
    /// Resample audio to this AAC rate in Hz; omitted preserves supported rates <=48 kHz.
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
            ("--video-idr-period", &["0", "-1", "4294967296"][..]),
            ("--video-max-references", &["0", "-1"][..]),
            ("--video-max-in-flight-submissions", &["0", "4"][..]),
            (
                "--video-buffer-seconds",
                &["0", "0.0009", "-1", "NaN", "inf", "4294968", "1e100"][..],
            ),
            ("--video-max-bitrate", &["0", "5G", "bad"][..]),
            ("--audio-vbr", &["0", "6", "medium"][..]),
            ("--audio-sample-rate", &["0", "12345", "48000.0"][..]),
            ("--audio-channels", &["0", "surround"][..]),
            ("--video-profile", &["auto", "invalid"][..]),
            ("--video-rate-control", &["invalid"][..]),
            ("--video-preset", &["invalid"][..]),
            ("--video-usage", &["invalid"][..]),
        ] {
            for value in values {
                assert!(
                    parse_render(&[flag, value]).is_err(),
                    "accepted {flag} {value}"
                );
            }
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
                "--video-buffer-seconds",
                "1",
            ],
            vec![
                "--video-rate-control",
                "encoder-default",
                "--video-buffer-seconds",
                "1",
            ],
        ] {
            let options = parse_render(&args).unwrap();
            let error = crate::export::render_song(options, None).unwrap_err();
            assert!(error.starts_with("--video-"), "{error}");
        }
    }
}
