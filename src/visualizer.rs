//! Geometric note visuals, animated against the same clock as audio playback.

use bevy::{
    gizmos::config::{DefaultGizmoConfigGroup, GizmoConfigStore},
    math::Isometry2d,
    prelude::*,
    window::PrimaryWindow,
};

use crate::{
    midi::{DRUM_CHANNEL, NoteKind},
    midi_playback::{MidiNoteApproachEvent, MidiNoteEvent, MidiPlayback, MidiPlaybackSystems},
    player::MusicPlayer,
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::{MotionCurve, ShapeSettings, VisualSettings},
};

pub struct VisualizerPlugin;

impl Plugin for VisualizerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ScenePalette>()
            .init_resource::<VisualScene>()
            .add_systems(
                Update,
                (
                    apply_stroke_settings,
                    sync_scene,
                    apply_palette,
                    spawn_geometry,
                    spawn_bass_rings,
                    animate_geometry,
                    animate_bass,
                    draw_geometry,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}

#[cfg(test)]
const BASS_EXPANSION_BEATS: f64 = 6.3;
/// Minimum centerline radius in logical pixels before bass/drum shapes can fade out.
#[cfg(test)]
const BASS_MIN_DESPAWN_RADIUS: f32 = 300.0;
#[cfg(test)]
const STROKE_REACTION_BEATS: f64 = 2.2;
#[cfg(test)]
const DIAMOND_EXPANSION_BEATS: f64 = 3.4;

#[cfg(test)]
pub(crate) fn is_bass(note: &MidiNoteEvent) -> bool {
    is_bass_with(note, 48)
}

pub(crate) fn is_bass_with(note: &MidiNoteEvent, cutoff: u8) -> bool {
    note.key < cutoff || note.channel == DRUM_CHANNEL
}

#[derive(Component, Default)]
struct DiamondTiming(Option<f64>);
#[derive(Component)]
struct BassTiming(f64);
impl Default for BassTiming {
    fn default() -> Self {
        Self(6.3)
    }
}
#[derive(Component)]
struct BassGeometry {
    drum_offset: Option<usize>,
    resolution: usize,
    base_sides: usize,
}
impl Default for BassGeometry {
    fn default() -> Self {
        Self {
            drum_offset: None,
            resolution: 256,
            base_sides: 3,
        }
    }
}

#[derive(Resource, Default)]
struct VisualScene {
    song: Option<Entity>,
}

#[derive(Component, Default)]
struct TransientGeometry;

/// Capture the onset region's pitch position, retaining it after the song ends.
#[derive(Component)]
struct PitchBlend(f32);

impl Default for PitchBlend {
    fn default() -> Self {
        Self(f32::NAN)
    }
}

impl PitchBlend {
    fn value(&self, settings: &VisualSettings) -> f32 {
        if self.0.is_finite() {
            self.0
        } else {
            settings.shapes.fallback_pitch_blend
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeometryPhase {
    Triangle,
    Diamond,
}

#[derive(Component)]
#[require(Transform, TransientGeometry, PitchBlend, DiamondTiming)]
struct NoteGeometry {
    note: MidiNoteEvent,
    edge_fraction: f32,
    color: Color,
    phase: GeometryPhase,
    clock: f64,
}

#[derive(Component)]
#[require(TransientGeometry, PitchBlend, BassTiming, BassGeometry)]
struct BassPulse {
    note: MidiNoteEvent,
    clock: f64,
    stroke_hits: Vec<StrokeHit>,
}

#[derive(Debug, PartialEq)]
struct StrokeHit {
    seconds: f64,
    velocity: u8,
    beat_seconds: f64,
    lifetime_beats: f64,
    decay_beats: f64,
}

impl StrokeHit {
    fn age_beats(&self, clock: f64) -> f64 {
        (clock - self.seconds) / self.beat_seconds
    }
}

fn beat_seconds(note: &MidiNoteEvent) -> f64 {
    let beat = note.seconds - note.approach_seconds;
    if beat.is_finite() && beat > 0.0 {
        beat
    } else {
        0.5
    }
}

fn age_beats(note: &MidiNoteEvent, clock: f64) -> f64 {
    (clock - note.seconds) / beat_seconds(note)
}

impl BassPulse {
    #[cfg(test)]
    fn react(&mut self, hit: &MidiNoteEvent) {
        self.react_with(hit, &ShapeSettings::default(), 6.3);
    }
    fn react_with(&mut self, hit: &MidiNoteEvent, settings: &ShapeSettings, duration: f64) {
        let age_at_hit = age_beats(&self.note, hit.seconds);
        if hit.song == self.note.song && (0.0..duration).contains(&age_at_hit) {
            self.stroke_hits.push(StrokeHit {
                seconds: hit.seconds,
                velocity: hit.velocity,
                beat_seconds: beat_seconds(hit),
                lifetime_beats: settings.stroke_reaction_beats,
                decay_beats: settings.stroke_decay_beats,
            });
        }
    }

    fn stroke_width(&self, settings: &VisualSettings) -> f32 {
        let energy: f32 = self
            .stroke_hits
            .iter()
            .map(|hit| {
                let age = hit.age_beats(self.clock);
                if !(0.0..hit.lifetime_beats).contains(&age) {
                    return 0.0;
                }
                (settings.shapes.stroke_floor
                    + settings.shapes.stroke_velocity_gain * f32::from(hit.velocity) / 127.0)
                    * (-(age / hit.decay_beats) as f32).exp()
            })
            .sum();
        let base = settings.circle_stroke_width;
        let maximum = settings.circle_max_stroke_width.max(base);
        base + (maximum - base) * energy.min(settings.shapes.stroke_energy_cap)
    }
}

fn apply_stroke_settings(settings: Res<VisualSettings>, mut configs: ResMut<GizmoConfigStore>) {
    if !settings.is_changed() {
        return;
    }
    if configs.config::<DefaultGizmoConfigGroup>().0.line.width != settings.triangle_stroke_width {
        configs.config_mut::<DefaultGizmoConfigGroup>().0.line.width =
            settings.triangle_stroke_width;
    }
}

fn apply_palette(
    palette: Res<ScenePalette>,
    settings: Option<Res<VisualSettings>>,
    mut shapes: Query<(&mut NoteGeometry, &PitchBlend)>,
    rings: Query<(&BassPulse, &Gizmo, &PitchBlend)>,
    mut assets: ResMut<Assets<GizmoAsset>>,
) {
    if !palette.is_changed() && !settings.as_ref().is_some_and(|s| s.is_changed()) {
        return;
    }
    let settings = settings.as_deref().cloned().unwrap_or_default();
    for (mut shape, blend) in &mut shapes {
        let color = palette.note_color_with(
            blend.value(&settings),
            shape.note.velocity,
            &settings.palettes,
        );
        if shape.color != color {
            shape.color = color;
        }
    }
    for (pulse, gizmo, blend) in &rings {
        let rgb = palette
            .note_color_with(
                blend.value(&settings),
                pulse.note.velocity,
                &settings.palettes,
            )
            .to_linear();
        let changed = assets.get(&gizmo.handle).is_some_and(|asset| {
            asset.strip_colors.iter().any(|c| {
                c.alpha.is_finite()
                    && (c.red != rgb.red || c.green != rgb.green || c.blue != rgb.blue)
            })
        });
        if changed && let Some(mut asset) = assets.get_mut(&gizmo.handle) {
            for color in &mut asset.strip_colors {
                if color.alpha.is_finite() {
                    color.red = rgb.red;
                    color.green = rgb.green;
                    color.blue = rgb.blue;
                }
            }
        }
    }
}

fn sync_scene(
    player: Res<MusicPlayer>,
    mut scene: ResMut<VisualScene>,
    shapes: Query<Entity, With<TransientGeometry>>,
    mut commands: Commands,
) {
    if let Some(song) = player.song_entity()
        && scene.song != Some(song)
    {
        // A replacement starts a fresh scene. At natural song end, existing bursts finish.
        for entity in &shapes {
            commands.entity(entity).try_despawn();
        }
        scene.song = Some(song);
    }
}

fn spawn_geometry(
    mut commands: Commands,
    mut approaches: MessageReader<MidiNoteApproachEvent>,
    players: Query<&MidiPlayback>,
    palette: Res<ScenePalette>,
    settings: Option<Res<VisualSettings>>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    for approach in approaches.read() {
        let note = approach.0;
        if is_bass_with(&note, settings.shapes.bass_cutoff) {
            continue;
        }
        let Ok(player) = players.get(note.song) else {
            continue;
        };
        let Some(clock) = player.position_seconds() else {
            continue;
        };
        let blend = PitchBlend(
            player
                .pitch_blend_option_at(note.seconds, note.key)
                .unwrap_or(f32::NAN),
        );
        commands.spawn((
            Name::new(format!(
                "Triangle / diamond: MIDI {} at {:.3}s",
                note.key, note.seconds
            )),
            NoteGeometry {
                note,
                clock,
                edge_fraction: rand::random::<f32>(),
                color: palette.note_color_with(
                    blend.value(&settings),
                    note.velocity,
                    &settings.palettes,
                ),
                phase: GeometryPhase::Triangle,
            },
            blend,
        ));
    }
}

fn spawn_bass_rings(
    mut commands: Commands,
    mut hits: MessageReader<MidiNoteEvent>,
    players: Query<&MidiPlayback>,
    palette: Res<ScenePalette>,
    mut assets: ResMut<Assets<GizmoAsset>>,
    mut rings: Query<(&mut BassPulse, &BassTiming)>,
    settings: Res<VisualSettings>,
) {
    let hits: Vec<_> = hits
        .read()
        .copied()
        .filter(|note| {
            note.kind == NoteKind::On
                && is_bass_with(note, settings.shapes.bass_cutoff)
                && players.contains(note.song)
        })
        .collect();
    for (mut ring, timing) in &mut rings {
        for hit in &hits {
            ring.react_with(hit, &settings.shapes, timing.0);
        }
    }
    for note in &hits {
        let player = players.get(note.song).expect("validated song");
        let mut ring = BassPulse {
            note: *note,
            clock: player.position_seconds().unwrap_or(note.seconds),
            stroke_hits: Vec::new(),
        };
        // Deferred spawns are not in the query yet. Account for every bass hit in
        // this frame, including chords and events caught up after a slow frame.
        for hit in &hits {
            ring.react_with(hit, &settings.shapes, settings.shapes.bass_expansion_beats);
        }
        let blend = PitchBlend(
            player
                .pitch_blend_option_at(note.seconds, note.key)
                .unwrap_or(f32::NAN),
        );
        let color =
            palette.note_color_with(blend.value(&settings), note.velocity, &settings.palettes);
        let mut geometry = GizmoAsset::new();
        let mut drum_offset = None;
        let (name, rotation) = if note.channel == DRUM_CHANNEL {
            let lowest = player.lowest_drum_key().unwrap_or(note.key);
            drum_offset = Some(usize::from(note.key.saturating_sub(lowest)));
            let sides = settings.shapes.drum_base_sides + drum_offset.unwrap();
            geometry.linestrip_2d(polygon_vertices(sides), color);
            (
                format!("Expanding drum polygon: MIDI {} / {sides} sides", note.key),
                Quat::from_rotation_z(rand::random::<f32>() * std::f32::consts::TAU),
            )
        } else {
            geometry
                .circle_2d(Isometry2d::IDENTITY, 1.0, color)
                .resolution(settings.shapes.circle_resolution as u32);
            (
                format!("Expanding bass circle: MIDI {}", note.key),
                Quat::IDENTITY,
            )
        };
        commands.spawn((
            Name::new(name),
            Gizmo {
                handle: assets.add(geometry),
                line_config: bevy::gizmos::config::GizmoLineConfig {
                    width: ring.stroke_width(&settings),
                    ..default()
                },
                ..default()
            },
            Transform::from_rotation(rotation),
            BassTiming(settings.shapes.bass_expansion_beats),
            BassGeometry {
                drum_offset,
                resolution: settings.shapes.circle_resolution,
                base_sides: settings.shapes.drum_base_sides,
            },
            ring,
            blend,
        ));
    }
}

fn polygon_vertices(sides: usize) -> impl Iterator<Item = Vec2> {
    (0..=sides).map(move |index| {
        Vec2::from_angle(std::f32::consts::TAU * (index % sides) as f32 / sides as f32)
    })
}

fn advance_clock(
    clock: &mut f64,
    song: Entity,
    players: &Query<&MidiPlayback>,
    delta: f64,
) -> bool {
    if let Ok(player) = players.get(song) {
        if let Some(position) = player.position_seconds() {
            *clock = position;
        }
        true
    } else {
        // Continue an already-triggered burst after the audio entity finishes.
        *clock += delta;
        false
    }
}

fn edge_point(fraction: f32, size: Vec2) -> Vec2 {
    let half = size * 0.5;
    let distance = fraction.rem_euclid(1.0) * 2.0 * (size.x + size.y);
    if distance < size.x {
        Vec2::new(-half.x + distance, -half.y)
    } else if distance < size.x + size.y {
        Vec2::new(half.x, -half.y + distance - size.x)
    } else if distance < 2.0 * size.x + size.y {
        Vec2::new(half.x - (distance - size.x - size.y), half.y)
    } else {
        Vec2::new(-half.x, half.y - (distance - 2.0 * size.x - size.y))
    }
}

fn flight_position(edge: Vec2, clock: f64, launch: f64, onset: f64) -> Vec2 {
    let remaining = ((onset - clock) / (onset - launch)).clamp(0.0, 1.0) as f32;
    edge * remaining
}

fn diamond_limit_with(size: Vec2, settings: &ShapeSettings) -> f32 {
    ((size.x + size.y) * settings.diamond_end_factor + settings.diamond_margin)
        .max(settings.diamond_start_radius)
}

fn diamond_radius_with(age: f64, size: Vec2, duration: f64, settings: &ShapeSettings) -> f32 {
    expansion_radius_with(
        age,
        duration,
        settings.diamond_start_radius,
        diamond_limit_with(size, settings),
        settings.diamond_expansion_curve,
    )
}

fn expansion_radius_with(age: f64, duration: f64, start: f32, end: f32, curve: MotionCurve) -> f32 {
    start.lerp(end, curve.sample((age / duration) as f32))
}

#[cfg(test)]
fn diamond_limit(size: Vec2) -> f32 {
    diamond_limit_with(size, &ShapeSettings::default())
}
#[cfg(test)]
fn diamond_radius(age: f64, size: Vec2) -> f32 {
    diamond_radius_with(age, size, 3.4, &ShapeSettings::default())
}

fn animate_geometry(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    players: Query<&MidiPlayback>,
    time: Res<Time<Real>>,
    settings: Option<Res<VisualSettings>>,
    mut shapes: Query<(
        Entity,
        &mut NoteGeometry,
        &mut Transform,
        &mut DiamondTiming,
    )>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let Ok(window) = windows.single() else {
        return;
    };
    let size = Vec2::new(window.width(), window.height());
    for (entity, mut shape, mut transform, mut timing) in &mut shapes {
        let song = shape.note.song;
        let alive = advance_clock(&mut shape.clock, song, &players, time.delta_secs_f64());
        let age = shape.clock - shape.note.seconds;
        if !alive && shape.phase == GeometryPhase::Triangle {
            commands.entity(entity).try_despawn();
            continue;
        }
        if age < 0.0 {
            let edge = edge_point(shape.edge_fraction, size);
            transform.translation = flight_position(
                edge,
                shape.clock,
                shape.note.approach_seconds,
                shape.note.seconds,
            )
            .extend(0.0);
            transform.rotation = Quat::from_rotation_z((-edge).to_angle());
            transform.scale = Vec3::splat(
                settings.shapes.triangle_base_size
                    + f32::from(shape.note.velocity) / 127.0
                        * settings.shapes.triangle_velocity_size,
            );
        } else {
            shape.phase = GeometryPhase::Diamond;
            let age = age_beats(&shape.note, shape.clock);
            // The curve clamps at its endpoint; retire by age rather than
            // waiting for a radius overshoot that will never happen.
            let duration = *timing
                .0
                .get_or_insert(settings.shapes.diamond_expansion_beats);
            if age >= duration {
                commands.entity(entity).try_despawn();
                continue;
            }
            let radius = diamond_radius_with(age, size, duration, &settings.shapes);
            transform.translation = Vec3::ZERO;
            transform.rotation = Quat::IDENTITY;
            transform.scale = Vec3::splat(radius);
        }
    }
}

fn animate_bass(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    players: Query<&MidiPlayback>,
    time: Res<Time<Real>>,
    mut pulses: Query<(
        Entity,
        &mut BassPulse,
        &mut Gizmo,
        &mut Transform,
        &BassTiming,
        &mut BassGeometry,
    )>,
    settings: Res<VisualSettings>,
    mut assets: ResMut<Assets<GizmoAsset>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let size = Vec2::new(window.width(), window.height());
    for (entity, mut pulse, mut gizmo, mut transform, timing, mut geometry) in &mut pulses {
        let song = pulse.note.song;
        advance_clock(&mut pulse.clock, song, &players, time.delta_secs_f64());
        let age = age_beats(&pulse.note, pulse.clock);
        let radius = bass_radius_with(age, size, timing.0, &settings.shapes);
        let opacity = bass_opacity(radius, size, &settings);
        if opacity <= 0.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        let clock = pulse.clock;
        pulse
            .stroke_hits
            .retain(|hit| hit.age_beats(clock) < hit.lifetime_beats);
        gizmo.line_config.width = pulse.stroke_width(&settings);
        transform.scale = Vec3::new(radius, radius, 1.0);
        let rebuild = if geometry.drum_offset.is_some() {
            geometry.base_sides != settings.shapes.drum_base_sides
        } else {
            geometry.resolution != settings.shapes.circle_resolution
        };
        if rebuild && let Some(mut asset) = assets.get_mut(&gizmo.handle) {
            let color = asset
                .strip_colors
                .iter()
                .find(|c| c.alpha.is_finite())
                .copied()
                .unwrap_or(LinearRgba::WHITE);
            let mut next = GizmoAsset::new();
            if let Some(offset) = geometry.drum_offset {
                next.linestrip_2d(
                    polygon_vertices(settings.shapes.drum_base_sides + offset),
                    color,
                );
            } else {
                next.circle_2d(Isometry2d::IDENTITY, 1.0, color)
                    .resolution(settings.shapes.circle_resolution as u32);
            }
            *asset = next;
            geometry.base_sides = settings.shapes.drum_base_sides;
            geometry.resolution = settings.shapes.circle_resolution;
        }
        // An unchanged asset stays resident on the GPU. Writing identical alpha
        // still emits a modification and recreates all four gizmo buffers.
        let opacity_changed = assets.get(&gizmo.handle).is_some_and(|asset| {
            asset
                .strip_colors
                .iter()
                .find(|color| color.alpha.is_finite())
                .is_some_and(|color| color.alpha != opacity)
        });
        if opacity_changed && let Some(mut asset) = assets.get_mut(&gizmo.handle) {
            // Set absolute alpha each frame: live fade settings can also restore opacity.
            for color in &mut asset.strip_colors {
                if color.alpha.is_finite() {
                    color.alpha = opacity;
                }
            }
        }
    }
}

fn bass_radius_with(age: f64, size: Vec2, duration: f64, settings: &ShapeSettings) -> f32 {
    let start = size.min_element() * settings.bass_start_fraction;
    let end = (size.length() * settings.bass_end_factor)
        .max(settings.min_despawn_radius)
        .max(size.min_element() * 0.5)
        .max(start);
    expansion_radius_with(age, duration, start, end, settings.bass_expansion_curve)
}

#[cfg(test)]
fn bass_radius(age: f64, size: Vec2) -> f32 {
    bass_radius_with(age, size, 6.3, &ShapeSettings::default())
}

fn bass_opacity(radius: f32, size: Vec2, settings: &VisualSettings) -> f32 {
    let nearest_edge = (size.min_element() * 0.5).max(1.0);
    let stroke_margin = settings
        .circle_max_stroke_width
        .max(settings.circle_stroke_width)
        * 0.5
        + settings.shapes.fade_margin;
    let fade_start = nearest_edge * settings.circle_fade_start - stroke_margin;
    // Extend the fade itself: retaining an already transparent entity would not
    // keep bass hits visible in shallow windows. Both radius requirements apply.
    let fade_end = (nearest_edge * settings.circle_fade_end - stroke_margin)
        .max(settings.shapes.min_despawn_radius)
        .max(nearest_edge);
    let span = (fade_end - fade_start).max(f32::EPSILON);
    let t = ((radius - fade_start) / span).clamp(0.0, 1.0);
    // Evaluate the remaining smoothstep directly to avoid rounding alpha to
    // zero just before the minimum radius in small windows.
    let remaining = 1.0 - t;
    remaining * remaining * (1.0 + 2.0 * t)
}

fn draw_geometry(
    mut gizmos: Gizmos,
    shapes: Query<(&NoteGeometry, &Transform)>,
    settings: Res<VisualSettings>,
) {
    for (shape, transform) in &shapes {
        let vertices: &[Vec2] = match shape.phase {
            GeometryPhase::Triangle if !settings.shapes.triangles_enabled => continue,
            GeometryPhase::Diamond if !settings.shapes.diamonds_enabled => continue,
            GeometryPhase::Triangle => &[
                Vec2::X,
                Vec2::new(-0.5, 0.866_025_4),
                Vec2::new(-0.5, -0.866_025_4),
                Vec2::X,
            ],
            GeometryPhase::Diamond => &[Vec2::Y, Vec2::X, Vec2::NEG_Y, Vec2::NEG_X, Vec2::Y],
        };
        gizmos.linestrip_2d(
            vertices
                .iter()
                .map(|point| transform.transform_point(point.extend(0.0)).truncate()),
            shape.color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use std::time::Duration;

    #[test]
    fn triangle_and_diamond_visibility_are_independent_and_preserve_note_lifetimes() {
        use bevy::gizmos::GizmoHandles;
        use std::any::TypeId;

        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .init_resource::<Assets<GizmoAsset>>()
            .init_gizmo_group::<DefaultGizmoConfigGroup>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiNoteEvent>()
            .add_systems(
                Update,
                (
                    spawn_geometry,
                    spawn_bass_rings,
                    animate_geometry,
                    draw_geometry,
                )
                    .chain(),
            );
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let mut playback = MidiPlayback::new(default());
        playback.schedule_start(0.0);
        let song = app.world_mut().spawn(playback).id();
        let triangle = MidiNoteEvent {
            song,
            seconds: 0.5,
            approach_seconds: 0.0,
            ..note(60, 0)
        };
        let diamond = MidiNoteEvent {
            seconds: 0.0,
            approach_seconds: -0.5,
            ..triangle
        };
        let counts = |app: &mut App| {
            let world = app.world_mut();
            (
                world.query::<&NoteGeometry>().iter(world).count(),
                world.query::<&BassPulse>().iter(world).count(),
            )
        };
        let drawn_vertices = |app: &App| {
            let world = app.world();
            let Some(handle) = world
                .resource::<GizmoHandles>()
                .handles()
                .get(&TypeId::of::<DefaultGizmoConfigGroup>())
                .and_then(Option::as_ref)
            else {
                return 0;
            };
            world
                .resource::<Assets<GizmoAsset>>()
                .get(handle)
                .unwrap()
                .strip_positions
                .iter()
                .filter(|position| position.is_finite())
                .count()
        };

        for note in [triangle, diamond] {
            app.world_mut().write_message(MidiNoteApproachEvent(note));
        }
        app.update();
        assert_eq!(counts(&mut app), (2, 0));
        assert_eq!(drawn_vertices(&app), 9); // Four triangle and five diamond vertices.

        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .triangles_enabled = false;
        app.update();
        assert_eq!(counts(&mut app), (2, 0));
        assert_eq!(drawn_vertices(&app), 5);

        // Approaches received while triangles are hidden still produce diamonds.
        for note in [triangle, diamond] {
            app.world_mut().write_message(MidiNoteApproachEvent(note));
        }
        for (key, channel) in [(36, 0), (60, DRUM_CHANNEL)] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(key, channel)
            });
        }
        app.update();
        assert_eq!(counts(&mut app), (4, 2));
        assert_eq!(drawn_vertices(&app), 10);

        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = true;
            settings.shapes.diamonds_enabled = false;
        }
        app.update();
        assert_eq!(drawn_vertices(&app), 8);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .triangles_enabled = false;
        app.update();
        assert_eq!(drawn_vertices(&app), 0);
        assert_eq!(counts(&mut app), (4, 2));
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = true;
            settings.shapes.diamonds_enabled = true;
        }
        app.update();
        assert_eq!(drawn_vertices(&app), 18);

        // Hidden phases still expire rather than accumulating invisible entities.
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = false;
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(2.0));
        app.update();
        assert_eq!(counts(&mut app), (0, 2));
        assert_eq!(drawn_vertices(&app), 0);
    }

    #[test]
    fn live_shape_size_changes_keep_an_existing_diamonds_retirement_deadline() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let entity = app
            .world_mut()
            .spawn(NoteGeometry {
                note: note(60, 0),
                edge_fraction: 0.0,
                color: Color::WHITE,
                phase: GeometryPhase::Diamond,
                clock: 0.0,
            })
            .id();
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert_eq!(app.world().get::<Transform>(entity).unwrap().scale.x, 16.0);
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.diamond_start_radius = 40.0;
            settings.shapes.diamond_expansion_beats = 30.0;
        }
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert_eq!(app.world().get::<Transform>(entity).unwrap().scale.x, 40.0);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(1.71));
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert!(app.world().get_entity(entity).is_err());
    }

    #[test]
    fn editing_palette_colors_recolors_active_shapes_without_switching_palette_or_phase() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .init_resource::<Assets<GizmoAsset>>()
            .add_systems(Update, apply_palette);
        let entity = app
            .world_mut()
            .spawn((
                NoteGeometry {
                    note: note(60, 0),
                    edge_fraction: 0.4,
                    color: Color::WHITE,
                    phase: GeometryPhase::Diamond,
                    clock: 0.25,
                },
                PitchBlend(0.0),
            ))
            .id();
        app.update();
        let before = app.world().get::<NoteGeometry>(entity).unwrap().color;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .palettes
            .colors[0][1] = [0, 255, 0];
        app.update();
        let shape = app.world().get::<NoteGeometry>(entity).unwrap();
        assert_ne!(shape.color, before);
        let color = shape.color.to_linear();
        assert!(color.green > 0.7 && color.red.abs() < 0.0001 && color.blue.abs() < 0.0001);
        assert_eq!(shape.clock, 0.25);
        assert_eq!(shape.phase, GeometryPhase::Diamond);
        assert_eq!(*app.world().resource::<ScenePalette>(), ScenePalette::Neon);
    }

    fn note(key: u8, channel: u8) -> MidiNoteEvent {
        MidiNoteEvent {
            song: Entity::PLACEHOLDER,
            seconds: 0.0,
            approach_seconds: -0.5,
            end_seconds: None,
            track: 0,
            channel,
            key,
            velocity: 100,
            kind: NoteKind::On,
        }
    }

    fn stroke_hit(seconds: f64, velocity: u8) -> StrokeHit {
        StrokeHit {
            seconds,
            velocity,
            beat_seconds: 0.5,
            lifetime_beats: 2.2,
            decay_beats: 0.5,
        }
    }

    #[test]
    fn visual_tempos_scale_bass_reactions_and_diamond_durations_in_beats() {
        let settings = VisualSettings::default();
        for bpm in [60.0, 120.0, 240.0] {
            let beat = 60.0 / bpm;
            let onset = 10.0;
            let bass = MidiNoteEvent {
                seconds: onset,
                approach_seconds: onset - beat,
                velocity: 127,
                ..note(36, 0)
            };
            let mut pulse = BassPulse {
                note: bass,
                clock: onset,
                stroke_hits: Vec::new(),
            };
            pulse.react(&bass);
            assert_eq!(
                pulse.stroke_width(&settings),
                settings.circle_max_stroke_width
            );
            pulse.clock = onset + beat * STROKE_REACTION_BEATS * 0.5;
            assert!(pulse.stroke_width(&settings) > settings.circle_stroke_width);
            pulse.clock = onset + beat * STROKE_REACTION_BEATS * 1.01;
            assert_eq!(pulse.stroke_width(&settings), settings.circle_stroke_width);
            pulse.stroke_hits.clear();
            for beats in [BASS_EXPANSION_BEATS * 0.99, BASS_EXPANSION_BEATS * 1.01] {
                pulse.react(&MidiNoteEvent {
                    seconds: onset + beats * beat,
                    approach_seconds: onset + (beats - 1.0) * beat,
                    ..bass
                });
            }
            assert_eq!(pulse.stroke_hits.len(), 1); // Only the hit before expansion ends.

            let mut app = App::new();
            app.init_resource::<Time<Real>>();
            app.world_mut().spawn((Window::default(), PrimaryWindow));
            let diamond = app
                .world_mut()
                .spawn(NoteGeometry {
                    note: MidiNoteEvent { key: 60, ..bass },
                    clock: onset,
                    edge_fraction: 0.3,
                    color: Color::WHITE,
                    phase: GeometryPhase::Diamond,
                })
                .id();
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(
                    beat * DIAMOND_EXPANSION_BEATS * 0.99,
                ));
            app.world_mut().run_system_once(animate_geometry).unwrap();
            assert!(app.world().get_entity(diamond).is_ok());
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(
                    beat * DIAMOND_EXPANSION_BEATS * 0.02,
                ));
            app.world_mut().run_system_once(animate_geometry).unwrap();
            assert!(app.world().get_entity(diamond).is_err());
        }
    }

    #[test]
    fn later_stroke_hits_capture_their_own_visual_beat_length() {
        let settings = VisualSettings::default();
        for bpm in [60.0, 240.0] {
            let beat = 60.0 / bpm;
            let hit = MidiNoteEvent {
                seconds: 0.25,
                approach_seconds: 0.25 - beat,
                ..note(36, 0)
            };
            let mut pulse = BassPulse {
                note: note(36, 0),
                clock: 0.25,
                stroke_hits: Vec::new(),
            };
            pulse.react(&hit);
            pulse.clock = hit.seconds + STROKE_REACTION_BEATS * 0.5 * beat;
            assert!(pulse.stroke_width(&settings) > settings.circle_stroke_width);
            pulse.clock = hit.seconds + STROKE_REACTION_BEATS * beat * 1.01;
            assert_eq!(pulse.stroke_width(&settings), settings.circle_stroke_width);
        }
    }

    #[test]
    fn percussion_and_low_pitches_drive_bass() {
        assert!(is_bass(&note(47, 0)));
        assert!(is_bass(&note(100, 9)));
        assert!(!is_bass(&note(48, 0)));
        assert!(!is_bass(&note(100, 8)));
    }

    #[test]
    fn spawned_triangles_and_bass_drum_strokes_keep_each_notes_pitch_and_velocity() {
        use crate::midi::{MidiSequence, SongStage, TimedNote};

        let mut inputs = Vec::new();
        for (seconds, keys) in [(0.0, [24, 48, 72]), (5.0, [60, 72, 84])] {
            for (index, key) in keys.into_iter().enumerate() {
                for velocity in [1, 64, 127] {
                    for channel in [0, DRUM_CHANNEL] {
                        inputs.push((seconds, key, velocity, channel, index as f32 / 2.0));
                    }
                }
            }
        }
        for palette in ScenePalette::ALL {
            let mut app = App::new();
            app.add_plugins(MinimalPlugins)
                .insert_resource(palette)
                .init_resource::<Assets<GizmoAsset>>()
                .init_resource::<VisualSettings>()
                .add_message::<MidiNoteApproachEvent>()
                .add_message::<MidiNoteEvent>()
                .add_systems(Update, (spawn_geometry, spawn_bass_rings).chain());
            let sequence = MidiSequence {
                notes: inputs
                    .iter()
                    .map(|&(seconds, key, velocity, channel, _)| TimedNote {
                        seconds,
                        approach_seconds: seconds - 0.5,
                        track: 0,
                        channel,
                        key,
                        velocity,
                        kind: NoteKind::On,
                    })
                    .collect(),
                stages: vec![
                    SongStage {
                        seconds: 0.0,
                        label: "intro".into(),
                    },
                    SongStage {
                        seconds: 5.0,
                        label: "verse".into(),
                    },
                ],
                ..default()
            };
            let mut playback = MidiPlayback::new(sequence);
            playback.schedule_start(0.0);
            let song = app.world_mut().spawn(playback).id();
            for &(seconds, key, velocity, channel, _) in &inputs {
                let note = MidiNoteEvent {
                    song,
                    seconds,
                    approach_seconds: seconds - 0.5,
                    velocity,
                    ..note(key, channel)
                };
                app.world_mut().write_message(MidiNoteApproachEvent(note));
                app.world_mut().write_message(note);
            }
            app.update();
            let world = app.world_mut();
            let expected_blend = |note: MidiNoteEvent| {
                inputs
                    .iter()
                    .find(|&&(seconds, key, velocity, channel, _)| {
                        seconds == note.seconds
                            && key == note.key
                            && velocity == note.velocity
                            && channel == note.channel
                    })
                    .unwrap()
                    .4
            };
            let mut triangles = world.query::<(&NoteGeometry, &PitchBlend)>();
            assert_eq!(triangles.iter(world).count(), 15);
            for (shape, blend) in triangles.iter(world) {
                assert_eq!(blend.0, expected_blend(shape.note));
                assert_eq!(
                    shape.color,
                    palette.note_color(expected_blend(shape.note), shape.note.velocity)
                );
            }
            let mut rings = world.query::<(&BassPulse, &Gizmo, &PitchBlend)>();
            assert_eq!(rings.iter(world).count(), 21);
            let assets = world.resource::<Assets<GizmoAsset>>();
            for (pulse, gizmo, blend) in rings.iter(world) {
                assert_eq!(blend.0, expected_blend(pulse.note));
                let expected = palette
                    .note_color(expected_blend(pulse.note), pulse.note.velocity)
                    .to_linear();
                let asset = assets.get(&gizmo.handle).unwrap();
                for color in asset
                    .strip_colors
                    .iter()
                    .filter(|color| color.alpha.is_finite())
                {
                    assert_eq!(*color, expected);
                }
            }
        }
    }

    #[test]
    fn palette_switch_recolors_active_notes_without_resetting_ring_alpha_or_expansion() {
        let mut app = App::new();
        app.init_resource::<ScenePalette>()
            .init_resource::<Assets<GizmoAsset>>();
        let mut asset = GizmoAsset::new();
        asset.circle_2d(
            Isometry2d::IDENTITY,
            1.0,
            ScenePalette::Neon.note_color(0.25, 40),
        );
        for color in &mut asset.strip_colors {
            if color.alpha.is_finite() {
                color.alpha = 0.35;
            }
        }
        let handle = app
            .world_mut()
            .resource_mut::<Assets<GizmoAsset>>()
            .add(asset);
        let ring = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: MidiNoteEvent {
                        velocity: 40,
                        ..note(36, 0)
                    },
                    clock: 0.27,
                    stroke_hits: vec![stroke_hit(0.0, 100)],
                },
                Gizmo {
                    handle: handle.clone(),
                    ..default()
                },
                Transform::from_rotation(Quat::from_rotation_z(0.7)),
                PitchBlend(0.25),
            ))
            .id();
        let shape = app
            .world_mut()
            .spawn((
                NoteGeometry {
                    note: MidiNoteEvent {
                        velocity: 110,
                        ..note(60, 0)
                    },
                    clock: 0.2,
                    phase: GeometryPhase::Diamond,
                    edge_fraction: 0.3,
                    color: ScenePalette::Neon.note_color(0.75, 110),
                },
                PitchBlend(0.75),
            ))
            .id();
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        app.world_mut().run_system_once(apply_palette).unwrap();
        assert_eq!(
            app.world().get::<NoteGeometry>(shape).unwrap().color,
            ScenePalette::Aurora.note_color(0.75, 110)
        );
        let shape = app.world().get::<NoteGeometry>(shape).unwrap();
        assert_eq!(shape.clock, 0.2);
        assert_eq!(shape.phase, GeometryPhase::Diamond);
        let pulse = app.world().get::<BassPulse>(ring).unwrap();
        assert_eq!(pulse.clock, 0.27);
        assert_eq!(pulse.stroke_hits, [stroke_hit(0.0, 100)]);
        assert_eq!(
            app.world().get::<Transform>(ring).unwrap().rotation,
            Quat::from_rotation_z(0.7)
        );
        let assets = app.world().resource::<Assets<GizmoAsset>>();
        let expected = ScenePalette::Aurora.note_color(0.25, 40).to_linear();
        for color in &assets.get(&handle).unwrap().strip_colors {
            if color.alpha.is_nan() {
                assert!(color.red.is_nan() && color.green.is_nan() && color.blue.is_nan());
                continue;
            }
            assert_eq!(
                [color.red, color.green, color.blue],
                [expected.red, expected.green, expected.blue]
            );
            assert_eq!(color.alpha, 0.35);
        }
    }

    #[test]
    fn edge_points_stay_on_the_perimeter_for_any_window_shape() {
        for size in [Vec2::new(1280.0, 720.0), Vec2::new(400.0, 900.0)] {
            let half = size * 0.5;
            for step in 0..1000 {
                let point = edge_point(step as f32 / 1000.0, size);
                assert!(point.x.abs() <= half.x + 0.001 && point.y.abs() <= half.y + 0.001);
                assert!(
                    (point.x.abs() - half.x).abs() < 0.001
                        || (point.y.abs() - half.y).abs() < 0.001
                );
            }
        }
    }

    #[test]
    fn every_flight_reaches_the_center_on_its_note_deadline() {
        for edge in [Vec2::new(640.0, 30.0), Vec2::new(-200.0, -360.0)] {
            for beat in [0.333, 0.5, 0.75, 1.0] {
                let launch = 4.0 - beat;
                assert_eq!(flight_position(edge, launch, launch, 4.0), edge);
                assert!(
                    (flight_position(edge, 4.0 - beat * 0.5, launch, 4.0) - edge * 0.5).length()
                        < 0.001
                );
                assert_eq!(flight_position(edge, 4.0, launch, 4.0), Vec2::ZERO);
                assert_eq!(flight_position(edge, 4.05, launch, 4.0), Vec2::ZERO);
            }
        }
    }

    #[test]
    fn expanding_shapes_ease_out_circularly_and_clamp_at_their_edges() {
        for size in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(400.0, 900.0),
            Vec2::splat(200.0),
        ] {
            let bass_start = size.min_element() * 0.095;
            let bass_end = (size.length() * 0.5).max(BASS_MIN_DESPAWN_RADIUS);
            let diamond_end = diamond_limit(size);
            assert_eq!(bass_radius(-1.0, size), bass_start);
            assert_eq!(diamond_radius(-1.0, size), 16.0);
            assert!((bass_radius(BASS_EXPANSION_BEATS, size) - bass_end).abs() < 0.001);
            assert!((diamond_radius(DIAMOND_EXPANSION_BEATS, size) - diamond_end).abs() < 0.001);
            assert!((bass_radius(20.0, size) - bass_end).abs() < 0.001);
            assert!((diamond_radius(20.0, size) - diamond_end).abs() < 0.001);
            let bass_mid = (bass_radius(BASS_EXPANSION_BEATS * 0.5, size) - bass_start)
                / (bass_end - bass_start);
            let diamond_mid =
                (diamond_radius(DIAMOND_EXPANSION_BEATS * 0.5, size) - 16.0) / (diamond_end - 16.0);
            // CircularOut completes about 86.6% of the distance at half-time.
            assert!((bass_mid - 0.8660254).abs() < 0.00001);
            assert!((diamond_mid - 0.8660254).abs() < 0.00001);
            let early = bass_radius(BASS_EXPANSION_BEATS * 0.25, size) - bass_start;
            let late = bass_end - bass_radius(BASS_EXPANSION_BEATS * 0.75, size);
            assert!(early > late);

            let mut settings = ShapeSettings {
                bass_expansion_curve: MotionCurve::Linear,
                diamond_expansion_curve: MotionCurve::QuadraticIn,
                ..default()
            };
            let bass_mid = bass_radius_with(
                BASS_EXPANSION_BEATS * 0.5,
                size,
                BASS_EXPANSION_BEATS,
                &settings,
            );
            let diamond_mid = diamond_radius_with(
                DIAMOND_EXPANSION_BEATS * 0.5,
                size,
                DIAMOND_EXPANSION_BEATS,
                &settings,
            );
            assert!((bass_mid - bass_start.lerp(bass_end, 0.5)).abs() < 0.001);
            assert!((diamond_mid - 16.0_f32.lerp(diamond_end, 0.25)).abs() < 0.001);

            settings.bass_expansion_curve = MotionCurve::QuadraticIn;
            assert_eq!(
                diamond_radius_with(
                    DIAMOND_EXPANSION_BEATS * 0.5,
                    size,
                    DIAMOND_EXPANSION_BEATS,
                    &settings,
                ),
                diamond_mid
            );
            let bass_mid = bass_radius_with(
                BASS_EXPANSION_BEATS * 0.5,
                size,
                BASS_EXPANSION_BEATS,
                &settings,
            );
            assert!((bass_mid - bass_start.lerp(bass_end, 0.25)).abs() < 0.001);
            settings.diamond_expansion_curve = MotionCurve::Linear;
            assert_eq!(
                bass_radius_with(
                    BASS_EXPANSION_BEATS * 0.5,
                    size,
                    BASS_EXPANSION_BEATS,
                    &settings,
                ),
                bass_mid
            );
            let diamond_mid = diamond_radius_with(
                DIAMOND_EXPANSION_BEATS * 0.5,
                size,
                DIAMOND_EXPANSION_BEATS,
                &settings,
            );
            assert!((diamond_mid - 16.0_f32.lerp(diamond_end, 0.5)).abs() < 0.001);
        }
    }

    #[test]
    fn bass_fade_requires_both_minimum_radius_and_nearest_edge() {
        for settings in [
            VisualSettings::default(),
            VisualSettings {
                circle_fade_start: 0.0,
                circle_fade_end: 0.05,
                circle_max_stroke_width: 40.0,
                ..default()
            },
        ] {
            for size in [
                Vec2::new(3200.0, 240.0),
                Vec2::new(240.0, 3200.0),
                Vec2::splat(200.0),
                Vec2::new(1600.0, 1200.0),
            ] {
                let fade_end = BASS_MIN_DESPAWN_RADIUS.max(size.min_element() * 0.5);
                assert!(bass_opacity(fade_end - 1.0, size, &settings) > 0.0);
                assert_eq!(bass_opacity(fade_end, size, &settings), 0.0);
                assert_eq!(bass_opacity(fade_end + 1.0, size, &settings), 0.0);
                let mut previous_opacity = 1.0;
                for step in 0..=100 {
                    let radius = bass_radius(BASS_EXPANSION_BEATS * f64::from(step) / 100.0, size);
                    let opacity = bass_opacity(radius, size, &settings);
                    assert!((0.0..=1.0).contains(&opacity));
                    assert!(opacity <= previous_opacity);
                    previous_opacity = opacity;
                }
                assert_eq!(previous_opacity, 0.0);
            }
        }
    }

    #[test]
    fn bass_rings_stay_visible_before_the_radius_limit_and_eventually_despawn() {
        for size in [
            Vec2::new(3200.0, 240.0),
            Vec2::new(240.0, 3200.0),
            Vec2::splat(200.0),
            Vec2::new(1600.0, 1200.0),
        ] {
            let mut app = App::new();
            app.init_resource::<Time<Real>>()
                .init_resource::<VisualSettings>()
                .init_resource::<Assets<GizmoAsset>>();
            app.world_mut().spawn((
                Window {
                    resolution: (size.x as u32, size.y as u32).into(),
                    ..default()
                },
                PrimaryWindow,
            ));
            let mut asset = GizmoAsset::new();
            asset.circle_2d(Isometry2d::IDENTITY, 1.0, Color::WHITE);
            let handle = app
                .world_mut()
                .resource_mut::<Assets<GizmoAsset>>()
                .add(asset);
            let ring = app
                .world_mut()
                .spawn((
                    BassPulse {
                        note: note(36, 0),
                        clock: 0.0,
                        stroke_hits: Vec::new(),
                    },
                    Gizmo {
                        handle: handle.clone(),
                        ..default()
                    },
                ))
                .id();
            let minimum_radius = BASS_MIN_DESPAWN_RADIUS.max(size.min_element() * 0.5);
            // Follow actual entities and uploaded alpha across the entire lifetime,
            // including after audio ends and in windows smaller than the minimum radius.
            let mut last_radius = 0.0;
            for _ in 0..=1000 {
                app.world_mut().run_system_once(animate_bass).unwrap();
                if app.world().get_entity(ring).is_err() {
                    assert!(
                        last_radius >= minimum_radius * 0.98,
                        "ring retired early at {size:?}"
                    );
                    break;
                }
                let radius = app.world().get::<Transform>(ring).unwrap().scale.x;
                assert!(radius < minimum_radius);
                last_radius = radius;
                assert!(
                    app.world()
                        .resource::<Assets<GizmoAsset>>()
                        .get(&handle)
                        .unwrap()
                        .strip_colors[0]
                        .alpha
                        > 0.0
                );
                app.world_mut()
                    .resource_mut::<Time<Real>>()
                    .advance_by(Duration::from_secs_f64(BASS_EXPANSION_BEATS * 0.5 / 1000.0));
            }
            assert!(
                app.world().get_entity(ring).is_err(),
                "ring leaked at {size:?}"
            );
        }
    }

    #[test]
    fn drum_pitches_spawn_polygons_starting_with_triangles_and_independent_fixed_rotations() {
        use crate::midi::{MidiSequence, TimedNote};

        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Assets<GizmoAsset>>()
            .init_resource::<ScenePalette>()
            .init_resource::<VisualSettings>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, spawn_bass_rings);
        let sequence = |lowest| MidiSequence {
            bpm: None,
            notes: vec![TimedNote {
                seconds: 20.0,
                approach_seconds: 19.5,
                track: 0,
                channel: DRUM_CHANNEL,
                key: lowest,
                velocity: 100,
                kind: NoteKind::On,
            }],
            ..default()
        };
        let song = app.world_mut().spawn(MidiPlayback::new(sequence(35))).id();
        let other_song = app.world_mut().spawn(MidiPlayback::new(sequence(60))).id();
        for (song, key) in [
            (song, 35),
            (song, 36),
            (song, 38),
            (song, 51),
            (other_song, 60),
            (other_song, 61),
        ] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(key, DRUM_CHANNEL)
            });
        }
        // Repeated hits of a single pitch need separate orientations too.
        for _ in 0..8 {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(35, DRUM_CHANNEL)
            });
        }
        // Note-off is not another burst.
        app.world_mut().write_message(MidiNoteEvent {
            song,
            kind: NoteKind::Off,
            ..note(35, DRUM_CHANNEL)
        });
        app.update();

        let mut rotations = Vec::new();
        {
            let world = app.world_mut();
            let mut query = world.query::<(Entity, &BassPulse, &Gizmo, &Transform)>();
            let assets = world.resource::<Assets<GizmoAsset>>();
            assert_eq!(query.iter(world).count(), 14);
            for (entity, pulse, gizmo, transform) in query.iter(world) {
                let sides = match pulse.note.key {
                    35 | 60 => 3,
                    36 | 61 => 4,
                    38 => 6,
                    51 => 19,
                    _ => unreachable!(),
                };
                let asset = assets.get(&gizmo.handle).unwrap();
                let vertices: Vec<_> = asset
                    .strip_positions
                    .iter()
                    .copied()
                    .filter(|point| point.is_finite())
                    .collect();
                assert_eq!(vertices.len(), sides + 1);
                for vertex in &vertices {
                    assert!((vertex.length() - 1.0).abs() < 1e-6);
                }
                assert_eq!(vertices[0], *vertices.last().unwrap());
                // Equal edges distinguish a regular polygon from a repeated line.
                let edge = vertices[0].distance(vertices[1]);
                for pair in vertices.windows(2) {
                    assert!((pair[0].distance(pair[1]) - edge).abs() < 1e-6);
                }
                let expected = ScenePalette::Neon
                    .note_color(0.5, pulse.note.velocity)
                    .to_linear();
                for color in asset
                    .strip_colors
                    .iter()
                    .filter(|color| color.alpha.is_finite())
                {
                    assert_eq!(*color, expected);
                }
                assert_eq!(transform.translation, Vec3::ZERO);
                rotations.push((entity, transform.rotation));
            }
        }
        assert!(
            rotations
                .iter()
                .any(|(_, rotation)| *rotation != rotations[0].1)
        );

        app.world_mut().spawn((Window::default(), PrimaryWindow));
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_millis(200));
        app.world_mut().run_system_once(animate_bass).unwrap();
        for (entity, rotation) in rotations {
            let transform = app.world().get::<Transform>(entity).unwrap();
            assert_eq!(transform.rotation, rotation);
            assert!(transform.scale.x > 1.0);
        }
    }

    #[test]
    fn later_bass_and_drum_hits_thicken_all_active_rings_without_resetting_them() {
        let settings = VisualSettings::default();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<Assets<GizmoAsset>>()
            .init_resource::<ScenePalette>()
            .init_resource::<VisualSettings>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, spawn_bass_rings);
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(Default::default()))
            .id();
        let hit = |seconds, key, channel, kind| MidiNoteEvent {
            song,
            seconds,
            approach_seconds: seconds - 0.5,
            key,
            channel,
            kind,
            ..note(key, channel)
        };
        app.world_mut().write_message(hit(0.0, 36, 0, NoteKind::On));
        app.update();
        let (first, original_color) = {
            let world = app.world_mut();
            let mut query = world.query::<(Entity, &BassPulse, &Gizmo)>();
            let (entity, pulse, gizmo) = query.single(world).unwrap();
            assert_eq!(pulse.note.key, 36);
            let color = world
                .resource::<Assets<GizmoAsset>>()
                .get(&gizmo.handle)
                .unwrap()
                .buffer()
                .strip_colors[0];
            (entity, color)
        };
        app.world_mut().get_mut::<BassPulse>(first).unwrap().clock = 0.25;
        let before = app
            .world()
            .get::<BassPulse>(first)
            .unwrap()
            .stroke_width(&settings);
        // A high percussion pitch is bass too. Melody and note-off must not add rings.
        app.world_mut()
            .write_message(hit(0.25, 100, 9, NoteKind::On));
        app.world_mut()
            .write_message(hit(0.25, 43, 0, NoteKind::On));
        app.world_mut()
            .write_message(hit(0.25, 60, 0, NoteKind::On));
        app.world_mut()
            .write_message(hit(0.25, 36, 0, NoteKind::Off));
        app.update();
        let pulse = app.world().get::<BassPulse>(first).unwrap();
        assert!(pulse.stroke_width(&settings) > before);
        assert_eq!(pulse.stroke_hits.len(), 3);
        assert_eq!(pulse.note.seconds, 0.0);
        assert_eq!(pulse.note.key, 36);
        let gizmo = app.world().get::<Gizmo>(first).unwrap();
        assert_eq!(
            app.world()
                .resource::<Assets<GizmoAsset>>()
                .get(&gizmo.handle)
                .unwrap()
                .buffer()
                .strip_colors[0],
            original_color
        );
        let world = app.world_mut();
        let mut query = world.query::<&mut BassPulse>();
        assert_eq!(query.iter(world).count(), 3);
        for mut ring in query.iter_mut(world) {
            ring.clock = 0.5;
        }
        app.world_mut().write_message(hit(0.5, 40, 0, NoteKind::On));
        app.update();
        let world = app.world_mut();
        let mut query = world.query::<&BassPulse>();
        assert_eq!(query.iter(world).count(), 4);
        for ring in query.iter(world) {
            assert_eq!(ring.stroke_hits.last().unwrap().seconds, 0.5);
            assert!(ring.stroke_width(&settings) > settings.circle_stroke_width);
        }
    }

    #[test]
    fn fading_ring_finishes_after_audio_and_stroke_reactions_decay() {
        let settings = VisualSettings::default();
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<Assets<GizmoAsset>>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let mut pulse = BassPulse {
            note: note(36, 0),
            clock: 0.0,
            stroke_hits: vec![stroke_hit(0.0, 127)],
        };
        assert!(pulse.stroke_width(&settings) > settings.circle_stroke_width);
        pulse.clock = STROKE_REACTION_BEATS * beat_seconds(&pulse.note) * 1.01;
        assert_eq!(pulse.stroke_width(&settings), settings.circle_stroke_width);
        let circle = app
            .world_mut()
            .spawn((
                BassPulse {
                    clock: 0.0,
                    stroke_hits: Vec::new(),
                    ..pulse
                },
                Gizmo::default(),
            ))
            .id();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_millis(20));
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert!(app.world().get_entity(circle).is_ok());
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(BASS_EXPANSION_BEATS * 0.5));
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert!(app.world().get_entity(circle).is_err());
    }

    #[test]
    fn rings_only_upload_assets_when_opacity_changes() {
        use bevy::asset::AssetEvent;

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<GizmoAsset>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(Default::default()))
            .id();
        let mut geometry = GizmoAsset::new();
        geometry.circle_2d(Isometry2d::IDENTITY, 1.0, Color::WHITE);
        let handle = app
            .world_mut()
            .resource_mut::<Assets<GizmoAsset>>()
            .add(geometry);
        let ring = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: MidiNoteEvent {
                        song,
                        ..note(36, 0)
                    },
                    clock: 0.0,
                    stroke_hits: Vec::new(),
                },
                Gizmo {
                    handle: handle.clone(),
                    ..default()
                },
            ))
            .id();
        // Run manually so the visual clock can be held still, just as when paused.
        let uploads = |app: &mut App| {
            app.world_mut().run_system_once(animate_bass).unwrap();
            app.update(); // Flush asset notifications into messages for the renderer.
            app.world_mut()
                .resource_mut::<Messages<AssetEvent<GizmoAsset>>>()
                .drain()
                .filter(|event| event.is_modified(handle.id()))
                .count()
        };
        assert_eq!(uploads(&mut app), 0); // Initially opaque: reuse the spawn upload.
        assert_eq!(uploads(&mut app), 0);
        let size = Vec2::new(Window::default().width(), Window::default().height());
        let settings = app.world().resource::<VisualSettings>();
        let fade_time = (1..=1000)
            .map(|step| BASS_EXPANSION_BEATS * 0.5 * f64::from(step) / 1000.0)
            .find(|&age| {
                (0.1..0.9).contains(&bass_opacity(bass_radius(age / 0.5, size), size, settings))
            })
            .unwrap();
        app.world_mut().get_mut::<BassPulse>(ring).unwrap().clock = fade_time;
        assert_eq!(uploads(&mut app), 1); // Entering the fade band changes alpha.
        assert_eq!(uploads(&mut app), 0); // Paused at the same alpha: no new upload.
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .circle_fade_start = 0.95;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .circle_fade_end = 1.0;
        assert_eq!(uploads(&mut app), 1); // Live fade edits can restore opacity.
        assert_eq!(uploads(&mut app), 0);
    }

    #[test]
    fn live_stroke_and_fade_settings_update_an_active_ring_and_preserve_its_pitch() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<Assets<GizmoAsset>>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        // Find a visible point in the fade band without assuming linear motion
        // or a particular set of user-adjusted default fade settings.
        let size = Vec2::new(Window::default().width(), Window::default().height());
        let settings = app.world().resource::<VisualSettings>();
        let fade_time = (1..=1000)
            .map(|step| BASS_EXPANSION_BEATS * f64::from(step) / 1000.0 * 0.5)
            .find(|&age| {
                (0.1..0.9).contains(&bass_opacity(bass_radius(age / 0.5, size), size, settings))
            })
            .expect("the ring must pass through a partial fade");
        let mut asset = GizmoAsset::new();
        asset.circle_2d(
            Isometry2d::IDENTITY,
            1.0,
            ScenePalette::Neon.note_color(0.5, 100),
        );
        let handle = app
            .world_mut()
            .resource_mut::<Assets<GizmoAsset>>()
            .add(asset);
        let original = app
            .world()
            .resource::<Assets<GizmoAsset>>()
            .get(&handle)
            .unwrap()
            .strip_colors[0];
        let circle = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: note(36, 0),
                    clock: 0.0,
                    stroke_hits: vec![stroke_hit(0.0, 127)],
                },
                Gizmo {
                    handle: handle.clone(),
                    ..default()
                },
            ))
            .id();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(fade_time));
        app.world_mut().run_system_once(animate_bass).unwrap();
        let faded = app
            .world()
            .resource::<Assets<GizmoAsset>>()
            .get(&handle)
            .unwrap()
            .strip_colors[0];
        assert!(faded.alpha > 0.0 && faded.alpha < 1.0);
        assert_eq!(
            [faded.red, faded.green, faded.blue],
            [original.red, original.green, original.blue]
        );
        let width_before = app.world().get::<Gizmo>(circle).unwrap().line_config.width;
        app.world_mut()
            .get_mut::<BassPulse>(circle)
            .unwrap()
            .react(&MidiNoteEvent {
                seconds: fade_time,
                velocity: 127,
                ..note(36, 0)
            });
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.circle_stroke_width = 4.0;
            settings.circle_max_stroke_width = 20.0;
            settings.circle_fade_start = 0.9;
            settings.circle_fade_end = 1.0;
        }
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::ZERO);
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert_eq!(
            app.world()
                .resource::<Assets<GizmoAsset>>()
                .get(&handle)
                .unwrap()
                .strip_colors[0]
                .alpha,
            1.0
        );
        let width = app.world().get::<Gizmo>(circle).unwrap().line_config.width;
        assert!(width > width_before && width <= 20.0);
        *app.world_mut().resource_mut::<VisualSettings>() = VisualSettings::default();
        app.world_mut().run_system_once(animate_bass).unwrap();
        let reset = app
            .world()
            .resource::<Assets<GizmoAsset>>()
            .get(&handle)
            .unwrap()
            .strip_colors[0]
            .alpha;
        assert!((reset - faded.alpha).abs() < 1e-6);
    }

    #[test]
    fn a_final_diamond_finishes_after_audio_ends_and_then_despawns() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let burst = app
            .world_mut()
            .spawn(NoteGeometry {
                note: note(60, 0),
                edge_fraction: 0.3,
                color: ScenePalette::Neon.note_color(0.5, 100),
                phase: GeometryPhase::Diamond,
                clock: 0.1,
            })
            .id();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_millis(100));
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert!(app.world().get_entity(burst).is_ok());
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(DIAMOND_EXPANSION_BEATS * 0.5));
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert!(app.world().get_entity(burst).is_err());
    }
}
