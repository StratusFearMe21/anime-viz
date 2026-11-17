//! Geometric note visuals, animated against the same clock as audio playback.

use bevy::{prelude::*, window::PrimaryWindow};

use crate::{
    midi::{DRUM_CHANNEL, NoteKind},
    midi_playback::{
        MidiNoteApproachEvent, MidiNoteEvent, MidiPlayback, MidiPlaybackSystems, MidiSeekEvent,
        VisualBeatClock,
    },
    note_outline::{NoteOutline, NoteOutlinePlugin, OutlineShape, sync_meshes},
    player::{MusicPlayer, PlaybackTime},
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::{MotionCurve, ShapeSettings, VisualSettings},
};

pub struct VisualizerPlugin;

impl Plugin for VisualizerPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(NoteOutlinePlugin)
            .init_resource::<ScenePalette>()
            .init_resource::<VisualScene>()
            .add_systems(
                Update,
                (
                    sync_scene,
                    apply_palette,
                    spawn_geometry,
                    spawn_bass_rings,
                    animate_geometry,
                    animate_bass,
                    update_note_outlines,
                    sync_meshes,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}

#[cfg(test)]
const BASS_EXPANSION_BEATS: f64 = 6.3;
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum BassShape {
    #[default]
    Circle,
    Polygon(u8),
    Heart,
}

impl BassShape {
    fn for_note(note: &MidiNoteEvent) -> Self {
        if note.channel != DRUM_CHANNEL {
            return Self::Circle;
        }
        match note.key {
            35 => Self::Polygon(3),
            38 => Self::Polygon(4),
            42 => Self::Polygon(5),
            46 => Self::Polygon(6),
            47 => Self::Polygon(7),
            49 => Self::Polygon(8),
            51 => Self::Polygon(9),
            _ => Self::Heart,
        }
    }

    pub(crate) fn is_curved(self) -> bool {
        matches!(self, Self::Circle | Self::Heart)
    }

    /// Closed outlines share a unit outer radius so expansion and fading use
    /// the same scale for every shape, including the curved heart.
    pub(crate) fn vertices(self, resolution: usize) -> Vec<Vec2> {
        use std::f32::consts::{FRAC_PI_2, TAU};

        let regular = |sides| {
            (0..sides)
                .map(|index| Vec2::from_angle(FRAC_PI_2 + TAU * index as f32 / sides as f32))
                .collect::<Vec<_>>()
        };
        let mut vertices = match self {
            Self::Circle => regular(resolution.max(3)),
            Self::Polygon(sides) => regular(usize::from(sides.clamp(3, 9))),
            Self::Heart => {
                let segments = resolution.max(32);
                let mut points: Vec<_> = (0..segments)
                    .map(|index| {
                        let t = TAU * index as f32 / segments as f32;
                        Vec2::new(
                            16.0 * t.sin().powi(3),
                            13.0 * t.cos()
                                - 5.0 * (2.0 * t).cos()
                                - 2.0 * (3.0 * t).cos()
                                - (4.0 * t).cos(),
                        )
                    })
                    .collect();
                let minimum = points
                    .iter()
                    .copied()
                    .fold(Vec2::splat(f32::INFINITY), Vec2::min);
                let maximum = points
                    .iter()
                    .copied()
                    .fold(Vec2::splat(f32::NEG_INFINITY), Vec2::max);
                let center = (minimum + maximum) * 0.5;
                for point in &mut points {
                    *point -= center;
                }
                points
            }
        };
        let radius = vertices
            .iter()
            .map(|point| point.length())
            .fold(0.0, f32::max);
        for point in &mut vertices {
            *point /= radius;
        }
        vertices.push(vertices[0]);
        vertices
    }
}

#[derive(Component)]
struct BassGeometry {
    shape: BassShape,
    resolution: usize,
}
impl Default for BassGeometry {
    fn default() -> Self {
        Self {
            shape: BassShape::Circle,
            resolution: 256,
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
#[require(
    Transform,
    TransientGeometry,
    PitchBlend,
    DiamondTiming,
    NoteOutline,
    VisualBeatClock
)]
struct NoteGeometry {
    note: MidiNoteEvent,
    edge_fraction: f32,
    color: Color,
    phase: GeometryPhase,
    clock: f64,
}

#[derive(Component)]
#[require(
    Transform,
    TransientGeometry,
    PitchBlend,
    NoteOutline,
    BassTiming,
    BassGeometry,
    VisualBeatClock
)]
struct BassPulse {
    note: MidiNoteEvent,
    clock: f64,
}

type BassAnimation = (
    Entity,
    &'static mut BassPulse,
    &'static mut NoteOutline,
    &'static mut Transform,
    &'static BassTiming,
    &'static mut BassGeometry,
    &'static VisualBeatClock,
);

fn apply_palette(
    palette: Res<ScenePalette>,
    settings: Option<Res<VisualSettings>>,
    mut shapes: Query<(&mut NoteGeometry, &PitchBlend)>,
    mut rings: Query<(&BassPulse, &mut NoteOutline, &PitchBlend)>,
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
    for (pulse, mut outline, blend) in &mut rings {
        let rgb = palette
            .note_color_with(
                blend.value(&settings),
                pulse.note.velocity,
                &settings.palettes,
            )
            .to_linear();
        let next = rgb.with_alpha(outline.color.alpha);
        if outline.color != next {
            outline.color = next;
        }
    }
}

fn sync_scene(
    player: Res<MusicPlayer>,
    mut scene: ResMut<VisualScene>,
    shapes: Query<Entity, With<TransientGeometry>>,
    mut commands: Commands,
    mut seeks: MessageReader<MidiSeekEvent>,
) {
    let mut sought = false;
    for seek in seeks.read() {
        sought |= Some(seek.song) == player.song_entity();
    }
    if let Some(song) = player.song_entity()
        && (scene.song != Some(song) || sought)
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
            player.visual_beat_clock(),
        ));
    }
}

fn spawn_bass_rings(
    mut commands: Commands,
    mut hits: MessageReader<MidiNoteEvent>,
    players: Query<&MidiPlayback>,
    palette: Res<ScenePalette>,
    settings: Res<VisualSettings>,
) {
    for note in hits.read() {
        if note.kind != NoteKind::On || !is_bass_with(note, settings.shapes.bass_cutoff) {
            continue;
        }
        let Ok(player) = players.get(note.song) else {
            continue;
        };
        let ring = BassPulse {
            note: *note,
            clock: player.position_seconds().unwrap_or(note.seconds),
        };
        let blend = PitchBlend(
            player
                .pitch_blend_option_at(note.seconds, note.key)
                .unwrap_or(f32::NAN),
        );
        let color =
            palette.note_color_with(blend.value(&settings), note.velocity, &settings.palettes);
        let color = color.with_alpha(if settings.shapes.bass_rings_enabled {
            1.0
        } else {
            0.0
        });
        let shape = BassShape::for_note(note);
        let (kind, rotation) = if note.channel == DRUM_CHANNEL {
            (
                "drum",
                Quat::from_rotation_z(rand::random::<f32>() * std::f32::consts::TAU),
            )
        } else {
            ("bass", Quat::IDENTITY)
        };
        commands.spawn((
            Name::new(format!("Expanding {kind} {shape:?}: MIDI {}", note.key)),
            NoteOutline {
                shape: OutlineShape::Bass(shape),
                resolution: settings.shapes.circle_resolution,
                width: settings
                    .circle_max_stroke_width
                    .max(settings.circle_stroke_width),
                tessellation_width: Some(
                    settings
                        .circle_max_stroke_width
                        .max(settings.circle_stroke_width),
                ),
                color: color.to_linear(),
            },
            Transform::from_rotation(rotation),
            BassTiming(settings.shapes.bass_expansion_beats),
            BassGeometry {
                shape,
                resolution: settings.shapes.circle_resolution,
            },
            ring,
            blend,
            player.visual_beat_clock(),
        ));
    }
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
    time: PlaybackTime,
    settings: Option<Res<VisualSettings>>,
    mut shapes: Query<(
        Entity,
        &mut NoteGeometry,
        &mut Transform,
        &mut DiamondTiming,
        &VisualBeatClock,
    )>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let Ok(window) = windows.single() else {
        return;
    };
    let size = Vec2::new(window.width(), window.height());
    for (entity, mut shape, mut transform, mut timing, beat_clock) in &mut shapes {
        let song = shape.note.song;
        let alive = advance_clock(&mut shape.clock, song, &players, time.delta_seconds());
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
            let age = beat_clock.elapsed_beats(shape.note.seconds, shape.clock);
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
    time: PlaybackTime,
    mut pulses: Query<BassAnimation>,
    settings: Res<VisualSettings>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let size = Vec2::new(window.width(), window.height());
    for (entity, mut pulse, mut outline, mut transform, timing, mut geometry, beat_clock) in
        &mut pulses
    {
        let song = pulse.note.song;
        advance_clock(&mut pulse.clock, song, &players, time.delta_seconds());
        let age = beat_clock.elapsed_beats(pulse.note.seconds, pulse.clock);
        let radius = bass_radius_with(age, size, timing.0, &settings.shapes);
        let opacity = bass_opacity(radius, size, &settings);
        if opacity <= 0.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        // Visibility must not affect the lifetime: hidden rings still expand and expire.
        let opacity = if settings.shapes.bass_rings_enabled {
            opacity
        } else {
            0.0
        };
        transform.scale = Vec3::new(radius, radius, 1.0);
        geometry.resolution = settings.shapes.circle_resolution;
        let next = NoteOutline {
            shape: OutlineShape::Bass(geometry.shape),
            resolution: geometry.resolution,
            width: bass_stroke_width(radius, size, &settings),
            tessellation_width: Some(
                settings
                    .circle_max_stroke_width
                    .max(settings.circle_stroke_width),
            ),
            color: outline.color.with_alpha(opacity),
        };
        if *outline != next {
            *outline = next;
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

fn bass_stroke_width(radius: f32, size: Vec2, settings: &VisualSettings) -> f32 {
    let minimum = settings.circle_stroke_width;
    let maximum = settings.circle_max_stroke_width.max(minimum);
    let start = size.min_element() * settings.shapes.bass_start_fraction;
    let edge = size.min_element() * 0.5;
    let fraction = settings.circle_stroke_min_edge_fraction.clamp(0.01, 1.0);
    let travel = ((edge - start).max(0.0) * fraction).max(f32::EPSILON);
    let progress = ((radius - start) / travel).clamp(0.0, 1.0);
    maximum.lerp(minimum, progress)
}

fn bass_opacity(radius: f32, size: Vec2, settings: &VisualSettings) -> f32 {
    let edge = (size.min_element() * 0.5).max(1.0);
    let stroke_margin =
        bass_stroke_width(radius, size, settings) * 0.5 + settings.shapes.fade_margin;
    let fade_start = edge * settings.circle_fade_start - stroke_margin;
    let fade_end = (edge * settings.circle_fade_end - stroke_margin)
        .max(settings.shapes.min_despawn_radius)
        .max(edge);
    let span = (fade_end - fade_start).max(f32::EPSILON);
    let t = ((radius - fade_start) / span).clamp(0.0, 1.0);
    // Evaluate the remaining smoothstep directly to avoid rounding alpha to
    // zero just before the spatial fade end.
    let remaining = 1.0 - t;
    remaining * remaining * (1.0 + 2.0 * t)
}

fn update_note_outlines(
    mut shapes: Query<(&NoteGeometry, &mut NoteOutline)>,
    settings: Res<VisualSettings>,
) {
    for (shape, mut outline) in &mut shapes {
        let (geometry, visible) = match shape.phase {
            GeometryPhase::Triangle => (
                OutlineShape::ApproachTriangle,
                settings.shapes.triangles_enabled,
            ),
            GeometryPhase::Diamond => (OutlineShape::NoteDiamond, settings.shapes.diamonds_enabled),
        };
        let next = NoteOutline {
            shape: geometry,
            resolution: 0,
            width: settings.triangle_stroke_width,
            tessellation_width: None,
            color: shape
                .color
                .to_linear()
                .with_alpha(if visible { 1.0 } else { 0.0 }),
        };
        if *outline != next {
            *outline = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use std::time::Duration;

    #[test]
    fn diamonds_bass_and_drums_follow_beats_through_changes_pause_and_completion() {
        use crate::midi::MidiSequence;
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiNoteEvent>()
            .add_systems(
                Update,
                (
                    spawn_geometry,
                    spawn_bass_rings,
                    animate_geometry,
                    animate_bass,
                )
                    .chain(),
            );
        app.world_mut().spawn((
            Window {
                resolution: (1000, 800).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.bass_expansion_beats = 3.4;
            settings.shapes.diamond_expansion_curve = MotionCurve::Linear;
            settings.shapes.bass_expansion_curve = MotionCurve::Linear;
            settings.shapes.min_despawn_radius = 0.0;
            settings.shapes.bass_end_factor = 0.001;
        }
        let mut playback = MidiPlayback::new(MidiSequence::with_test_tempos(&[
            (0.0, 120.0),
            (0.5, 240.0),
            (1.0, 90.0),
        ]));
        playback.set_test_position(0.0);
        let song = app.world_mut().spawn(playback).id();
        let hit = |key, channel| MidiNoteEvent {
            song,
            seconds: 0.25,
            approach_seconds: -0.25,
            velocity: 127,
            ..note(key, channel)
        };
        app.world_mut()
            .write_message(MidiNoteApproachEvent(hit(60, 0)));
        app.update();
        let diamond = app
            .world_mut()
            .query_filtered::<Entity, With<NoteGeometry>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            app.world().get::<NoteGeometry>(diamond).unwrap().phase,
            GeometryPhase::Triangle
        );
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        for (key, channel) in [(36, 0), (38, DRUM_CHANNEL)] {
            app.world_mut().write_message(hit(key, channel));
        }
        app.update();
        let rings: Vec<_> = app
            .world_mut()
            .query_filtered::<Entity, With<BassPulse>>()
            .iter(app.world())
            .collect();
        assert_eq!(rings.len(), 2);
        assert_eq!(
            app.world().get::<NoteGeometry>(diamond).unwrap().phase,
            GeometryPhase::Diamond
        );
        assert_eq!(
            app.world().get::<Transform>(diamond).unwrap().translation,
            Vec3::ZERO
        );
        // A hitch crosses a tempo change: half a beat at 120, then one at 240.
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.75);
        app.update();
        let progress = 1.5 / 3.4;
        let expected_diamond =
            16.0 + (diamond_limit(Vec2::new(1000.0, 800.0)) - 16.0) * progress as f32;
        assert!(
            (app.world().get::<Transform>(diamond).unwrap().scale.x - expected_diamond).abs()
                < 0.001
        );
        for &ring in &rings {
            assert!(
                (app.world().get::<Transform>(ring).unwrap().scale.x
                    - (76.0 + 324.0 * progress as f32))
                    .abs()
                    < 0.001
            );
        }
        // Holding the sampler position freezes progress even when real time advances.
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(true, None);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.2);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.4));
        app.update();
        assert!(
            (app.world().get::<Transform>(diamond).unwrap().scale.x - expected_diamond).abs()
                < 0.001
        );
        // Duration edits affect new phases, while existing effects retain 3.4 beats.
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.diamond_expansion_beats = 30.0;
            settings.shapes.bass_expansion_beats = 30.0;
        }
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(false, None);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.2);
        app.update();
        let progress = 2.8 / 3.4;
        for &ring in &rings {
            assert!(
                (app.world().get::<Transform>(ring).unwrap().scale.x
                    - (76.0 + 324.0 * progress as f32))
                    .abs()
                    < 0.001
            );
        }
        // The final tempo is 90 BPM. Retained maps finish effects at 1.6 seconds
        // after the sampler/song entity disappears, without changing their phase.
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.1));
        app.update();
        assert!(app.world().get_entity(diamond).is_ok());
        assert!(
            rings
                .iter()
                .all(|&ring| app.world().get_entity(ring).is_ok())
        );
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.301));
        app.update();
        assert!(app.world().get_entity(diamond).is_err());
        assert!(
            rings
                .iter()
                .all(|&ring| app.world().get_entity(ring).is_err())
        );
    }

    #[test]
    fn triangle_and_diamond_visibility_are_independent_and_preserve_note_lifetimes() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiNoteEvent>()
            .add_systems(
                Update,
                (
                    spawn_geometry,
                    spawn_bass_rings,
                    animate_geometry,
                    update_note_outlines,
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
        let drawn_vertices = |app: &mut App| {
            let world = app.world_mut();
            let mut query = world.query_filtered::<&NoteOutline, With<NoteGeometry>>();
            query
                .iter(world)
                .filter(|outline| outline.color.alpha > 0.0)
                .map(|outline| match outline.shape {
                    OutlineShape::ApproachTriangle => 4,
                    OutlineShape::NoteDiamond => 5,
                    _ => panic!("unexpected melodic shape"),
                })
                .sum::<usize>()
        };

        for note in [triangle, diamond] {
            app.world_mut().write_message(MidiNoteApproachEvent(note));
        }
        app.update();
        assert_eq!(counts(&mut app), (2, 0));
        assert_eq!(drawn_vertices(&mut app), 9); // Four triangle and five diamond vertices.

        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .triangles_enabled = false;
        app.update();
        assert_eq!(counts(&mut app), (2, 0));
        assert_eq!(drawn_vertices(&mut app), 5);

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
        assert_eq!(drawn_vertices(&mut app), 10);

        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = true;
            settings.shapes.diamonds_enabled = false;
        }
        app.update();
        assert_eq!(drawn_vertices(&mut app), 8);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .triangles_enabled = false;
        app.update();
        assert_eq!(drawn_vertices(&mut app), 0);
        assert_eq!(counts(&mut app), (4, 2));
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = true;
            settings.shapes.diamonds_enabled = true;
        }
        app.update();
        assert_eq!(drawn_vertices(&mut app), 18);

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
        assert_eq!(drawn_vertices(&mut app), 0);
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

    #[test]
    fn visual_tempos_scale_diamond_durations_in_beats() {
        for bpm in [60.0, 120.0, 240.0] {
            let beat = 60.0 / bpm;
            let onset = 10.0;
            let onset_note = MidiNoteEvent {
                seconds: onset,
                approach_seconds: onset - beat,
                velocity: 127,
                ..note(60, 0)
            };

            let mut app = App::new();
            app.init_resource::<Time<Real>>();
            app.world_mut().spawn((Window::default(), PrimaryWindow));
            let diamond = app
                .world_mut()
                .spawn((
                    NoteGeometry {
                        note: onset_note,
                        clock: onset,
                        edge_fraction: 0.3,
                        color: Color::WHITE,
                        phase: GeometryPhase::Diamond,
                    },
                    MidiPlayback::new(crate::midi::MidiSequence::with_test_tempos(&[(0.0, bpm)]))
                        .visual_beat_clock(),
                ))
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
        for (seconds, keys) in [(0.0, [24, 71, 72]), (5.0, [60, 61, 84])] {
            for key in keys {
                let blend = f32::from(key - keys[0]) / f32::from(keys[2] - keys[0]);
                for velocity in [1, 64, 127] {
                    for channel in [0, DRUM_CHANNEL] {
                        inputs.push((seconds, key, velocity, channel, blend));
                    }
                }
            }
        }
        for palette in ScenePalette::ALL {
            let mut app = App::new();
            app.add_plugins(MinimalPlugins)
                .insert_resource(palette)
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
            let mut rings = world.query::<(&BassPulse, &NoteOutline, &PitchBlend)>();
            assert_eq!(rings.iter(world).count(), 21);
            for (pulse, outline, blend) in rings.iter(world) {
                assert_eq!(blend.0, expected_blend(pulse.note));
                assert_eq!(
                    outline.color,
                    palette
                        .note_color(expected_blend(pulse.note), pulse.note.velocity)
                        .to_linear()
                );
            }
        }
    }

    #[test]
    fn palette_switch_recolors_active_notes_without_resetting_ring_alpha_or_expansion() {
        let mut app = App::new();
        app.init_resource::<ScenePalette>();
        let ring = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: MidiNoteEvent {
                        velocity: 40,
                        ..note(36, 0)
                    },
                    clock: 0.27,
                },
                NoteOutline {
                    color: ScenePalette::Neon
                        .note_color(0.25, 40)
                        .to_linear()
                        .with_alpha(0.35),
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
        let shape = app.world().get::<NoteGeometry>(shape).unwrap();
        assert_eq!(shape.color, ScenePalette::Aurora.note_color(0.75, 110));
        assert_eq!(shape.clock, 0.2);
        assert_eq!(shape.phase, GeometryPhase::Diamond);
        assert_eq!(app.world().get::<BassPulse>(ring).unwrap().clock, 0.27);
        assert_eq!(
            app.world().get::<Transform>(ring).unwrap().rotation,
            Quat::from_rotation_z(0.7)
        );
        assert_eq!(
            app.world().get::<NoteOutline>(ring).unwrap().color,
            ScenePalette::Aurora
                .note_color(0.25, 40)
                .to_linear()
                .with_alpha(0.35)
        );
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
            let bass_end = (size.length() * 0.5).max(300.0);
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
    fn bass_targets_cover_the_nearest_edge_and_respect_minimum_radius_and_start() {
        for (size, minimum, factor, start_fraction, expected) in [
            (Vec2::new(800.0, 600.0), 300.0, 0.5, 0.095, 500.0),
            (Vec2::splat(200.0), 300.0, 0.5, 0.095, 300.0),
            (Vec2::new(800.0, 600.0), 0.0, 0.001, 0.095, 300.0),
            (Vec2::new(800.0, 600.0), 600.0, 0.5, 0.095, 600.0),
            (Vec2::new(800.0, 600.0), 0.0, 0.001, 0.9, 540.0),
        ] {
            let settings = ShapeSettings {
                min_despawn_radius: minimum,
                bass_end_factor: factor,
                bass_start_fraction: start_fraction,
                ..default()
            };
            let start = size.min_element() * start_fraction;
            assert_eq!(
                bass_radius_with(-1.0, size, BASS_EXPANSION_BEATS, &settings),
                start
            );
            assert_eq!(
                bass_radius_with(BASS_EXPANSION_BEATS, size, BASS_EXPANSION_BEATS, &settings),
                expected
            );
            assert_eq!(
                bass_radius_with(20.0, size, BASS_EXPANSION_BEATS, &settings),
                expected
            );
        }
    }

    #[test]
    fn all_velocities_share_expansion_and_live_sizing_and_resizing_preserve_notes() {
        use crate::midi::{MidiSequence, TimedNote};
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<ScenePalette>()
            .insert_resource(VisualSettings {
                shapes: ShapeSettings {
                    bass_expansion_beats: BASS_EXPANSION_BEATS,
                    bass_expansion_curve: MotionCurve::Linear,
                    ..default()
                },
                ..default()
            })
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, spawn_bass_rings);
        let window = app
            .world_mut()
            .spawn((
                Window {
                    resolution: (1000, 800).into(),
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        let inputs = [(36, 0, [1, 64, 127]), (49, DRUM_CHANNEL, [110, 111, 127])];
        let notes = inputs
            .iter()
            .flat_map(|&(key, channel, velocities)| {
                velocities.into_iter().map(move |velocity| TimedNote {
                    seconds: 0.0,
                    approach_seconds: -0.5,
                    track: 0,
                    channel,
                    key,
                    velocity,
                    kind: NoteKind::On,
                })
            })
            .collect();
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(MidiSequence { notes, ..default() }))
            .id();
        for (key, channel, velocities) in inputs {
            for velocity in velocities {
                app.world_mut().write_message(MidiNoteEvent {
                    song,
                    velocity,
                    ..note(key, channel)
                });
            }
        }
        app.update();
        let clock = BASS_EXPANSION_BEATS * 0.5 * 0.25;
        {
            let world = app.world_mut();
            let mut query = world.query::<&mut BassPulse>();
            for mut pulse in query.iter_mut(world) {
                pulse.clock = clock;
            }
        }
        app.world_mut().run_system_once(animate_bass).unwrap();
        let before: Vec<_> = {
            let world = app.world_mut();
            let mut query = world.query::<(Entity, &BassPulse, &NoteOutline, &Transform)>();
            query
                .iter(world)
                .map(|(entity, pulse, outline, transform)| {
                    let target = Vec2::new(1000.0, 800.0).length() * 0.5;
                    let expected_radius = 76.0 + (target - 76.0) * 0.25;
                    assert!((transform.scale.x - expected_radius).abs() < 0.001);
                    let color = outline.color;
                    assert_eq!(color.alpha, 1.0);
                    (entity, pulse.note.velocity, transform.rotation, color)
                })
                .collect()
        };
        assert_eq!(before.len(), 6);
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.min_despawn_radius = 600.0;
            settings.shapes.bass_end_factor = 0.4;
        }
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(800.0, 400.0);
        app.world_mut().run_system_once(animate_bass).unwrap();
        for &(entity, velocity, rotation, color) in &before {
            let world = app.world();
            let pulse = world.get::<BassPulse>(entity).unwrap();
            assert_eq!(pulse.clock, clock);
            assert_eq!(pulse.note.velocity, velocity);
            let transform = world.get::<Transform>(entity).unwrap();
            assert_eq!(transform.rotation, rotation);
            let expected_radius = 38.0 + (600.0 - 38.0) * 0.25;
            assert!((transform.scale.x - expected_radius).abs() < 0.001);
            let outline = world.get::<NoteOutline>(entity).unwrap();
            assert_eq!(
                outline.width,
                bass_stroke_width(
                    expected_radius,
                    Vec2::new(800.0, 400.0),
                    world.resource::<VisualSettings>()
                )
            );
            assert_eq!(
                [outline.color.red, outline.color.green, outline.color.blue],
                [color.red, color.green, color.blue]
            );
            assert!(outline.color.alpha > 0.0 && outline.color.alpha < 1.0);
        }
        // Finishing audio preserves each ring's phase, pitch color and velocity brightness.
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_millis(50));
        app.world_mut().run_system_once(animate_bass).unwrap();
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        app.world_mut().run_system_once(apply_palette).unwrap();
        for (entity, velocity, rotation, _) in before {
            let world = app.world();
            let pulse = world.get::<BassPulse>(entity).unwrap();
            assert!((pulse.clock - clock - 0.05).abs() < 0.00001);
            assert_eq!(pulse.note.velocity, velocity);
            let progress = ((clock + 0.05) / (BASS_EXPANSION_BEATS * 0.5)) as f32;
            let transform = world.get::<Transform>(entity).unwrap();
            assert_eq!(transform.rotation, rotation);
            assert!((transform.scale.x - (38.0 + (600.0 - 38.0) * progress)).abs() < 0.001);
            let pitch_blend = if pulse.note.channel == DRUM_CHANNEL {
                1.0
            } else {
                0.0
            };
            let expected = ScenePalette::Aurora
                .note_color(pitch_blend, velocity)
                .to_linear();
            let outline = world.get::<NoteOutline>(entity).unwrap();
            let color = outline.color;
            assert_eq!(
                [color.red, color.green, color.blue],
                [expected.red, expected.green, expected.blue]
            );
        }
    }

    #[test]
    fn stroke_tapers_from_the_starting_radius_to_the_configured_edge_percentage() {
        let mut settings = VisualSettings {
            circle_stroke_width: 2.0,
            circle_max_stroke_width: 14.0,
            shapes: ShapeSettings {
                bass_start_fraction: 0.095,
                ..default()
            },
            ..default()
        };
        // All these viewports have a 57px starting radius and a 300px nearest edge.
        for size in [
            Vec2::new(800.0, 600.0),
            Vec2::new(600.0, 800.0),
            Vec2::splat(600.0),
        ] {
            for (fraction, halfway, endpoint) in [
                (0.25, 87.375, 117.75),
                (0.5, 117.75, 178.5),
                (1.0, 178.5, 300.0),
            ] {
                settings.circle_stroke_min_edge_fraction = fraction;
                assert_eq!(bass_stroke_width(0.0, size, &settings), 14.0);
                assert_eq!(bass_stroke_width(57.0, size, &settings), 14.0);
                assert_eq!(bass_stroke_width(halfway, size, &settings), 8.0);
                assert_eq!(bass_stroke_width(endpoint, size, &settings), 2.0);
                assert_eq!(bass_stroke_width(1000.0, size, &settings), 2.0);
                let mut previous = 14.0;
                for step in 0..=100 {
                    let width = bass_stroke_width(step as f32 * 5.0, size, &settings);
                    assert!((2.0..=14.0).contains(&width));
                    assert!(width <= previous);
                    previous = width;
                }
            }
        }
        settings.circle_stroke_width = 8.0;
        settings.circle_max_stroke_width = 8.0;
        for radius in [0.0, 57.0, 178.5, 300.0, 1000.0] {
            assert_eq!(
                bass_stroke_width(radius, Vec2::splat(600.0), &settings),
                8.0
            );
        }
    }

    #[test]
    fn bass_fade_uses_the_nearest_window_edge_stroke_margin_and_retirement_floor() {
        let settings = VisualSettings {
            circle_fade_start: 0.75,
            circle_fade_end: 0.95,
            circle_stroke_width: 10.0,
            circle_max_stroke_width: 10.0,
            shapes: ShapeSettings {
                fade_margin: 3.0,
                ..default()
            },
            ..default()
        };
        for (size, start, end) in [
            (Vec2::splat(200.0), 67.0, 300.0),
            (Vec2::new(500.0, 900.0), 179.5, 300.0),
            (Vec2::new(900.0, 500.0), 179.5, 300.0),
            (Vec2::splat(1000.0), 367.0, 500.0),
        ] {
            assert_eq!(bass_opacity(start - 1.0, size, &settings), 1.0);
            assert_eq!(bass_opacity(start, size, &settings), 1.0);
            assert!((bass_opacity((start + end) * 0.5, size, &settings) - 0.5).abs() < 1e-6);
            assert!(bass_opacity(end - 0.001, size, &settings) > 0.0);
            assert_eq!(bass_opacity(end, size, &settings), 0.0);
            let mut previous_opacity = 1.0;
            for step in 0..=100 {
                let radius = end * step as f32 / 100.0;
                let opacity = bass_opacity(radius, size, &settings);
                assert!((0.0..=1.0).contains(&opacity));
                assert!(opacity <= previous_opacity);
                previous_opacity = opacity;
            }
            assert_eq!(previous_opacity, 0.0);
        }
        let size = Vec2::splat(1000.0);
        let mut shifted = settings.clone();
        shifted.shapes.fade_margin = 5.0;
        assert!(bass_opacity(400.0, size, &shifted) < bass_opacity(400.0, size, &settings));
        shifted.shapes.fade_margin = 3.0;
        shifted.circle_stroke_width = 14.0;
        assert!(bass_opacity(400.0, size, &shifted) < bass_opacity(400.0, size, &settings));
    }

    #[test]
    fn all_velocities_fade_after_edge_contact_and_minimum_radius_then_finish_after_audio() {
        for size in [
            Vec2::new(3200.0, 240.0),
            Vec2::new(240.0, 3200.0),
            Vec2::splat(200.0),
            Vec2::new(1600.0, 1200.0),
        ] {
            for velocity in [1, 64, 127] {
                let mut app = App::new();
                app.init_resource::<Time<Real>>()
                    .init_resource::<VisualSettings>();
                app.world_mut().spawn((
                    Window {
                        resolution: (size.x as u32, size.y as u32).into(),
                        ..default()
                    },
                    PrimaryWindow,
                ));
                let ring = app
                    .world_mut()
                    .spawn((BassPulse {
                        note: MidiNoteEvent {
                            velocity,
                            ..note(36, 0)
                        },
                        clock: 0.0,
                    },))
                    .id();
                let settings = app.world().resource::<VisualSettings>();
                let target = (size.length() * 0.5).max(300.0);
                let fade_end = (size.min_element() * 0.5).max(300.0);
                assert_eq!(settings.shapes.min_despawn_radius, 300.0);
                // Follow actual entities and material alpha through the entire lifetime.
                let mut last_radius = 0.0;
                let mut previous_width = settings.circle_max_stroke_width;
                for _ in 0..=1000 {
                    app.world_mut().run_system_once(animate_bass).unwrap();
                    if app.world().get_entity(ring).is_err() {
                        assert!(
                            last_radius >= fade_end * 0.98,
                            "ring retired early at {size:?}"
                        );
                        break;
                    }
                    let radius = app.world().get::<Transform>(ring).unwrap().scale.x;
                    assert!(radius <= target);
                    assert!(radius < fade_end);
                    last_radius = radius;
                    let outline = app.world().get::<NoteOutline>(ring).unwrap();
                    assert!(outline.color.alpha > 0.0);
                    assert!(outline.width <= previous_width);
                    assert!(outline.width >= VisualSettings::default().circle_stroke_width);
                    previous_width = outline.width;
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
    }

    #[test]
    fn drum_pitches_pick_three_to_nine_sided_polygons_with_heart_fallback() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<ScenePalette>()
            .init_resource::<VisualSettings>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, spawn_bass_rings);
        let song = app.world_mut().spawn(MidiPlayback::new(default())).id();
        let mappings = [
            (35, BassShape::Polygon(3)),
            (38, BassShape::Polygon(4)),
            (42, BassShape::Polygon(5)),
            (46, BassShape::Polygon(6)),
            (47, BassShape::Polygon(7)),
            (49, BassShape::Polygon(8)),
            (51, BassShape::Polygon(9)),
            (0, BassShape::Heart),
            (36, BassShape::Heart),
            (127, BassShape::Heart),
        ];
        for (key, _) in mappings {
            for _ in 0..2 {
                app.world_mut().write_message(MidiNoteEvent {
                    song,
                    ..note(key, DRUM_CHANNEL)
                });
            }
        }
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(38, 0)
        });
        app.world_mut().write_message(MidiNoteEvent {
            song,
            kind: NoteKind::Off,
            ..note(35, DRUM_CHANNEL)
        });
        app.update();
        let world = app.world_mut();
        let mut query =
            world.query::<(Entity, &BassPulse, &BassGeometry, &NoteOutline, &Transform)>();
        let mut rotations = Vec::new();
        assert_eq!(query.iter(world).count(), mappings.len() * 2 + 1);
        for (entity, pulse, geometry, outline, transform) in query.iter(world) {
            let expected = if pulse.note.channel == DRUM_CHANNEL {
                mappings
                    .iter()
                    .find(|(key, _)| *key == pulse.note.key)
                    .unwrap()
                    .1
            } else {
                BassShape::Circle
            };
            assert_eq!(geometry.shape, expected);
            assert_eq!(outline.shape, OutlineShape::Bass(expected));
            assert_eq!(
                outline.width,
                VisualSettings::default().circle_max_stroke_width
            );
            assert_eq!(
                outline.color,
                ScenePalette::Neon
                    .note_color(0.5, pulse.note.velocity)
                    .to_linear()
            );
            let points = expected.vertices(256);
            if let BassShape::Polygon(sides) = expected {
                assert_eq!(points.len(), usize::from(sides) + 1);
                assert!(
                    points
                        .iter()
                        .all(|point| (point.length() - 1.0).abs() < 1e-6)
                );
                let edge_lengths: Vec<_> = points
                    .windows(2)
                    .map(|edge| edge[0].distance(edge[1]))
                    .collect();
                assert!(
                    edge_lengths
                        .iter()
                        .all(|length| (*length - edge_lengths[0]).abs() < 1e-6)
                );
            }
            assert_eq!(points[0], *points.last().unwrap());
            assert!(points.iter().all(|p| p.length() <= 1.0 + 1e-6));
            assert!(
                points
                    .windows(2)
                    .map(|p| p[0].perp_dot(p[1]))
                    .sum::<f32>()
                    .abs()
                    > 0.2
            );
            if pulse.note.channel == DRUM_CHANNEL {
                rotations.push((entity, transform.rotation));
            } else {
                assert_eq!(transform.rotation, Quat::IDENTITY);
            }
        }
        assert!(rotations.iter().any(|(_, q)| *q != rotations[0].1));
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        app.world_mut().run_system_once(animate_bass).unwrap();
        for (entity, rotation) in rotations {
            assert_eq!(
                app.world().get::<Transform>(entity).unwrap().rotation,
                rotation
            );
        }
    }

    #[test]
    fn curve_resolution_edits_preserve_shape_rotation_color_and_fade() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let color = LinearRgba::new(0.1, 0.5, 0.7, 0.8);
        let mut entities = Vec::new();
        for shape in [BassShape::Circle, BassShape::Heart, BassShape::Polygon(4)] {
            let entity = app
                .world_mut()
                .spawn((
                    BassPulse {
                        note: note(36, 0),
                        clock: 0.01,
                    },
                    BassGeometry {
                        shape,
                        resolution: 256,
                    },
                    NoteOutline {
                        color,
                        shape: OutlineShape::Bass(shape),
                        ..default()
                    },
                    Transform::from_rotation(Quat::from_rotation_z(0.7)),
                ))
                .id();
            entities.push((entity, shape));
        }
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .circle_resolution = 32;
        app.world_mut().run_system_once(animate_bass).unwrap();
        for (entity, shape) in entities {
            let outline = app.world().get::<NoteOutline>(entity).unwrap();
            assert_eq!(outline.shape, OutlineShape::Bass(shape));
            assert_eq!(outline.resolution, 32);
            assert_eq!(
                [outline.color.red, outline.color.green, outline.color.blue],
                [color.red, color.green, color.blue]
            );
            assert_eq!(
                app.world().get::<Transform>(entity).unwrap().rotation,
                Quat::from_rotation_z(0.7)
            );
            assert_eq!(app.world().get::<BassPulse>(entity).unwrap().clock, 0.01);
        }
    }

    #[test]
    fn bass_and_drum_strokes_taper_without_retriggering_from_later_hits() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, spawn_bass_rings);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_expansion_beats = BASS_EXPANSION_BEATS;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .circle_stroke_min_edge_fraction = 0.7;
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let song = app.world_mut().spawn(MidiPlayback::new(default())).id();
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(36, 0)
        });
        app.update();
        let first = app
            .world_mut()
            .query_filtered::<Entity, With<BassPulse>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<BassPulse>(first).unwrap().clock = 0.25;
        app.world_mut().run_system_once(animate_bass).unwrap();
        let radius = app.world().get::<Transform>(first).unwrap().scale.x;
        let original = app.world().get::<NoteOutline>(first).unwrap().clone();
        for (key, channel, velocity) in [(100, DRUM_CHANNEL, 127), (43, 0, 1)] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                seconds: 0.25,
                velocity,
                ..note(key, channel)
            });
        }
        app.update();
        assert_eq!(app.world().get::<Transform>(first).unwrap().scale.x, radius);
        assert_eq!(*app.world().get::<NoteOutline>(first).unwrap(), original);
        let mut previous_width = VisualSettings::default().circle_max_stroke_width;
        for elapsed in [0.0, 0.1, 0.25] {
            let world = app.world_mut();
            let mut query = world.query::<&mut BassPulse>();
            for mut pulse in query.iter_mut(world) {
                pulse.clock = pulse.note.seconds + elapsed;
            }
            app.world_mut().run_system_once(animate_bass).unwrap();
            let world = app.world_mut();
            let mut query = world.query::<(&NoteOutline, &BassPulse)>();
            assert_eq!(query.iter(world).count(), 3);
            for (outline, _) in query.iter(world) {
                assert!(outline.width <= previous_width);
                assert!(outline.width >= VisualSettings::default().circle_stroke_width);
            }
            let width = world.get::<NoteOutline>(first).unwrap().width;
            if elapsed == 0.0 {
                assert_eq!(width, VisualSettings::default().circle_max_stroke_width);
            } else {
                assert!(width < previous_width);
            }
            previous_width = width;
        }
        assert_eq!(
            previous_width,
            VisualSettings::default().circle_stroke_width
        );
        assert!((0.0..1.0).contains(&app.world().get::<NoteOutline>(first).unwrap().color.alpha));
    }

    #[test]
    fn fading_ring_finishes_after_audio() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let ring = app
            .world_mut()
            .spawn(BassPulse {
                note: note(36, 0),
                clock: 0.0,
            })
            .id();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_millis(20));
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert!(app.world().get_entity(ring).is_ok());
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(BASS_EXPANSION_BEATS * 0.5));
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert!(app.world().get_entity(ring).is_err());
    }

    #[test]
    fn rings_taper_during_opaque_expansion_and_hold_their_width_when_paused() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let song = app.world_mut().spawn(MidiPlayback::new(default())).id();
        let ring = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: MidiNoteEvent {
                        song,
                        ..note(36, 0)
                    },
                    clock: 0.0,
                },
                BassTiming(1.0),
            ))
            .id();
        app.world_mut().run_system_once(animate_bass).unwrap();
        let initial = app.world().get::<NoteOutline>(ring).unwrap().clone();
        app.world_mut().get_mut::<BassPulse>(ring).unwrap().clock = 0.01;
        app.world_mut().run_system_once(animate_bass).unwrap();
        let tapered = app.world().get::<NoteOutline>(ring).unwrap();
        assert_eq!(tapered.color, initial.color);
        assert!(tapered.width < initial.width);
        assert!(tapered.width > VisualSettings::default().circle_stroke_width);
        app.world_mut().get_mut::<BassPulse>(ring).unwrap().clock = 0.04;
        app.world_mut().run_system_once(animate_bass).unwrap();
        let faded = app.world().get::<NoteOutline>(ring).unwrap().clone();
        assert!((0.0..1.0).contains(&faded.color.alpha));
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert_eq!(*app.world().get::<NoteOutline>(ring).unwrap(), faded);
    }

    #[test]
    fn live_stroke_and_fade_settings_update_an_active_ring_and_preserve_its_pitch() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let song = app.world_mut().spawn(MidiPlayback::new(default())).id();
        let original = ScenePalette::Neon.note_color(0.5, 100).to_linear();
        let ring = app
            .world_mut()
            .spawn((
                BassPulse {
                    note: MidiNoteEvent {
                        song,
                        ..note(36, 0)
                    },
                    clock: 0.04,
                },
                NoteOutline {
                    color: original,
                    ..default()
                },
                BassTiming(1.0),
            ))
            .id();
        app.world_mut().run_system_once(animate_bass).unwrap();
        let faded = app.world().get::<NoteOutline>(ring).unwrap().color;
        assert!((0.0..1.0).contains(&faded.alpha));
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.circle_stroke_width = 4.0;
            settings.circle_max_stroke_width = 20.0;
            settings.circle_stroke_min_edge_fraction = 0.5;
            settings.circle_fade_start = 0.98;
            settings.circle_fade_end = 1.0;
        }
        app.world_mut().run_system_once(animate_bass).unwrap();
        let outline = app.world().get::<NoteOutline>(ring).unwrap();
        assert_eq!(outline.width, 4.0);
        assert_eq!(outline.color, original);
        assert_eq!(app.world().get::<BassPulse>(ring).unwrap().clock, 0.04);
        *app.world_mut().resource_mut::<VisualSettings>() = VisualSettings::default();
        app.world_mut().run_system_once(animate_bass).unwrap();
        assert_eq!(app.world().get::<NoteOutline>(ring).unwrap().color, faded);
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
