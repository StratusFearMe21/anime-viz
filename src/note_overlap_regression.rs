//! Exercise coplanar alpha blending through the native HDR render pipeline.

use super::*;
use bevy::{
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    winit::{WinitPlugin, WinitSettings},
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Component)]
struct OverlapProbe;

#[derive(Resource)]
struct CaptureState {
    frames: usize,
    pending: bool,
    started: Instant,
    samples: Arc<Mutex<Vec<Vec<u8>>>>,
    directory: std::path::PathBuf,
}

fn setup(mut commands: Commands) {
    for (group, shape) in [
        OutlineShape::Bass(BassShape::Circle),
        OutlineShape::NoteDiamond,
        OutlineShape::OutgoingTriangle,
    ]
    .into_iter()
    .enumerate()
    {
        for color in [
            LinearRgba::new(1.0, 0.0, 0.0, 0.65),
            LinearRgba::new(0.0, 1.0, 0.0, 0.65),
            LinearRgba::new(0.0, 0.0, 1.0, 0.65),
        ] {
            commands.spawn((
                OverlapProbe,
                NoteOutline {
                    shape,
                    color,
                    ..default()
                },
                Transform::from_xyz((group as f32 - 1.0) * 180.0, 0.0, 0.0)
                    .with_scale(Vec3::new(55.0, 55.0, 1.0)),
            ));
        }
    }
}

fn capture(
    event: On<ScreenshotCaptured>,
    mut state: ResMut<CaptureState>,
    windows: Query<&Window>,
    notes: Query<(Entity, &NoteOutline, &Transform), With<OverlapProbe>>,
) {
    let image = &event.image;
    let window = windows.single().unwrap();
    let scale = image.size().as_vec2() / Vec2::new(window.width(), window.height());
    for center in [-180.0, 0.0, 180.0] {
        let (_, top, _) = notes
            .iter()
            .filter(|(_, _, t)| t.translation.x == center)
            .max_by_key(|(entity, _, _)| *entity)
            .unwrap();
        let pixel = image
            .get_color_at(
                (image.width() as f32 * 0.5 + (center + 55.0) * scale.x) as u32,
                image.height() / 2,
            )
            .unwrap()
            .to_srgba();
        let expected = [top.color.red, top.color.green, top.color.blue];
        let actual = [pixel.red, pixel.green, pixel.blue];
        let dominant = |rgb: [f32; 3]| (0..3).max_by(|&a, &b| rgb[a].total_cmp(&rgb[b])).unwrap();
        assert!(actual[dominant(actual)] > 0.5, "missing overlap artwork");
        assert_eq!(
            dominant(actual),
            dominant(expected),
            "overlap at {center} has the wrong shape on top: {actual:?}"
        );
    }
    let mut samples = state.samples.lock().unwrap();
    let bytes = image.data.as_ref().unwrap();
    if let Some(first) = samples.first() {
        assert!(bytes == first, "unchanged overlapping shapes flickered");
    }
    image
        .clone()
        .try_into_dynamic()
        .unwrap()
        .save(
            state
                .directory
                .join(format!("overlap-{}.png", samples.len())),
        )
        .unwrap();
    samples.push(bytes.clone());
    drop(samples);
    state.frames = 0;
    state.pending = false;
}

fn drive(
    mut commands: Commands,
    mut state: ResMut<CaptureState>,
    notes: Query<(Entity, &MeshMaterial2d<OutlineMaterial>), With<OverlapProbe>>,
    mut materials: ResMut<Assets<OutlineMaterial>>,
    mut exit: MessageWriter<AppExit>,
) {
    assert!(
        state.started.elapsed() < Duration::from_secs(45),
        "overlap capture timed out"
    );
    if state.samples.lock().unwrap().len() == 12 {
        exit.write(AppExit::Success);
        return;
    }
    state.frames += 1;
    for (entity, handle) in &notes {
        if (entity.index_u32() as usize + state.frames).is_multiple_of(3)
            && let Some(mut material) = materials.get_mut(&handle.0)
        {
            // z is unused by the shader. This forces real material preparation
            // and requeueing, just like fading or tapering, with identical pixels.
            material.stroke.z += 1.0;
        }
    }
    if !state.pending && state.frames >= 8 && state.started.elapsed().as_secs_f32() >= 3.0 {
        state.pending = true;
        commands
            .spawn(Screenshot::primary_window())
            .observe(capture);
    }
}

#[test]
#[ignore = "opens a native window and requires a working display/GPU"]
fn native_overlapping_notes_keep_the_same_draw_order_during_material_updates() {
    let samples = Arc::new(Mutex::new(Vec::new()));
    let directory =
        std::env::temp_dir().join(format!("oscili-note-overlaps-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let settings = crate::settings::VisualSettings {
        bloom_amount: 0.0,
        ..default()
    };
    let mut app = App::new();
    app.insert_resource(settings)
        .insert_resource(ClearColor(Color::BLACK))
        .insert_resource(WinitSettings::continuous())
        .insert_resource(CaptureState {
            frames: 0,
            pending: false,
            started: Instant::now(),
            samples: samples.clone(),
            directory: directory.clone(),
        })
        .add_plugins((
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili note overlap regression".into(),
                        resolution: (640, 320).into(),
                        ..default()
                    }),
                    ..default()
                })
                .set(WinitPlugin {
                    run_on_any_thread: true,
                })
                .disable::<bevy::audio::AudioPlugin>(),
            bevy_egui::EguiPlugin::default(),
            crate::bloom::SceneBloomPlugin,
            NoteOutlinePlugin,
        ))
        .init_schedule(bevy_egui::EguiPrimaryContextPass)
        .add_systems(Startup, setup)
        .add_systems(Update, (sync_meshes, drive).chain());
    crate::configure_frame_schedules(&mut app);
    assert!(app.run().is_success());
    assert_eq!(samples.lock().unwrap().len(), 12);
    println!("Stable overlap captures: {}", directory.display());
}
