//! Hardware H.264 encoding and streaming MP4 writing, with bounded frame memory.

use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Seek, Write},
    num::NonZeroU32,
    path::Path,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use bevy::render::{
    render_resource::{WgpuFeatures, WgpuLimits},
    renderer::{RenderAdapter, RenderAdapterInfo, RenderDevice, RenderInstance, RenderQueue},
    settings::RenderCreation,
};
use gpu_video::{
    EncodeTexture, EncodedOutputChunk, InputFrame, VideoAdapterExt, VideoDevice, VideoDeviceExt,
    WgpuTexturesEncoderH264,
    parameters::{
        ColorRange, ColorSpace, EncoderParametersH264, EncoderPreset, EncoderUsage, ProfileH264,
        RateControl, VideoDeviceDescriptor, VideoParameters,
    },
};
use mp4::{AvcConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig};

use crate::export::{
    RenderOptions,
    options::{VideoPreset, VideoProfile, VideoRateControl, VideoUsage},
};

fn encoder_parameters(
    options: &RenderOptions,
    preferred_profile: ProfileH264,
) -> Result<EncoderParametersH264, String> {
    let settings = &options.video_encoder;
    settings.validate(options.video_bitrate)?;
    let bitrate = u64::from(options.video_bitrate.bits_per_second());
    let virtual_buffer_size = settings
        .video_buffer_seconds
        .unwrap_or(Duration::from_secs(2));
    let rate_control = match settings.video_rate_control {
        VideoRateControl::Vbr => RateControl::VariableBitrate {
            average_bitrate: bitrate,
            max_bitrate: settings
                .video_max_bitrate
                .map_or(bitrate * 2, |rate| u64::from(rate.bits_per_second())),
            virtual_buffer_size,
        },
        VideoRateControl::Cbr => RateControl::ConstantBitrate {
            bitrate,
            virtual_buffer_size,
        },
        VideoRateControl::Disabled => RateControl::Disabled,
        VideoRateControl::EncoderDefault => RateControl::EncoderDefault,
    };
    let profile = match settings.video_profile {
        Some(VideoProfile::Baseline) => ProfileH264::Baseline,
        Some(VideoProfile::Main) => ProfileH264::Main,
        Some(VideoProfile::High) => ProfileH264::High,
        None => preferred_profile,
    };
    let mut output_parameters =
        VideoDevice::encoder_output_parameters_high_quality(profile, rate_control);
    output_parameters.idr_period = settings.video_idr_period;
    output_parameters.max_references = settings.video_max_references;
    output_parameters.preset = match settings.video_preset {
        VideoPreset::HighQuality => EncoderPreset::HighQuality,
        VideoPreset::Balanced => EncoderPreset::Balanced,
        VideoPreset::LowLatency => EncoderPreset::LowLatency,
    };
    output_parameters.usage_flags = Some(match settings.video_usage {
        VideoUsage::Default => EncoderUsage::Default,
        VideoUsage::Transcoding => EncoderUsage::Transcoding,
        VideoUsage::Streaming => EncoderUsage::Streaming,
        VideoUsage::Recording => EncoderUsage::Recording,
        VideoUsage::Conferencing => EncoderUsage::Conferencing,
    });
    // MP4 stores SPS/PPS separately; these tags must match the GPU converter.
    output_parameters.inline_stream_params = Some(false);
    output_parameters.color_space = Some(ColorSpace::BT709);
    output_parameters.color_range = Some(ColorRange::Limited);
    Ok(EncoderParametersH264 {
        input_parameters: VideoParameters {
            width: NonZeroU32::new(options.resolution.width).ok_or("Zero video width")?,
            height: NonZeroU32::new(options.resolution.height).ok_or("Zero video height")?,
            target_framerate: options.fps.into(),
        },
        output_parameters,
        max_in_flight_submissions: Some(settings.video_max_in_flight_submissions),
    })
}

// VideoToolbox shares Metal-backed pixel-buffer planes with wgpu on macOS.
// Linux/Windows retain Vulkan Video and its video-capable queues.
const VIDEO_BACKENDS: wgpu::Backends = if cfg!(target_os = "macos") {
    wgpu::Backends::METAL
} else {
    wgpu::Backends::VULKAN
};
const VIDEO_ENCODER: &str = if cfg!(target_os = "macos") {
    "Metal/VideoToolbox"
} else {
    "Vulkan Video"
};

/// Register a video-capable device first, then give its exact wgpu objects to Bevy.
/// Vulkan needs video queues; Metal needs the device registered with VideoToolbox.
pub(super) struct VideoContext {
    pub device: VideoDevice,
    pub queue: RenderQueue,
    pub render_creation: RenderCreation,
}

impl VideoContext {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: VIDEO_BACKENDS,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = bevy::tasks::block_on(instance.enumerate_adapters(VIDEO_BACKENDS))
            .into_iter()
            .find(|adapter| {
                adapter.video_adapter_info().is_some_and(|info| info.encode_capabilities.h264.is_some())
            })
            .ok_or_else(|| {
                let mut message = format!("No GPU exposes {VIDEO_ENCODER} H.264 encoding support");
                if VIDEO_BACKENDS == wgpu::Backends::VULKAN
                    && std::env::var_os("MESA_VK_DEVICE_SELECT").is_some()
                {
                    message.push_str("; MESA_VK_DEVICE_SELECT may hide a capable adapter. Select your encoding GPU, and enable the driver's video support if needed");
                }
                message
            })?;
        eprintln!(
            "Render and video adapter: {} ({VIDEO_ENCODER})",
            adapter.get_info().name
        );
        let (device, queue) = adapter
            .request_device_with_video_support(&VideoDeviceDescriptor {
                wgpu_features: WgpuFeatures::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
                wgpu_limits: WgpuLimits::default(),
                ..Default::default()
            })
            .map_err(|error| format!("Create shared render/video device: {error}"))?;
        let video_device = device
            .video()
            .map_err(|error| format!("Initialize video device: {error}"))?;
        let queue = RenderQueue::new(queue);
        let render_creation = RenderCreation::manual(
            RenderDevice::from(device),
            queue.clone(),
            RenderAdapterInfo::new(adapter.get_info()),
            RenderAdapter::new(adapter),
            RenderInstance::new(instance),
        );
        Ok(Self {
            device: video_device,
            queue,
            render_creation,
        })
    }
}

pub(super) struct VideoEncoder {
    encoder: WgpuTexturesEncoderH264,
    writer: Mp4Writer<BufWriter<File>>,
    chunks: Receiver<EncodedOutputChunk<Vec<u8>>>,
    written: u64,
}

impl VideoEncoder {
    pub fn new(
        path: &Path,
        options: &RenderOptions,
        movie_timescale: u32,
        device: &VideoDevice,
        queue: &RenderQueue,
    ) -> Result<Self, String> {
        let preferred_profile = device
            .encoder_output_parameters_h264_high_quality(RateControl::EncoderDefault)
            .map_err(|error| format!("Configure H.264 encoder: {error}"))?
            .profile;
        let parameters = encoder_parameters(options, preferred_profile)?;
        let (sender, chunks) = mpsc::channel();
        let encoder = device
            .create_wgpu_textures_encoder_h264(queue, parameters, move |chunk| {
                let _ = sender.send(chunk);
            })
            .map_err(|error| format!("Create H.264 texture encoder: {error}"))?;
        let sps = encoder
            .sps()
            .map_err(|error| format!("Read H.264 SPS: {error}"))?;
        let pps = encoder
            .pps()
            .map_err(|error| format!("Read H.264 PPS: {error}"))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| error.to_string())?;
        let mut writer = Mp4Writer::write_start(
            BufWriter::new(file),
            &Mp4Config {
                major_brand: "isom".parse().unwrap(),
                minor_version: 512,
                compatible_brands: vec!["isom".parse().unwrap(), "avc1".parse().unwrap()],
                timescale: movie_timescale,
            },
        )
        .map_err(|error| error.to_string())?;
        let mut track = TrackConfig::from(AvcConfig {
            width: options.resolution.width as u16,
            height: options.resolution.height as u16,
            seq_param_set: parameter_set(&sps, 7)?,
            pic_param_set: parameter_set(&pps, 8)?,
        });
        track.timescale = options.fps;
        writer
            .add_track(&track)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            encoder,
            writer,
            chunks,
            written: 0,
        })
    }

    pub fn input_texture(&mut self) -> Result<EncodeTexture, String> {
        self.encoder
            .input_texture()
            .map_err(|error| format!("Acquire encoder texture: {error}"))
    }

    pub fn encode(&mut self, texture: EncodeTexture, frame: u64) -> Result<(), String> {
        self.encoder
            .encode(
                InputFrame {
                    data: texture,
                    pts: Some(frame),
                },
                frame == 0,
            )
            .map_err(|error| format!("Encode GPU frame {frame}: {error}"))?;
        write_ready_chunks(&mut self.writer, &self.chunks, &mut self.written)
    }

    pub fn finish(mut self, expected: u64, audio: super::audio::SongAudio) -> Result<(), String> {
        // Completion callbacks can lag behind submission. Flush before draining
        // the final chunks and checking counts or writing the MP4 header.
        self.encoder
            .flush()
            .map_err(|error| format!("Flush H.264 encoder: {error}"))?;
        write_ready_chunks(&mut self.writer, &self.chunks, &mut self.written)?;
        if self.written != expected {
            return Err(format!(
                "Encoder produced {} of {expected} frames",
                self.written
            ));
        }
        let audio_frames = audio.frames();
        let audio_delay = audio.delay()?;
        audio.write_track(&mut self.writer, 2)?;
        self.writer
            .write_end()
            .map_err(|error| format!("Finalize MP4: {error}"))?;
        let file = self
            .writer
            .into_writer()
            .into_inner()
            .map_err(|error| format!("Flush MP4: {error}"))?;
        super::audio::trim_encoder_delay(file, audio_frames, audio_delay)
    }
}

fn write_ready_chunks<W: Write + Seek>(
    writer: &mut Mp4Writer<W>,
    chunks: &Receiver<EncodedOutputChunk<Vec<u8>>>,
    written: &mut u64,
) -> Result<(), String> {
    while let Ok(chunk) = chunks.try_recv() {
        if chunk.pts != Some(*written) {
            return Err(format!(
                "Unexpected H.264 timestamp {:?}, expected {written}",
                chunk.pts
            ));
        }
        writer
            .write_sample(
                1,
                &Mp4Sample {
                    start_time: *written,
                    duration: 1,
                    rendering_offset: 0,
                    is_sync: chunk.is_keyframe,
                    bytes: annex_b_to_avcc(&chunk.data)?.into(),
                },
            )
            .map_err(|error| format!("Write MP4 frame: {error}"))?;
        *written += 1;
    }
    Ok(())
}

/// Annex B uses 3/4-byte start codes; MP4 AVC samples use big-endian NAL lengths.
fn nals(data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        let length = if data[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if data[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        starts.push((i, i + length));
        i += length;
    }
    if starts.is_empty() || data[..starts[0].0].iter().any(|&byte| byte != 0) {
        return Err("Invalid Annex B H.264 data".into());
    }
    let mut result = Vec::with_capacity(starts.len());
    for (index, &(_, start)) in starts.iter().enumerate() {
        let mut end = starts.get(index + 1).map_or(data.len(), |next| next.0);
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end <= start {
            return Err("Empty H.264 NAL unit".into());
        }
        result.push(&data[start..end]);
    }
    Ok(result)
}

fn parameter_set(data: &[u8], kind: u8) -> Result<Vec<u8>, String> {
    nals(data)?
        .into_iter()
        .find(|nal| nal[0] & 0x1f == kind)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| format!("Missing H.264 parameter set {kind}"))
}

fn annex_b_to_avcc(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut result = Vec::with_capacity(data.len());
    for nal in nals(data)? {
        if matches!(nal[0] & 0x1f, 7..=9) {
            continue;
        }
        let length = u32::try_from(nal.len()).map_err(|_| "H.264 NAL is too large")?;
        result.extend_from_slice(&length.to_be_bytes());
        result.extend_from_slice(nal);
    }
    if result.is_empty() {
        return Err("H.264 chunk contains no picture data".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::parse_render;
    use std::io::Cursor;

    #[test]
    fn cli_video_controls_reach_encoder_parameters_and_preserve_container_constraints() {
        let defaults = encoder_parameters(&parse_render(&[]).unwrap(), ProfileH264::Main).unwrap();
        assert!(matches!(
            defaults.output_parameters.profile,
            ProfileH264::Main
        ));
        assert!(matches!(
            defaults.output_parameters.preset,
            EncoderPreset::HighQuality
        ));
        assert!(matches!(
            defaults.output_parameters.usage_flags,
            Some(EncoderUsage::Default)
        ));
        assert!(defaults.output_parameters.idr_period.is_none());
        assert!(defaults.output_parameters.max_references.is_none());
        assert_eq!(defaults.max_in_flight_submissions, Some(3));
        let RateControl::VariableBitrate {
            average_bitrate,
            max_bitrate,
            virtual_buffer_size,
        } = defaults.output_parameters.rate_control
        else {
            panic!("VBR default")
        };
        assert_eq!(
            (average_bitrate, max_bitrate, virtual_buffer_size),
            (5_000_000, 10_000_000, Duration::from_secs(2))
        );

        let options = parse_render(&[
            "--resolution",
            "1280x720",
            "--fps",
            "30",
            "--video-bitrate",
            "8M",
            "--video-max-bitrate",
            "12M",
            "--video-buffer-seconds",
            "1.25",
            "--video-profile",
            "baseline",
            "--video-preset",
            "balanced",
            "--video-usage",
            "recording",
            "--video-idr-period",
            "48",
            "--video-max-references",
            "2",
            "--video-max-in-flight-submissions",
            "1",
        ])
        .unwrap();
        let params = encoder_parameters(&options, ProfileH264::High).unwrap();
        assert_eq!(
            (
                params.input_parameters.width.get(),
                params.input_parameters.height.get()
            ),
            (1280, 720)
        );
        assert_eq!(params.input_parameters.target_framerate.numerator, 30);
        assert_eq!(
            params.input_parameters.target_framerate.denominator.get(),
            1
        );
        assert_eq!(params.max_in_flight_submissions, Some(1));
        let output = params.output_parameters;
        assert!(matches!(output.profile, ProfileH264::Baseline));
        assert!(matches!(output.preset, EncoderPreset::Balanced));
        assert!(matches!(output.usage_flags, Some(EncoderUsage::Recording)));
        assert_eq!(output.idr_period.unwrap().get(), 48);
        assert_eq!(output.max_references.unwrap().get(), 2);
        let RateControl::VariableBitrate {
            average_bitrate,
            max_bitrate,
            virtual_buffer_size,
        } = output.rate_control
        else {
            panic!("VBR")
        };
        assert_eq!(
            (average_bitrate, max_bitrate, virtual_buffer_size),
            (8_000_000, 12_000_000, Duration::from_millis(1250))
        );
        assert_eq!(output.inline_stream_params, Some(false));
        assert_eq!(output.color_space, Some(ColorSpace::BT709));
        assert_eq!(output.color_range, Some(ColorRange::Limited));

        let options = parse_render(&[
            "--video-rate-control",
            "cbr",
            "--video-bitrate",
            "6M",
            "--video-buffer-seconds",
            "0.5",
            "--video-preset",
            "low-latency",
            "--video-profile",
            "main",
            "--video-usage",
            "streaming",
        ])
        .unwrap();
        let output = encoder_parameters(&options, ProfileH264::High)
            .unwrap()
            .output_parameters;
        assert!(
            matches!(output.rate_control, RateControl::ConstantBitrate { bitrate: 6_000_000, virtual_buffer_size } if virtual_buffer_size == Duration::from_millis(500))
        );
        assert!(matches!(output.preset, EncoderPreset::LowLatency));
        assert!(matches!(output.profile, ProfileH264::Main));
        assert!(matches!(output.usage_flags, Some(EncoderUsage::Streaming)));
        for mode in ["disabled", "encoder-default"] {
            let options = parse_render(&["--video-rate-control", mode]).unwrap();
            let output = encoder_parameters(&options, ProfileH264::High)
                .unwrap()
                .output_parameters;
            assert!(matches!(
                (mode, output.rate_control),
                ("disabled", RateControl::Disabled)
                    | ("encoder-default", RateControl::EncoderDefault)
            ));
        }
    }

    #[test]
    fn delayed_encoder_chunks_keep_mp4_timestamps_counts_and_keyframes() {
        let config = Mp4Config {
            major_brand: "isom".parse().unwrap(),
            minor_version: 512,
            compatible_brands: vec!["isom".parse().unwrap(), "avc1".parse().unwrap()],
            timescale: 48000,
        };
        let mut writer = Mp4Writer::write_start(Cursor::new(Vec::new()), &config).unwrap();
        let mut track = TrackConfig::from(AvcConfig {
            width: 16,
            height: 16,
            seq_param_set: vec![0x67, 0x64, 0, 0x1f],
            pic_param_set: vec![0x68, 23],
        });
        track.timescale = 24;
        writer.add_track(&track).unwrap();
        let (sender, chunks) = mpsc::channel();
        let mut written = 0;
        write_ready_chunks(&mut writer, &chunks, &mut written).unwrap();
        assert_eq!(written, 0);
        let chunk = |pts| EncodedOutputChunk {
            data: vec![0, 0, 1, if pts == Some(0) { 0x65 } else { 0x41 }, 9],
            pts,
            is_keyframe: pts == Some(0),
        };
        sender.send(chunk(Some(0))).unwrap();
        write_ready_chunks(&mut writer, &chunks, &mut written).unwrap();
        assert_eq!(written, 1);
        // The last callbacks may arrive only during the encoder's final flush.
        sender.send(chunk(Some(1))).unwrap();
        sender.send(chunk(Some(2))).unwrap();
        drop(sender);
        write_ready_chunks(&mut writer, &chunks, &mut written).unwrap();
        assert_eq!(written, 3);
        writer.write_end().unwrap();
        let data = writer.into_writer().into_inner();
        let mut reader =
            mp4::Mp4Reader::read_header(Cursor::new(&data), data.len() as u64).unwrap();
        assert_eq!(reader.sample_count(1).unwrap(), 3);
        for frame in 0..3 {
            let sample = reader.read_sample(1, frame + 1).unwrap().unwrap();
            assert_eq!(sample.start_time, u64::from(frame));
            assert_eq!(sample.duration, 1);
            assert_eq!(sample.rendering_offset, 0);
            assert_eq!(sample.is_sync, frame == 0);
            assert_eq!(sample.bytes[..4], 2u32.to_be_bytes());
        }
        for invalid in [None, Some(2), Some(4)] {
            let (sender, chunks) = mpsc::channel();
            sender.send(chunk(invalid)).unwrap();
            let mut writer = Mp4Writer::write_start(Cursor::new(Vec::new()), &config).unwrap();
            assert!(
                write_ready_chunks(&mut writer, &chunks, &mut written)
                    .unwrap_err()
                    .contains("timestamp")
            );
            assert_eq!(written, 3);
        }
    }

    #[test]
    fn avcc_preserves_nals_with_mixed_start_codes_and_removes_inline_headers() {
        let stream = [
            0, 0, 0, 1, 0x67, 42, 0, 0, 1, 0x68, 23, 0, 0, 1, 0x65, 9, 0, 0, 3, 1, 0, 0, 0, 1,
            0x06, 7,
        ];
        assert_eq!(parameter_set(&stream, 7).unwrap(), [0x67, 42]);
        assert_eq!(parameter_set(&stream, 8).unwrap(), [0x68, 23]);
        assert_eq!(
            annex_b_to_avcc(&stream).unwrap(),
            [0, 0, 0, 6, 0x65, 9, 0, 0, 3, 1, 0, 0, 0, 2, 0x06, 7]
        );
        for bad in [&[][..], &[1, 2, 3], &[0, 0, 1], &[0, 0, 1, 0, 0, 1, 0x65]] {
            assert!(annex_b_to_avcc(bad).is_err());
        }
    }
}
