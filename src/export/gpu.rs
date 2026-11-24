//! Offline frame stepping on a shared hardware encoder / Bevy render device.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(test)]
use super::Bitrate;
use super::{ExportClock, RenderOptions, Resolution};
use bevy::{
    app::PluginsState,
    camera::RenderTarget,
    prelude::*,
    render::{
        RenderPlugin, pipelined_rendering::PipelinedRenderingPlugin, settings::RenderCreation,
    },
    time::TimeUpdateStrategy,
    window::{ExitCondition, WindowResolution},
    winit::WinitPlugin,
};
use bevy_egui::EguiGlobalSettings;

use crate::{
    background::PitchBackgroundPlugin,
    bloom::SceneBloomPlugin,
    dancer::DancerPlugin,
    midi::{self, MidiSequence},
    midi_playback::{MidiPlayback, MidiPlaybackData, MidiPlaybackPlugin},
    mu_twin::MuTwinPlugin,
    player::MusicPlayer,
    scene_theme::SceneThemePlugin,
    settings::{LoadedSettings, VisualSettingsPlugin},
    visualizer::VisualizerPlugin,
};

#[path = "audio.rs"]
mod audio;
#[path = "capture.rs"]
mod capture;
#[path = "encoder.rs"]
mod encoder;
#[path = "mux.rs"]
mod mux;

pub(super) fn render_song(
    mut options: RenderOptions,
    settings: Option<LoadedSettings>,
) -> Result<(), String> {
    options.video_encoder.validate(options.video_bitrate)?;
    let source = options
        .file
        .canonicalize()
        .map_err(|error| format!("Open {}: {error}", options.file.display()))?;
    let output = output_path(&options.output, &source)?;
    let audio = audio::SongAudio::load(&source, options.audio_bitrate, &options.audio_encoder)?;
    let duration = audio.duration();
    let frames = frame_count(duration, options.fps);
    if let Some(target) = options.target_size {
        options.video_bitrate = target.video_bitrate(
            frames as f64 / f64::from(options.fps),
            audio.estimated_cbr_bytes()?,
        )?;
        eprintln!(
            "Target MP4 size: {} bytes (approximate); calculated H.264 target: {} bits/s",
            target.bytes(),
            options.video_bitrate.bits_per_second()
        );
    }
    let sequence = match midi::load_companion(&source) {
        Ok(Some(companion)) => companion.sequence,
        Ok(None) => {
            eprintln!("No MIDI companion; rendering audio-only visuals.");
            MidiSequence::default()
        }
        Err(error) => {
            eprintln!("MIDI companion unavailable: {error}; rendering audio-only visuals.");
            MidiSequence::default()
        }
    };
    let temporary = TemporaryExport::new(output.parent().ok_or("Output has no directory")?)?;
    let video = temporary.0.join("video.mp4");
    // Detect unsupported video hardware before building the Bevy scene.
    let context = encoder::VideoContext::new()?;
    let mut encoder = encoder::VideoEncoder::new(
        &video,
        &options,
        audio.sample_rate(),
        &context.device,
        &context.queue,
    )?;
    eprintln!(
        "Rendering {frames} frames at {}x{}, {} FPS to {}",
        options.resolution.width,
        options.resolution.height,
        options.fps,
        output.display()
    );
    eprintln!(
        "Encoding: H.264 {:?}, {} bits/s target; AAC {}",
        options.video_encoder.video_rate_control,
        options.video_bitrate.bits_per_second(),
        options.audio_encoder.audio_vbr.map_or_else(
            || format!("{} bits/s CBR", options.audio_bitrate.bits_per_second()),
            |quality| format!("VBR quality {quality}"),
        )
    );
    let mut app = render_app(options.resolution, context.render_creation, settings);
    let data = if options.smart_mix {
        let mut visual = app
            .world_mut()
            .resource_mut::<crate::settings::VisualSettings>();
        visual.background.scene = crate::settings::SceneStyle::MuTwin;
        let scores =
            crate::mu_twin::comparison::Scores::load(&source, sequence.mu_texture.as_ref());
        let mix = scores.mix(visual.background.smart_mix)?;
        eprintln!(
            "Smart Mix: {} notes ({} shared), {} drums",
            mix.notes, mix.matched, mix.drums
        );
        MidiPlaybackData::new(sequence).with_mu_score(mix.score)
    } else {
        MidiPlaybackData::new(sequence)
    };
    while app.plugins_state() == PluginsState::Adding {
        bevy::tasks::tick_global_task_pools_on_main_thread();
        std::thread::yield_now();
    }
    app.finish();
    app.cleanup();
    let capture = capture::FrameCapture::new(&mut app, options.resolution)?;
    // Startup constructs the scene camera. The virtual primary window
    // supplies logical sizing; only the shared offscreen image is rendered.
    app.update();
    for mut target in app
        .world_mut()
        .query::<&mut RenderTarget>()
        .iter_mut(app.world_mut())
    {
        *target = RenderTarget::Image(capture.image.clone().into());
    }
    // Compile pipelines and upload the embedded dancer before advancing song time.
    for _ in 0..40 {
        app.update();
    }
    let playback = MidiPlayback::from_shared(Arc::new(data));
    let preroll_frames = frame_count(playback.preroll_seconds(), options.fps);
    let song = app.world_mut().spawn(playback).id();
    app.insert_resource(MusicPlayer::for_export(song));
    app.world_mut().resource_mut::<ExportClock>().song = Some(song);
    let frame_delta = Duration::from_secs_f64(1.0 / f64::from(options.fps));
    let progress = video_progress_bar(frames, options.fps, duration);
    // Warm up approaches before zero without adding silence to the output audio.
    // Absolute rational timestamps avoid cumulative Duration rounding drift.
    for step in -(preroll_frames as i64)..frames as i64 {
        if step == 0 {
            // Measure rendering throughput after scene warmup and MIDI preroll.
            progress.reset_elapsed();
        }
        app.world_mut().resource_mut::<ExportClock>().seconds =
            step as f64 / f64::from(options.fps);
        app.insert_resource(TimeUpdateStrategy::ManualDuration(frame_delta));
        let input = (step >= 0).then(|| encoder.input_texture()).transpose()?;
        capture.set_output(
            &mut app,
            input.as_ref().map(|input| input.texture().clone()),
        );
        app.update();
        if app.should_exit().is_some() {
            return Err("Video export interrupted".into());
        }
        if let Some(input) = input {
            capture.finish_frame(&mut app)?;
            encoder.encode(input, step as u64)?;
            progress.inc(1);
        }
    }
    progress.finish_and_clear();
    drop(app);
    encoder.finish(frames, audio)?;
    let progressive = temporary.0.join("progressive.mp4");
    mux::make_progressive(&video, &progressive)?;
    if let Some(target) = options.target_size {
        let bytes = fs::metadata(&progressive)
            .map_err(|error| format!("Read completed export size: {error}"))?
            .len();
        eprintln!(
            "Final MP4 size: {bytes} bytes ({:.1}% of the {}-byte target)",
            bytes as f64 / target.bytes() as f64 * 100.0,
            target.bytes()
        );
    }
    fs::rename(&progressive, &output)
        .map_err(|error| format!("Save {}: {error}", output.display()))?;
    eprintln!("Saved {}", output.display());
    Ok(())
}

fn render_app(
    resolution: Resolution,
    render_creation: RenderCreation,
    settings: Option<LoadedSettings>,
) -> App {
    let mut app = App::new();
    if let Some(settings) = settings {
        app.insert_resource(settings);
    }
    app.insert_resource(ClearColor(Color::BLACK))
        .insert_resource(ExportClock::default())
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
        .init_resource::<EguiGlobalSettings>()
        .add_plugins((
            DefaultPlugins
                .build()
                .disable::<bevy::audio::AudioPlugin>()
                .disable::<WinitPlugin>()
                .disable::<PipelinedRenderingPlugin>()
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        resolution: WindowResolution::new(resolution.width, resolution.height)
                            .with_scale_factor_override(1.0),
                        ..default()
                    }),
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .set(RenderPlugin {
                    render_creation,
                    synchronous_pipeline_compilation: true,
                    ..default()
                }),
            VisualSettingsPlugin,
            SceneBloomPlugin,
            MidiPlaybackPlugin,
            SceneThemePlugin,
            PitchBackgroundPlugin,
            VisualizerPlugin,
            DancerPlugin,
            MuTwinPlugin,
        ));
    // No AudioPlugin, native audio device, egui context, toolbar, or player controls.
    crate::configure_frame_schedules(&mut app);
    app
}

fn frame_count(duration: f64, fps: u32) -> u64 {
    (duration * f64::from(fps)).ceil() as u64
}

fn progress_bar(length: u64, label: &'static str) -> indicatif::ProgressBar {
    let progress = indicatif::ProgressBar::new(length);
    progress.set_style(
        indicatif::ProgressStyle::with_template(
            "{prefix} [{bar:40.cyan/blue}] {pos}/{len} {elapsed_precise} ETA {eta_precise}",
        )
        .expect("valid export progress template"),
    );
    progress.set_prefix(label);
    progress
}

fn video_progress_bar(length: u64, fps: u32, duration: f64) -> indicatif::ProgressBar {
    let progress = indicatif::ProgressBar::new(length);
    progress.set_style(
        indicatif::ProgressStyle::with_template("{prefix} {video_progress} [{wide_bar:.cyan/blue}] {pos}/{len} {elapsed_precise} ETA {eta_precise}")
            .expect("valid video progress template")
            .with_key(
                "video_progress",
                move |state: &indicatif::ProgressState, output: &mut dyn std::fmt::Write| {
                    // A final partial frame ends at the original song duration.
                    let seconds = (state.pos() as f64 / f64::from(fps)).min(duration);
                    let milliseconds = (seconds * 1000.0).round() as u64;
                    let elapsed = state.elapsed().as_secs_f64();
                    let speed = if elapsed > 0.0 { seconds / elapsed } else { 0.0 };
                    let _ = write!(
                        output,
                        "{:02}:{:02}:{:02}.{:03} {speed:.1}× realtime",
                        milliseconds / 3_600_000,
                        milliseconds / 60_000 % 60,
                        milliseconds / 1000 % 60,
                        milliseconds % 1000,
                    );
                },
            ),
    );
    progress.set_prefix("Video");
    progress
}

fn output_path(output: &Path, source: &Path) -> Result<PathBuf, String> {
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        return Err("Output filename must have an .mp4 extension".into());
    }
    if output.canonicalize().is_ok_and(|path| path == source) {
        return Err("Output would overwrite the input song".into());
    }
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = parent
        .canonicalize()
        .map_err(|error| format!("Open output directory: {error}"))?;
    Ok(directory.join(output.file_name().ok_or("Output needs a filename")?))
}

/// All partial artifacts stay beside the output for a final atomic rename.
struct TemporaryExport(PathBuf);

impl TemporaryExport {
    fn new(parent: &Path) -> Result<Self, String> {
        let directory = parent.join(format!(
            ".oscili-render-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&directory).map_err(|error| format!("Create export directory: {error}"))?;
        Ok(Self(directory))
    }
}

impl Drop for TemporaryExport {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        midi::{NoteKind, TimedNote},
        midi_playback::MidiNoteEvent,
    };
    use clap::Parser;

    #[test]
    fn render_cli_defaults_and_custom_options_are_validated() {
        let crate::Command::Render(options) =
            crate::Cli::try_parse_from(["oscili", "render", "song.flac"])
                .unwrap()
                .command
                .unwrap()
        else {
            panic!("render command");
        };
        assert_eq!(
            options.resolution,
            Resolution {
                width: 1920,
                height: 1080
            }
        );
        assert_eq!(options.fps, 60);
        assert_eq!(options.audio_bitrate.bits_per_second(), 192000);
        assert_eq!(options.video_bitrate.bits_per_second(), 5000000);
        assert_eq!(options.output, Path::new("out.mp4"));
        let crate::Command::Render(options) = crate::Cli::try_parse_from([
            "oscili",
            "render",
            "song.wav",
            "--resolution",
            "720x1280",
            "--fps",
            "30",
            "--audio-bitrate",
            "128k",
            "--video-bitrate",
            "8M",
            "-o",
            "portrait.mp4",
        ])
        .unwrap()
        .command
        .unwrap() else {
            panic!("render command");
        };
        assert_eq!(
            options.resolution,
            Resolution {
                width: 720,
                height: 1280
            }
        );
        assert_eq!(options.fps, 30);
        assert_eq!(options.audio_bitrate.bits_per_second(), 128000);
        assert_eq!(options.video_bitrate.bits_per_second(), 8000000);
        assert_eq!(options.output, Path::new("portrait.mp4"));
        for bad in [
            "0x1080",
            "1921x1080",
            "1920x-1",
            "cat",
            "1920x1080x4",
            "999999x1080",
        ] {
            assert!(
                crate::Cli::try_parse_from(["oscili", "render", "song.wav", "--resolution", bad])
                    .is_err()
            );
        }
        assert!(
            crate::Cli::try_parse_from(["oscili", "render", "song.wav", "--fps", "0"]).is_err()
        );
        assert_eq!(frame_count(1.0, 60), 60);
        assert_eq!(frame_count(1.001, 60), 61);
        for option in ["--audio-bitrate", "--video-bitrate"] {
            for invalid in ["0", "NaN", "5G", "bad"] {
                assert!(
                    crate::Cli::try_parse_from(["oscili", "render", "song.wav", option, invalid])
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn offline_clock_dispatches_boundary_notes_once_without_an_audio_device() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MidiPlaybackPlugin));
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(MidiSequence {
                notes: vec![TimedNote {
                    seconds: 0.0,
                    approach_seconds: -0.5,
                    track: 1,
                    channel: 0,
                    key: 60,
                    velocity: 100,
                    kind: NoteKind::On,
                }],
                ..default()
            }))
            .id();
        app.insert_resource(ExportClock {
            song: Some(song),
            seconds: -0.5,
        });
        app.insert_resource(MusicPlayer::for_export(song));
        app.world_mut()
            .resource_mut::<crate::settings::VisualSettings>()
            .clock_correction_seconds = 10.0;
        let mut cursor = bevy::ecs::message::MessageCursor::<MidiNoteEvent>::default();
        for (seconds, count) in [(-0.5, 0), (0.0, 1), (0.0, 0), (10.0, 0)] {
            app.world_mut().resource_mut::<ExportClock>().seconds = seconds;
            app.update();
            assert_eq!(
                cursor
                    .read(app.world().resource::<Messages<MidiNoteEvent>>())
                    .count(),
                count
            );
            assert_eq!(
                app.world()
                    .get::<MidiPlayback>(song)
                    .unwrap()
                    .position_seconds(),
                Some(seconds)
            );
            assert_eq!(
                app.world()
                    .resource::<crate::playback_clock::PlaybackClock>()
                    .midi_position_seconds(song),
                Some(seconds)
            );
        }
    }

    #[test]
    #[ignore = "requires Metal/VideoToolbox or Vulkan Video H.264 support"]
    fn offscreen_scene_captures_artwork_at_exact_size_and_frozen_time() {
        let size = Resolution {
            width: 318,
            height: 180,
        };
        let context = encoder::VideoContext::new().unwrap();
        let mut app = render_app(size, context.render_creation, None);
        while app.plugins_state() == PluginsState::Adding {
            bevy::tasks::tick_global_task_pools_on_main_thread();
            std::thread::yield_now();
        }
        app.finish();
        app.cleanup();
        let capture = capture::FrameCapture::new(&mut app, size).unwrap();
        app.update();
        assert_eq!(
            app.world_mut().query::<&Camera>().iter(app.world()).count(),
            1
        );
        for mut target in app
            .world_mut()
            .query::<&mut RenderTarget>()
            .iter_mut(app.world_mut())
        {
            *target = RenderTarget::Image(capture.image.clone().into());
        }
        let mut notes: Vec<_> = [36, 60]
            .into_iter()
            .flat_map(|key| {
                [
                    TimedNote {
                        seconds: 0.0,
                        approach_seconds: -0.5,
                        track: 1,
                        channel: 0,
                        key,
                        velocity: 100,
                        kind: NoteKind::On,
                    },
                    TimedNote {
                        seconds: 1.0,
                        approach_seconds: 1.0,
                        track: 1,
                        channel: 0,
                        key,
                        velocity: 0,
                        kind: NoteKind::Off,
                    },
                ]
            })
            .collect();
        notes.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(MidiSequence {
                notes,
                loudest: vec![crate::midi::LoudestTracks {
                    seconds: 0.0,
                    tracks: vec![1, 2],
                }],
                ..default()
            }))
            .id();
        app.insert_resource(MusicPlayer::for_export(song));
        *app.world_mut().resource_mut::<ExportClock>() = ExportClock {
            song: Some(song),
            seconds: 0.25,
        };
        for _ in 0..40 {
            app.update();
        }
        app.update();
        let first = capture.read_rgba(&mut app).unwrap();
        app.update();
        let second = capture.read_rgba(&mut app).unwrap();
        assert_eq!(first.len(), size.width as usize * size.height as usize * 4);
        assert_eq!(
            first, second,
            "frozen song time must produce identical frames"
        );
        assert!(
            first
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|rgba| rgba[..3].iter().any(|&value| value > 10))
                .count()
                > 100,
            "dancer artwork was not rendered"
        );
        let image = Image::new(
            bevy::render::render_resource::Extent3d {
                width: size.width,
                height: size.height,
                depth_or_array_layers: 1,
            },
            bevy::render::render_resource::TextureDimension::D2,
            first,
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            bevy::asset::RenderAssetUsages::MAIN_WORLD,
        );
        image
            .try_into_dynamic()
            .unwrap()
            .save("/tmp/oscili-export-smoke.png")
            .unwrap();

        // A midtone detects accidental sRGB decoding before the BT.709 matrix.
        // Finish a real texture-encoded MP4 for independent pixel verification.
        {
            let mut settings = app
                .world_mut()
                .resource_mut::<crate::settings::VisualSettings>();
            settings.rendering.background_color = [128, 64, 32];
            settings.bloom_amount = 0.0;
            settings.dancer.enabled = false;
            settings.background.enabled = false;
            settings.shapes.bass_rings_enabled = false;
            settings.shapes.triangles_enabled = false;
            settings.shapes.outgoing_enabled = false;
            settings.shapes.diamonds_enabled = false;
        }
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(&capture.read_rgba(&mut app).unwrap()[..3], &[128, 64, 32]);
        let temporary = TemporaryExport::new(&std::env::temp_dir()).unwrap();
        let output = temporary.0.join("color.mp4");
        let crate::Command::Render(mut options) =
            crate::Cli::try_parse_from(["oscili", "render", "song.wav", "--fps", "24"])
                .unwrap()
                .command
                .unwrap()
        else {
            panic!("render command")
        };
        options.resolution = size;
        let mut encoder =
            encoder::VideoEncoder::new(&output, &options, 48000, &context.device, &context.queue)
                .unwrap();
        // Exceed the three-frame submission limit to exercise texture reuse,
        // asynchronous completion and the final flush on both video backends.
        let frames = 8;
        for frame in 0..frames {
            let input = encoder.input_texture().unwrap();
            #[cfg(target_os = "macos")]
            {
                // Metal exposes two IOSurface-backed plane textures, with no
                // requirement for wgpu's single-texture NV12 format feature.
                assert!(input.texture().nv12_texture().is_none());
                assert_eq!(input.texture().y_plane().size().width, size.width);
                assert_eq!(input.texture().uv_plane().size().width, size.width / 2);
            }
            capture.set_output(&mut app, Some(input.texture().clone()));
            app.update();
            capture.finish_frame(&mut app).unwrap();
            encoder.encode(input, frame).unwrap();
        }
        let rate = std::num::NonZeroU32::new(48000).unwrap();
        let audio = audio::SongAudio::from_pcm(
            crate::audio_decode::DecodedAudio::new(vec![vec![0.0; frames as usize * 2000]], rate),
            Bitrate(192000),
            &options.audio_encoder,
        )
        .unwrap();
        encoder.finish(frames, audio).unwrap();
        let progressive = temporary.0.join("progressive.mp4");
        mux::make_progressive(&output, &progressive).unwrap();
        std::fs::copy(progressive, "/tmp/oscili-export-color.mp4").unwrap();
    }
}
