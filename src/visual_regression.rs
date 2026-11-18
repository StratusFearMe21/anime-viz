//! Fixed-phase native captures for comparing compositor and diamond behavior.

use super::{BackgroundSong, MovingPitchNote, PitchBackgroundPlugin};
use crate::{
    bloom::SceneBloomPlugin,
    midi::{LoudestTracks, MidiSequence, NoteKind},
    midi_playback::{MidiNoteEvent, MidiPlayback, MidiPlaybackPlugin},
    note_outline::NoteOutline,
    scene_theme::ScenePalette,
    settings::{VisualSettings, VisualSettingsPlugin},
    visualizer::{BassSpawnGuide, VisualizerPlugin},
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
    gpu_stats: Arc<Mutex<super::render::RenderStats>>,
    settled_stats: Option<super::render::RenderStats>,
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
        .query_filtered::<Entity, (
            Or<(With<MovingPitchNote>, With<NoteOutline>)>,
            Without<BassSpawnGuide>,
        )>()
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
        6 => {
            world.resource_mut::<VisualSettings>().background.enabled = false;
            hit(world, 64, 0.0, 73);
        }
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
            {
                let mut settings = world.resource_mut::<VisualSettings>();
                settings.background.enabled = false;
                settings.shapes.diamonds_enabled = true;
            }
            hit(world, 67, 0.8, 73);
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
            {
                let mut settings = world.resource_mut::<VisualSettings>();
                settings.shapes.diamonds_enabled = false;
                settings.palettes.note_brightness_gain = 1.2;
            }
            hit(world, 71, 0.8, 73);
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
    if frames == 8 && phase != 18 {
        let stats = *state.gpu_stats.lock().unwrap();
        state.settled_stats = Some(stats);
    }
    state.frames += 1;
    if state.frames >= 16 && state.changed.elapsed() > Duration::from_millis(250) {
        state.pending = true;
        let stats = *state.gpu_stats.lock().unwrap();
        if let Some(settled) = state.settled_stats {
            assert_eq!(
                (stats.uploads, stats.uniform_uploads),
                (settled.uploads, settled.uniform_uploads),
                "frozen frames must reuse span and uniform buffers in phase {phase}"
            );
        }
        assert!(stats.draws <= 1, "background spans must share one draw");
        if [0, 9, 19, 24].contains(&phase) {
            assert_eq!(stats.instances, 0);
            assert_eq!(stats.draws, 0);
        } else {
            assert!(stats.instances > 0);
            assert_eq!(stats.draws, 1);
        }
        if phase == 6 {
            assert_eq!(
                world.query::<&MovingPitchNote>().iter(world).count(),
                1,
                "disabling background spawning must retain the original region and skip the new hit"
            );
        }
        if (11..=18).contains(&phase) {
            assert_eq!(
                world
                    .query_filtered::<&NoteOutline, Without<BassSpawnGuide>>()
                    .iter(world)
                    .count(),
                1,
                "the enabled diamond must finish without spawning disabled hits"
            );
        }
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
    state.settled_stats = None;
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
    let gpu_stats = super::render::observe_statistics(&mut app);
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
        gpu_stats,
        settled_stats: None,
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
    for phase in [0, 9, 19, 24] {
        assert_eq!(
            lit_pixels(phase),
            0,
            "stale visible geometry in phase {phase}"
        );
    }
    for phase in [1, 2, 6, 7, 10, 11, 12, 13, 14, 15, 16, 17, 18, 20, 22, 23] {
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

#[derive(Resource)]
struct CostProfile {
    case: usize,
    began: Instant,
    frame_began: Instant,
    compositor_began: Instant,
    frame_ms: Vec<f64>,
    main_ms: Vec<f64>,
    compositor_ms: Vec<f64>,
}

const COST_CASES: [(usize, bool, f32, f32, &str); 8] = [
    (0, true, 10.0, 0.5, "empty"),
    (1, true, 10.0, 0.5, "one note, edges"),
    (5, true, 10.0, 0.5, "five overlapping, edges"),
    (5, true, 0.0, 0.5, "five overlapping, no edges"),
    (5, false, 10.0, 0.5, "five separate, edges"),
    (10, true, 10.0, 0.5, "ten overlapping, edges"),
    (0, true, 10.0, 0.5, "empty after peak buffer"),
    (5, true, 10.0, 0.0, "five overlapping, edges, no bloom"),
];

fn profile_mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len().max(1) as f64
}

fn profile_sources(world: &mut World) {
    let case = world.resource::<CostProfile>().case;
    if case == COST_CASES.len() {
        return;
    }
    let elapsed = world.resource::<CostProfile>().began.elapsed();
    if elapsed >= Duration::from_secs(3) {
        let instances = world.resource::<super::BackgroundFrame>().instances.len();
        let window = world
            .query_filtered::<&Window, With<PrimaryWindow>>()
            .single(world)
            .unwrap();
        println!(
            "SIZE {}x{} logical {}x{} physical",
            window.width(),
            window.height(),
            window.physical_width(),
            window.physical_height()
        );
        let profile = world.resource::<CostProfile>();
        println!(
            "COST {} | instances={} | FPS={:.1} | frame={:.3} ms | main={:.3} ms | compositor={:.3} ms",
            COST_CASES[case].4,
            instances,
            1000.0 / profile_mean(&profile.frame_ms),
            profile_mean(&profile.frame_ms),
            profile_mean(&profile.main_ms),
            profile_mean(&profile.compositor_ms)
        );
        let entities: Vec<_> = world
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .iter(world)
            .collect();
        for entity in entities {
            world.despawn(entity);
        }
        let mut profile = world.resource_mut::<CostProfile>();
        profile.case += 1;
        profile.began = Instant::now();
        profile.frame_ms.clear();
        profile.main_ms.clear();
        profile.compositor_ms.clear();
        if profile.case == COST_CASES.len() {
            world.write_message(AppExit::Success);
            return;
        }
    }
    let case = world.resource::<CostProfile>().case;
    let (count, overlap, edges, bloom, _) = COST_CASES[case];
    if world
        .query_filtered::<Entity, With<MovingPitchNote>>()
        .iter(world)
        .count()
        != count
    {
        for index in 0..count {
            world.spawn((
                MovingPitchNote {
                    pitch: index,
                    song: Entity::PLACEHOLDER,
                    onset: 0.0,
                    clock: 0.0,
                    duration_seconds: 10.0,
                    fade_beats: 4.0,
                    beat_clock: Default::default(),
                },
                Sprite::from_color(Color::BLACK, Vec2::ONE),
                bevy::camera::visibility::RenderLayers::none(),
            ));
        }
    }
    {
        let mut settings = world.resource_mut::<VisualSettings>();
        settings.background.layout = crate::settings::LayoutMode::Landscape;
        settings.background.edge_lightness = edges;
        settings.bloom_amount = bloom;
    }
    let elapsed = world
        .resource::<CostProfile>()
        .began
        .elapsed()
        .as_secs_f32();
    for (note, mut transform, mut sprite) in world
        .query::<(&MovingPitchNote, &mut Transform, &mut Sprite)>()
        .iter_mut(world)
    {
        let i = note.pitch as f32;
        let spacing = if overlap { 15.0 } else { 130.0 };
        transform.translation.x =
            (i - (count as f32 - 1.0) * 0.5) * spacing + 5.0 * (elapsed * 3.0 + i * 0.2).sin();
        sprite.color = Color::linear_rgba(
            0.0,
            0.0,
            0.0,
            0.65 + i * 0.02 + 0.02 * (elapsed * 2.0 + i).sin(),
        );
    }
    world.resource_mut::<CostProfile>().frame_began = Instant::now();
}

fn profile_compositor_start(mut profile: ResMut<CostProfile>) {
    profile.compositor_began = Instant::now();
}
fn profile_compositor_end(mut profile: ResMut<CostProfile>) {
    if profile.began.elapsed() >= Duration::from_secs(1) && profile.case < COST_CASES.len() {
        let ms = profile.compositor_began.elapsed().as_secs_f64() * 1000.0;
        profile.compositor_ms.push(ms);
    }
}
fn profile_finish_frame(time: Res<Time<Real>>, mut profile: ResMut<CostProfile>) {
    if profile.began.elapsed() >= Duration::from_secs(1) && profile.case < COST_CASES.len() {
        let ms = profile.frame_began.elapsed().as_secs_f64() * 1000.0;
        profile.main_ms.push(ms);
        profile.frame_ms.push(time.delta_secs_f64() * 1000.0);
    }
}

#[test]
#[ignore = "isolates native background cost; requires display/GPU"]
fn native_background_cost_profile() {
    let now = Instant::now();
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::BLACK))
        .insert_resource(WinitSettings::continuous())
        .insert_resource(CostProfile {
            case: 0,
            began: now,
            frame_began: now,
            compositor_began: now,
            frame_ms: Vec::new(),
            main_ms: Vec::new(),
            compositor_ms: Vec::new(),
        })
        .add_plugins((
            DefaultPlugins
                .build()
                .disable::<bevy::pbr::PbrPlugin>()
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili background performance".into(),
                        resolution: (1280, 720).into(),
                        resize_constraints: WindowResizeConstraints {
                            min_width: 1280.0,
                            max_width: 1280.0,
                            min_height: 720.0,
                            max_height: 720.0,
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
            super::BackgroundRenderPlugin,
        ))
        .init_resource::<ScenePalette>()
        .init_schedule(EguiPrimaryContextPass)
        .add_systems(First, profile_sources)
        .add_systems(
            Update,
            (
                profile_compositor_start,
                super::composite_moving_notes,
                profile_compositor_end,
            )
                .chain(),
        )
        .add_systems(Last, profile_finish_frame);
    crate::configure_frame_schedules(&mut app);
    assert!(app.run().is_success());
}
