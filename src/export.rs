//! MP4 render command options and the clock shared with the visual systems.

use bevy::prelude::{Entity, Resource};
use clap::Args;
use std::path::PathBuf;

mod options;
use options::{AudioEncoderOptions, VideoEncoderOptions};
mod size;
use size::TargetSize;

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
mod gpu;

#[derive(Args, Debug)]
pub struct RenderOptions {
    /// Audio file; a same-basename MIDI companion supplies note visuals.
    pub file: PathBuf,
    /// Render the selected Smart Mix from the recording's comparison scores.
    #[arg(long)]
    pub smart_mix: bool,
    /// Output dimensions in pixels (even WIDTHxHEIGHT).
    #[arg(long, default_value = "1920x1080")]
    pub resolution: Resolution,
    /// Output frames per second.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=240))]
    pub fps: u32,
    /// Approximate total MP4 size (e.g. 100MB or 100MiB); calculates the video bitrate.
    #[arg(long, value_name = "SIZE", conflicts_with_all = ["video_bitrate", "video_rate_control", "video_max_bitrate", "audio_vbr"])]
    pub target_size: Option<TargetSize>,
    /// AAC bitrate in bits/s; decimal K/M/G suffixes are accepted (e.g. 192K).
    #[arg(
        long,
        default_value = "192K",
        value_name = "BITRATE",
        help_heading = "Audio encoding"
    )]
    pub audio_bitrate: Bitrate,
    /// H.264 target bitrate in bits/s; decimal K/M/G suffixes are accepted (e.g. 5M).
    #[arg(
        long,
        default_value = "5M",
        value_name = "BITRATE",
        help_heading = "Video encoding"
    )]
    pub video_bitrate: Bitrate,
    #[command(flatten)]
    pub video_encoder: VideoEncoderOptions,
    #[command(flatten)]
    pub audio_encoder: AudioEncoderOptions,
    /// Destination MP4, replaced only after a successful export.
    #[arg(short, long, default_value = "out.mp4")]
    pub output: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bitrate(u32);

impl Bitrate {
    pub fn bits_per_second(self) -> u32 {
        self.0
    }
}

impl std::str::FromStr for Bitrate {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (number, multiplier) = match value.as_bytes().last() {
            Some(b'k' | b'K') => (&value[..value.len() - 1], 1_000.0),
            Some(b'M') => (&value[..value.len() - 1], 1_000_000.0),
            Some(b'G') => (&value[..value.len() - 1], 1_000_000_000.0),
            _ => (value, 1.0),
        };
        let bitrate = number
            .parse::<f64>()
            .map_err(|_| "Bitrate must be bits/s or a value such as 192K or 5M")?
            * multiplier;
        let rounded = bitrate.round();
        if !bitrate.is_finite() || rounded < 1.0 || rounded > f64::from(u32::MAX) {
            return Err("Bitrate must be finite and between 1 and 4294967295 bits/s".into());
        }
        Ok(Self(rounded as u32))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl std::str::FromStr for Resolution {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (width, height) = value
            .split_once(['x', 'X'])
            .ok_or("Resolution must be WIDTHxHEIGHT, for example 1920x1080")?;
        let resolution = Self {
            width: width.parse().map_err(|_| "Invalid resolution width")?,
            height: height.parse().map_err(|_| "Invalid resolution height")?,
        };
        if [resolution.width, resolution.height]
            .iter()
            .any(|value| !(2..=16384).contains(value) || value % 2 != 0)
        {
            return Err("Resolution dimensions must be even and between 2 and 16384".into());
        }
        Ok(resolution)
    }
}

/// Exact input to the shared playback clock; native playback requires sink acknowledgement.
#[derive(Resource, Default)]
pub(crate) struct ExportClock {
    pub song: Option<Entity>,
    pub seconds: f64,
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub fn render_song(
    options: RenderOptions,
    settings: Option<crate::settings::LoadedSettings>,
) -> Result<(), String> {
    gpu::render_song(options, settings)
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn render_song(
    _options: RenderOptions,
    _settings: Option<crate::settings::LoadedSettings>,
) -> Result<(), String> {
    Err("MP4 export requires macOS (Metal/VideoToolbox), Linux or Windows (Vulkan Video)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    pub(super) fn parse_render(args: &[&str]) -> Result<RenderOptions, clap::Error> {
        let cli = crate::Cli::try_parse_from(
            ["oscili", "render", "song.wav"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let Some(crate::Command::Render(options)) = cli.command else {
            unreachable!("render subcommand")
        };
        Ok(options)
    }

    #[test]
    fn bitrates_accept_decimal_ffmpeg_units_and_reject_invalid_values() {
        for (value, expected) in [
            ("192K", 192000),
            ("128k", 128000),
            ("5M", 5000000),
            ("2.5M", 2500000),
            ("1G", 1000000000),
            ("256000", 256000),
        ] {
            assert_eq!(
                value.parse::<Bitrate>().unwrap().bits_per_second(),
                expected
            );
        }
        for value in [
            "", "0", "0K", "-1", "NaN", "inf", "1e999", "5G", "5MB", "128kbps", "2.5m", "1g", "no",
        ] {
            assert!(value.parse::<Bitrate>().is_err(), "accepted {value}");
        }
    }
}
