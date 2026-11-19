//! Approximate file-size budgeting for a single hardware encoding pass.

use super::Bitrate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetSize(u64);

impl TargetSize {
    pub fn bytes(self) -> u64 {
        self.0
    }

    /// Reserve 2% (at least 16 KiB) for MP4 metadata and encoder variation.
    /// Audio includes AAC priming/padding, and video includes the last partial frame.
    pub fn video_bitrate(self, video_seconds: f64, audio_bytes: u64) -> Result<Bitrate, String> {
        if !video_seconds.is_finite() || video_seconds <= 0.0 {
            return Err(
                "Cannot calculate --target-size bitrate without a finite positive duration".into(),
            );
        }
        let reserve = self.0.div_ceil(50).max(16 * 1024);
        let video_bytes = self.0.checked_sub(reserve).and_then(|bytes| bytes.checked_sub(audio_bytes))
            .filter(|&bytes| bytes > 0)
            .ok_or("--target-size is too small for the audio and MP4 overhead; increase the size or lower --audio-bitrate")?;
        let bitrate = (video_bytes as f64 * 8.0 / video_seconds).floor();
        if !(1.0..=f64::from(u32::MAX)).contains(&bitrate) {
            return Err("--target-size requires a video bitrate outside 1–4294967295 bits/s; change the size or --audio-bitrate".into());
        }
        Ok(Bitrate(bitrate as u32))
    }
}

impl std::str::FromStr for TargetSize {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim().to_ascii_lowercase();
        let (number, multiplier) = [
            ("kib", 1u64 << 10),
            ("mib", 1 << 20),
            ("gib", 1 << 30),
            ("kb", 1_000),
            ("mb", 1_000_000),
            ("gb", 1_000_000_000),
            ("b", 1),
            ("k", 1_000),
            ("m", 1_000_000),
            ("g", 1_000_000_000),
        ]
        .into_iter()
        .find_map(|(suffix, multiplier)| {
            value
                .strip_suffix(suffix)
                .map(|number| (number.trim(), multiplier))
        })
        .unwrap_or((&value, 1));
        let invalid = "Target size must be a positive byte count fitting u64, or a size such as 100MB or 100MiB";
        let bytes = if let Ok(integer) = number.parse::<u64>() {
            integer.checked_mul(multiplier).ok_or(invalid)?
        } else {
            let bytes = (number.parse::<f64>().map_err(|_| invalid)? * multiplier as f64).round();
            if !bytes.is_finite() || bytes < 1.0 || bytes >= u64::MAX as f64 {
                return Err(invalid.into());
            }
            bytes as u64
        };
        if bytes == 0 {
            return Err(invalid.into());
        }
        Ok(Self(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::parse_render;

    #[test]
    fn target_size_parses_units_and_conflicts_with_explicit_rate_controls() {
        for (value, bytes) in [
            ("100MB", 100_000_000),
            ("100MiB", 104_857_600),
            ("2.5M", 2_500_000),
            ("1gb", 1_000_000_000),
            ("0.5GiB", 536_870_912),
            ("16KB", 16_000),
            ("16KiB", 16_384),
            ("123B", 123),
            ("123", 123),
            ("18446744073709551615", u64::MAX),
        ] {
            let options = parse_render(&["--target-size", value]).unwrap();
            assert_eq!(options.target_size.unwrap().bytes(), bytes);
            assert_eq!(options.audio_bitrate.bits_per_second(), 192000);
        }
        for invalid in [
            "0",
            "0MB",
            "-1",
            "NaN",
            "inf",
            "1e999",
            "no",
            "1TB",
            "18446744073709551616",
            "18446744073709551615GB",
        ] {
            assert!(
                parse_render(&["--target-size", invalid]).is_err(),
                "accepted {invalid}"
            );
        }
        for (flag, value) in [
            ("--video-bitrate", "5M"),
            ("--video-max-bitrate", "10M"),
            ("--video-rate-control", "vbr"),
            ("--audio-vbr", "3"),
        ] {
            assert_eq!(
                parse_render(&["--target-size", "100MB", flag, value])
                    .unwrap_err()
                    .kind(),
                clap::error::ErrorKind::ArgumentConflict
            );
        }
        assert!(
            parse_render(&[
                "--target-size",
                "100MB",
                "--audio-bitrate",
                "128K",
                "--resolution",
                "1280x720",
                "--fps",
                "30"
            ])
            .is_ok()
        );
    }

    #[test]
    fn budget_accounts_for_audio_duration_and_overhead_without_overflow() {
        let size: TargetSize = "100MB".parse().unwrap();
        let audio_bytes = 192000 * 200 / 8;
        assert_eq!(
            size.video_bitrate(200.0, audio_bytes)
                .unwrap()
                .bits_per_second(),
            3_728_000
        );
        assert_eq!(
            size.video_bitrate(200.0, audio_bytes / 2)
                .unwrap()
                .bits_per_second(),
            3_824_000
        );
        assert!(
            size.video_bitrate(400.0, audio_bytes * 2)
                .unwrap()
                .bits_per_second()
                < 3_728_000
        );
        for seconds in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(size.video_bitrate(seconds, audio_bytes).is_err());
        }
        assert!(TargetSize(16 * 1024).video_bitrate(1.0, 0).is_err());
        assert!(TargetSize(32 * 1024).video_bitrate(1.0, 16 * 1024).is_err());
        assert!(size.video_bitrate(f64::MIN_POSITIVE, 0).is_err());
        assert!(size.video_bitrate(f64::MAX, 0).is_err());
        assert!(TargetSize(u64::MAX).video_bitrate(1.0, 0).is_err());
    }
}
