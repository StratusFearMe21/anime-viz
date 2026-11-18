//! Fixed-phase native captures for comparing compositor and diamond behavior.

use super::{BackgroundSong, MovingPitchNote, PitchBackgroundPlugin};
use crate::{
    bloom::SceneBloomPlugin,
    midi::{LoudestTracks, MidiSequence, NoteKind},
    midi_playback::{MidiNoteEvent, MidiPlayback, MidiPlaybackPlugin},
    note_outline::NoteOutline,
    scene_theme::ScenePalette,
    settings::{VisualSettings, VisualSettingsPlugin},
    visualizer::VisualizerPlugin,
};
use bevy::{
    app::AppExit,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    time::TimeUpdateStrategy,
    window::{PresentMode, PrimaryWindow, WindowResizeConstraints},
    winit::{WinitPlugin, WinitSettings},
};
use bevy_egui::{EguiPlugin, EguiPrimaryContextPass};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PHASES: usize = 25;

#[derive(Resource)]
struct CaptureState {
    directory: PathBuf,
    phase: usize,
    frames: usize,
    pending: bool,
    started: Instant,
    changed: Instant,
    song: Entity,
    temporarily_unmarked_window: Option<Entity>,
    images: Arc<Mutex<Vec<Image>>>,
}

fn sequence() -> MidiSequence {
    MidiSequence {
        loudest: vec![LoudestTracks {
            seconds: 0.0,
            tracks: vec![2, 4],
        }],
        ..default()
    }
}

fn clear_notes(world: &mut World) {
    let entities: Vec<_> = world
        .query_filtered::<Entity, Or<(With<MovingPitchNote>, With<NoteOutline>)>>()
        .iter(world)
        .collect();
    for entity in entities {
        world.despawn(entity);
    }
}

fn hit(world: &mut World, key: u8, seconds: f64, velocity: u8) {
    let song = world.resource::<CaptureState>().song;
    world.write_message(MidiNoteEvent {
        song,
        key,
        seconds,
        velocity,
        approach_seconds: seconds - 0.5,
        end_seconds: Some(seconds + 4.0),
        track: 2,
        channel: 0,
        kind: NoteKind::On,
    });
}

fn resize(world: &mut World, width: f32, height: f32) {
    let mut window = world
        .query_filtered::<&mut Window, With<PrimaryWindow>>()
        .single_mut(world)
        .unwrap();
    window.resize_constraints = WindowResizeConstraints {
        min_width: width,
        max_width: width,
        min_height: height,
        max_height: height,
    };
    window.resolution.set(width, height);
}

fn apply_phase(world: &mut World, phase: usize) {
    match phase {
        0 => {}
        1 => {
            for key in 60..72 {
                hit(world, key, 0.0, 73);
            }
            for _ in 0..2 {
                hit(world, 64, 0.0, 91);
            }
        }
        2 => {
            clear_notes(world);
            hit(world, 60, 0.0, 73);
        }
        3 => {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.palettes.colors[ScenePalette::Neon as usize][0] = [241, 89, 155];
            settings.background.lightness = 0.26;
        }
        4 => {
            world
                .resource_mut::<VisualSettings>()
                .background
                .edge_coverage = 0.0
        }
        5 => {
            world
                .resource_mut::<VisualSettings>()
                .background
                .edge_coverage = 100.0
        }
        6 => world.resource_mut::<VisualSettings>().background.enabled = false,
        7 => {
            world.resource_mut::<VisualSettings>().background.enabled = true;
            resize(world, 480.0, 640.0);
        }
        8 => {
            let song = world.resource::<CaptureState>().song;
            world
                .get_mut::<MidiPlayback>(song)
                .unwrap()
                .set_test_position(0.8);
        }
        9 => clear_notes(world),
        10 => {
            *world.resource_mut::<ScenePalette>() = ScenePalette::Jewel;
            hit(world, 67, 0.8, 73);
        }
        11 => {
            let song = world.resource::<CaptureState>().song;
            world
                .get_mut::<MidiPlayback>(song)
                .unwrap()
                .set_test_position(1.05);
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.background.enabled = false;
            settings.shapes.diamonds_enabled = true;
        }
        12 => {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.palettes.colors[ScenePalette::Jewel as usize][1] = [25, 210, 87];
            settings.palettes.colors[ScenePalette::Jewel as usize][2] = [244, 53, 139];
        }
        13 => {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.shapes.fallback_track_blend = 0.2;
            settings.palettes.note_brightness_gain = 0.55;
        }
        14 => {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.shapes.diamonds_enabled = false;
            settings.palettes.note_brightness_gain = 1.2;
        }
        15 => *world.resource_mut::<ScenePalette>() = ScenePalette::Sunset,
        16 => {
            {
                let mut settings = world.resource_mut::<VisualSettings>();
                settings.shapes.diamonds_enabled = true;
                settings.triangle_stroke_width = 9.0;
            }
            resize(world, 640.0, 480.0);
        }
        17 => {
            let song = world.resource::<CaptureState>().song;
            world.despawn(song);
            world
                .resource_mut::<VisualSettings>()
                .palettes
                .note_brightness_gain = 0.38;
        }
        18 => {
            let window = world
                .query_filtered::<Entity, With<PrimaryWindow>>()
                .single(world)
                .unwrap();
            world.entity_mut(window).remove::<PrimaryWindow>();
            world
                .resource_mut::<CaptureState>()
                .temporarily_unmarked_window = Some(window);
            world
                .resource_mut::<VisualSettings>()
                .shapes
                .fallback_track_blend = 0.84;
            *world.resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        }
        19 => clear_notes(world),
        20 => {
            let mut playback = MidiPlayback::new(sequence());
            playback.set_test_position(0.25);
            let song = world.spawn(playback).id();
            world.resource_mut::<CaptureState>().song = song;
            world.resource_mut::<BackgroundSong>().0 = Some(song);
            world.resource_mut::<VisualSettings>().background.enabled = true;
            for key in [60, 60, 64, 68] {
                hit(world, key, 0.0, 73);
            }
        }
        21 => {
            world
                .resource_mut::<VisualSettings>()
                .background
                .edge_lightness = 0.0
        }
        22 => world.resource_mut::<VisualSettings>().bloom_amount = 0.5,
        23 => {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.bloom_amount = 1.0;
            settings.background.edge_lightness = 20.0;
        }
        24 => clear_notes(world),
        _ => unreachable!(),
    }
}

fn drive(world: &mut World) {
    let state = world.resource::<CaptureState>();
    assert!(
        state.started.elapsed() < Duration::from_secs(90),
        "visual comparison timed out"
    );
    if state.pending || state.phase == PHASES {
        return;
    }
    let phase = state.phase;
    let frames = state.frames;
    let window = state.temporarily_unmarked_window;
    if phase == 18 && frames == 8 {
        world.entity_mut(window.unwrap()).insert(PrimaryWindow);
    }
    if frames == 0 {
        apply_phase(world, phase);
    }
    let mut state = world.resource_mut::<CaptureState>();
    state.frames += 1;
    if state.frames >= 16 && state.changed.elapsed() > Duration::from_millis(250) {
        state.pending = true;
        world.spawn(Screenshot::primary_window()).observe(capture);
    }
}

fn capture(
    event: On<ScreenshotCaptured>,
    mut state: ResMut<CaptureState>,
    mut exit: MessageWriter<AppExit>,
) {
    event
        .image
        .clone()
        .try_into_dynamic()
        .unwrap()
        .to_rgb8()
        .save(
            state
                .directory
                .join(format!("frame-{:02}.png", state.phase)),
        )
        .unwrap();
    state.images.lock().unwrap().push(event.image.clone());
    state.phase += 1;
    state.frames = 0;
    state.pending = false;
    state.changed = Instant::now();
    if state.phase == PHASES {
        exit.write(AppExit::Success);
    }
}

#[test]
#[ignore = "captures fixed-phase native GPU frames; requires display/GPU"]
fn native_pool_and_color_cache_reference_frames() {
    let directory = std::env::var_os("OSCILI_VISUAL_CAPTURE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("oscili-visual-{}", std::process::id()))
        });
    std::fs::create_dir_all(&directory).unwrap();
    let images = Arc::new(Mutex::new(Vec::new()));
    let now = Instant::now();
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::BLACK))
        .insert_resource(WinitSettings::continuous())
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
        .add_plugins((
            DefaultPlugins
                .build()
                .disable::<bevy::pbr::PbrPlugin>()
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili visual equivalence".into(),
                        resolution: (640, 480).into(),
                        resize_constraints: WindowResizeConstraints {
                            min_width: 640.0,
                            max_width: 640.0,
                            min_height: 480.0,
                            max_height: 480.0,
                        },
                        present_mode: PresentMode::AutoNoVsync,
                        ..default()
                    }),
                    ..default()
                })
                .set(WinitPlugin {
                    run_on_any_thread: true,
                }),
            EguiPlugin::default(),
            VisualSettingsPlugin,
            SceneBloomPlugin,
            MidiPlaybackPlugin,
            PitchBackgroundPlugin,
            VisualizerPlugin,
        ))
        // An empty pass still processes egui's initial texture deltas.
        .init_schedule(EguiPrimaryContextPass);
    {
        let mut settings = app.world_mut().resource_mut::<VisualSettings>();
        settings.bloom_amount = 0.0;
        settings.background.lightness = 0.2;
        settings.background.edge_lightness = 10.0;
        settings.background.edge_coverage = 50.0;
        settings.background.fade_beats = 4.0;
        settings.background.duration_scale = 2.0;
        settings.shapes.diamonds_enabled = false;
    }
    let mut playback = MidiPlayback::new(sequence());
    playback.set_test_position(0.25);
    let song = app.world_mut().spawn(playback).id();
    app.world_mut().resource_mut::<BackgroundSong>().0 = Some(song);
    app.insert_resource(CaptureState {
        directory: directory.clone(),
        phase: 0,
        frames: 0,
        pending: false,
        started: now,
        changed: now,
        song,
        temporarily_unmarked_window: None,
        images: images.clone(),
    })
    .add_systems(First, drive);
    crate::configure_frame_schedules(&mut app);
    assert!(app.run().is_success());
    let images = images.lock().unwrap();
    assert_eq!(images.len(), PHASES);
    let lit_pixels = |phase: usize| {
        images[phase]
            .data
            .as_ref()
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[..3].iter().any(|&channel| channel > 0))
            .count()
    };
    for phase in [0, 6, 9, 14, 15, 19, 24] {
        assert_eq!(
            lit_pixels(phase),
            0,
            "stale visible geometry in phase {phase}"
        );
    }
    for phase in [1, 2, 7, 10, 11, 12, 13, 16, 17, 18, 20, 22, 23] {
        assert!(
            lit_pixels(phase) > 100,
            "missing visible geometry in phase {phase}"
        );
    }
    println!(
        "Captured {PHASES} fixed-phase frames: {}",
        directory.display()
    );
}
