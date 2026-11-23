//! Geometric note visuals, animated against the same clock as audio playback.

use std::collections::VecDeque;

use bevy::{
    camera::visibility::RenderLayers, ecs::system::SystemParam, prelude::*, window::PrimaryWindow,
};

use crate::{
    dancer::{DancerBeatTarget, DancerPoseSystems, OutlineClip},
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
            .add_systems(Startup, spawn_bass_spawn_guide)
            .add_systems(
                Update,
                (
                    sync_scene,
                    apply_palette,
                    update_bass_spawn_guide,
                    spawn_geometry,
                    spawn_bass_rings,
                    spawn_diamonds,
                    animate_geometry,
                    animate_diamonds,
                    animate_bass,
                    update_note_outlines,
                    sync_meshes,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems)
                    .after(DancerPoseSystems),
            );
    }
}

#[cfg(test)]
const BASS_EXPANSION_BEATS: f64 = 6.3;
#[cfg(test)]
const OUTGOING_DURATION_BEATS: f64 = 3.4;

#[cfg(test)]
pub(crate) fn is_bass(note: &MidiNoteEvent) -> bool {
    is_bass_with(note, 48)
}

pub(crate) fn is_bass_with(note: &MidiNoteEvent, cutoff: u8) -> bool {
    note.key < cutoff || note.channel == DRUM_CHANNEL
}

#[derive(Component, Default)]
struct OutgoingTiming(Option<OutgoingFlight>);

struct OutgoingFlight {
    duration_beats: f64,
    heading: Vec2,
    start_length: f32,
    origin: Vec2,
}

#[derive(Component, Default)]
/// Retain the note-onset pose; project it with live settings until the hit.
struct TriangleTarget(Option<DancerBeatTarget>);

#[derive(SystemParam)]
struct NoteTargets<'w> {
    clip: Option<Res<'w, OutlineClip>>,
    displayed: Option<Res<'w, DancerBeatTarget>>,
}

impl NoteTargets<'_> {
    /// Predict from musical onset time, independently of playhead jitter or rate.
    fn at(&self, seconds: f64, clock: &VisualBeatClock) -> Option<DancerBeatTarget> {
        self.clip
            .as_ref()
            .map(|clip| clip.target_at_beats(clock.beats_at_seconds(seconds)))
            .or_else(|| self.displayed.as_deref().copied())
    }
}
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

#[derive(Component, PartialEq, Eq)]
#[require(Transform, Visibility)]
pub(crate) enum BassSpawnGuide {
    Point,
    Line,
    Circle,
}

fn bass_spawn_circle_radius(settings: &ShapeSettings) -> f32 {
    if settings.bass_spawn_circle_radius.is_finite() {
        settings.bass_spawn_circle_radius.clamp(0.0, 2048.0)
    } else {
        ShapeSettings::default().bass_spawn_circle_radius
    }
}

fn bass_spawn_target(
    target: Option<&DancerBeatTarget>,
    window: Option<&Window>,
    settings: &VisualSettings,
) -> Option<Vec2> {
    target.zip(window).map(|(target, window)| {
        target.position(Vec2::new(window.width(), window.height()), &settings.dancer)
    })
}

fn bass_spawn_origin(
    target: Option<&DancerBeatTarget>,
    window: Option<&Window>,
    settings: &VisualSettings,
) -> Vec2 {
    let Some(endpoint) = bass_spawn_target(target, window, settings) else {
        return Vec2::ZERO;
    };
    if settings.shapes.bass_spawn_circle_enabled {
        return endpoint.normalize_or(Vec2::X) * bass_spawn_circle_radius(&settings.shapes);
    }
    let fraction = settings.shapes.bass_spawn_fraction;
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        ShapeSettings::default().bass_spawn_fraction
    };
    Vec2::ZERO.lerp(endpoint, fraction)
}

fn spawn_bass_spawn_guide(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    let material = materials.add(Color::srgb(1.0, 0.0, 0.0));
    commands.spawn((
        Name::new("Bass/drum spawn point"),
        BassSpawnGuide::Point,
        Mesh2d(meshes.add(Circle::new(6.0))),
        MeshMaterial2d(material.clone()),
        Transform::from_xyz(0.0, 0.0, 10.0),
        Visibility::Hidden,
        RenderLayers::layer(0),
    ));
    commands.spawn((
        Name::new("Bass/drum spawn circle"),
        BassSpawnGuide::Circle,
        NoteOutline {
            shape: OutlineShape::SpawnCircle,
            resolution: 512,
            width: 2.0,
            tessellation_width: Some(2.0),
            color: Color::srgb(1.0, 0.0, 0.0).to_linear(),
        },
        Transform::from_xyz(0.0, 0.0, 8.0),
        Visibility::Hidden,
        RenderLayers::layer(0),
    ));
    commands.spawn((
        Name::new("Bass/drum interpolation line"),
        BassSpawnGuide::Line,
        Mesh2d(meshes.add(Rectangle::new(1.0, 1.0))),
        MeshMaterial2d(material),
        Visibility::Hidden,
        RenderLayers::layer(0),
    ));
}

fn update_bass_spawn_guide(
    target: Option<Res<DancerBeatTarget>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    settings: Res<VisualSettings>,
    mut guides: Query<(&BassSpawnGuide, &mut Transform, &mut Visibility)>,
) {
    let window = windows.single().ok();
    let origin = bass_spawn_origin(target.as_deref(), window, &settings);
    let endpoint =
        bass_spawn_target(target.as_deref(), window, &settings).map_or(Vec2::ZERO, |endpoint| {
            if settings.shapes.bass_spawn_circle_enabled {
                endpoint.normalize_or(Vec2::X)
                    * endpoint
                        .length()
                        .max(bass_spawn_circle_radius(&settings.shapes))
            } else {
                endpoint
            }
        });
    for (guide, mut transform, mut visibility) in &mut guides {
        let visible = settings.shapes.show_bass_spawn_point && window.is_some();
        let visible = match guide {
            BassSpawnGuide::Point => {
                transform.translation = origin.extend(10.0);
                visible
            }
            BassSpawnGuide::Line => {
                *transform = Transform {
                    translation: (endpoint * 0.5).extend(9.0),
                    rotation: Quat::from_rotation_z(endpoint.to_angle()),
                    scale: Vec3::new(endpoint.length().max(f32::EPSILON), 2.0, 1.0),
                };
                visible && endpoint.length_squared() > f32::EPSILON
            }
            BassSpawnGuide::Circle => {
                let radius = bass_spawn_circle_radius(&settings.shapes);
                transform.set_if_neq(
                    Transform::from_xyz(0.0, 0.0, 8.0).with_scale(Vec3::new(radius, radius, 1.0)),
                );
                visible && settings.shapes.bass_spawn_circle_enabled && radius > 0.0
            }
        };
        *visibility = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
}

/// Retain the source track's gradient position, including after the song ends.
#[derive(Component)]
struct TrackBlend(f32);

impl Default for TrackBlend {
    fn default() -> Self {
        Self(f32::NAN)
    }
}

impl TrackBlend {
    fn value(&self, settings: &VisualSettings) -> f32 {
        if self.0.is_finite() {
            self.0
        } else {
            settings.shapes.fallback_track_blend
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeometryPhase {
    Triangle,
    Outgoing,
}

#[derive(Component)]
#[require(
    Transform,
    TransientGeometry,
    TrackBlend,
    OutgoingTiming,
    TriangleTarget,
    NoteOutline,
    VisualBeatClock
)]
struct NoteGeometry {
    note: MidiNoteEvent,
    from_right: bool,
    edge_percentile: f32,
    color: Color,
    phase: GeometryPhase,
    clock: f64,
}

type TriangleAnimation = (
    Entity,
    &'static mut NoteGeometry,
    &'static mut Transform,
    &'static mut OutgoingTiming,
    &'static VisualBeatClock,
    &'static mut TriangleTarget,
);

#[derive(Component)]
#[require(Transform, TransientGeometry, TrackBlend, NoteOutline, VisualBeatClock)]
struct DiamondPulse {
    note: MidiNoteEvent,
    color: LinearRgba,
    clock: f64,
    duration_beats: f64,
}

type DiamondAnimation = (
    Entity,
    &'static mut DiamondPulse,
    &'static mut Transform,
    &'static mut NoteOutline,
    &'static VisualBeatClock,
    Ref<'static, TrackBlend>,
);

#[derive(Component)]
#[require(
    Transform,
    TransientGeometry,
    TrackBlend,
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
    mut shapes: Query<(&mut NoteGeometry, &TrackBlend)>,
    mut rings: Query<(&BassPulse, &mut NoteOutline, &TrackBlend)>,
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

#[derive(Default)]
struct TriangleLaunchSequence {
    song: Option<Entity>,
    from_right: bool,
    // Outgoing-only notes wait for their onset without creating render entities.
    pending: VecDeque<(MidiNoteEvent, bool)>,
}

fn spawn_geometry(
    mut commands: Commands,
    messages: (
        MessageReader<MidiNoteApproachEvent>,
        MessageReader<MidiSeekEvent>,
    ),
    players: Query<&MidiPlayback>,
    palette: Res<ScenePalette>,
    settings: Option<Res<VisualSettings>>,
    mut launches: Local<TriangleLaunchSequence>,
    targets: NoteTargets,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let (mut approaches, mut seeks) = messages;
    for seek in seeks.read() {
        if launches.song == Some(seek.song) {
            launches.pending.clear();
        }
    }
    let mut spawn = |note: MidiNoteEvent, from_right, phase, player: &MidiPlayback, clock| {
        let blend = TrackBlend(player.track_blend_option(note.track).unwrap_or(f32::NAN));
        let beat_clock = player.visual_beat_clock();
        let target = TriangleTarget(targets.at(note.seconds, &beat_clock));
        commands.spawn((
            Name::new(format!(
                "Incoming / outgoing triangle: MIDI {} at {:.3}s",
                note.key, note.seconds
            )),
            NoteGeometry {
                note,
                clock,
                from_right,
                edge_percentile: player.pitch_percentile_at(note.seconds, note.key),
                color: palette.note_color_with(
                    blend.value(&settings),
                    note.velocity,
                    &settings.palettes,
                ),
                phase,
            },
            blend,
            beat_clock,
            target,
        ));
    };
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
        if launches.song != Some(note.song) {
            launches.song = Some(note.song);
            launches.from_right = false;
            launches.pending.clear();
        }
        let from_right = launches.from_right;
        launches.from_right = !from_right;
        if clock >= note.seconds {
            if settings.shapes.outgoing_enabled {
                spawn(note, from_right, GeometryPhase::Outgoing, player, clock);
            }
        } else if settings.shapes.triangles_enabled {
            spawn(note, from_right, GeometryPhase::Triangle, player, clock);
        } else {
            launches.pending.push_back((note, from_right));
        }
    }
    for _ in 0..launches.pending.len() {
        let (note, from_right) = launches.pending.pop_front().unwrap();
        let Ok(player) = players.get(note.song) else {
            continue;
        };
        if let Some(clock) = player.position_seconds()
            && clock >= note.seconds
        {
            if settings.shapes.outgoing_enabled {
                spawn(note, from_right, GeometryPhase::Outgoing, player, clock);
            }
        } else {
            launches.pending.push_back((note, from_right));
        }
    }
}

fn spawn_bass_rings(
    mut commands: Commands,
    mut hits: MessageReader<MidiNoteEvent>,
    players: Query<&MidiPlayback>,
    palette: Res<ScenePalette>,
    settings: Res<VisualSettings>,
    targets: NoteTargets,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    if !settings.shapes.bass_rings_enabled {
        hits.clear();
        return;
    }
    for note in hits.read() {
        if note.kind != NoteKind::On || !is_bass_with(note, settings.shapes.bass_cutoff) {
            continue;
        }
        let Ok(player) = players.get(note.song) else {
            continue;
        };
        let beat_clock = player.visual_beat_clock();
        let target = targets.at(note.seconds, &beat_clock);
        let origin = bass_spawn_origin(target.as_ref(), windows.single().ok(), &settings);
        let ring = BassPulse {
            note: *note,
            clock: player.position_seconds().unwrap_or(note.seconds),
        };
        let blend = TrackBlend(player.track_blend_option(note.track).unwrap_or(f32::NAN));
        let color =
            palette.note_color_with(blend.value(&settings), note.velocity, &settings.palettes);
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
            Transform::from_translation(origin.extend(0.0)).with_rotation(rotation),
            BassTiming(settings.shapes.bass_expansion_beats),
            BassGeometry {
                shape,
                resolution: settings.shapes.circle_resolution,
            },
            ring,
            blend,
            beat_clock,
        ));
    }
}

fn spawn_diamonds(
    mut commands: Commands,
    mut hits: MessageReader<MidiNoteEvent>,
    players: Query<&MidiPlayback>,
    settings: Res<VisualSettings>,
    palette: Res<ScenePalette>,
) {
    if !settings.shapes.diamonds_enabled {
        hits.clear();
        return;
    }
    for note in hits.read() {
        if note.kind != NoteKind::On || is_bass_with(note, settings.shapes.bass_cutoff) {
            continue;
        }
        let Ok(player) = players.get(note.song) else {
            continue;
        };
        let blend = TrackBlend(player.track_blend_option(note.track).unwrap_or(f32::NAN));
        commands.spawn((
            Name::new(format!(
                "Expanding diamond: MIDI {} at {:.3}s",
                note.key, note.seconds
            )),
            DiamondPulse {
                note: *note,
                color: palette
                    .note_color_with(blend.value(&settings), note.velocity, &settings.palettes)
                    .to_linear(),
                clock: player.position_seconds().unwrap_or(note.seconds),
                duration_beats: settings.shapes.diamond_expansion_beats,
            },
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

fn triangle_origin(from_right: bool, edge_percentile: f32, size: Vec2) -> Vec2 {
    let half = size * 0.5;
    // Walk the selected half-perimeter from bottom center, around its two
    // corners, to top center. Pitch percentiles measure actual edge distance.
    let distance = edge_percentile.clamp(0.0, 1.0) * (size.x + size.y);
    let side = if from_right { 1.0 } else { -1.0 };
    if distance < half.x {
        Vec2::new(side * distance, -half.y)
    } else if distance < half.x + size.y {
        Vec2::new(side * half.x, -half.y + distance - half.x)
    } else {
        Vec2::new(side * (size.x + size.y - distance), half.y)
    }
}

fn flight_position(
    edge: Vec2,
    destination: Vec2,
    clock: f64,
    launch: f64,
    onset: f64,
    curve: MotionCurve,
) -> Vec2 {
    if clock <= launch {
        return edge;
    }
    if clock >= onset {
        return destination;
    }
    let progress = ((clock - launch) / (onset - launch)).clamp(0.0, 1.0) as f32;
    edge.lerp(destination, curve.sample(progress))
}

fn triangle_size(note: &MidiNoteEvent, settings: &ShapeSettings) -> f32 {
    settings.triangle_base_size + f32::from(note.velocity) / 127.0 * settings.triangle_velocity_size
}

fn outgoing_length_with(progress: f32, start: f32, size: Vec2, settings: &ShapeSettings) -> f32 {
    start.lerp(
        (size.length() * settings.outgoing_end_factor).max(start),
        settings.outgoing_growth_curve.sample(progress),
    )
}

pub(crate) fn outgoing_triangle_geometry(
    progress: f32,
    start_length: f32,
    size: Vec2,
    settings: &ShapeSettings,
) -> (Vec3, f32) {
    let growth = settings.outgoing_growth_curve.sample(progress);
    let radius = start_length / 3.0_f32.sqrt();
    let past_base = if settings.outgoing_nose_past_base {
        settings.outgoing_nose_depth
    } else {
        0.0
    };
    let axial = radius * (1.0 - growth * (1.0 + past_base));
    // Keep the stroke basis finite while the nose crosses the base plane.
    let minimum = radius.min(0.001);
    let axial = if axial.abs() < minimum {
        minimum.copysign(axial)
    } else {
        axial
    };
    let scale = Vec3::new(
        axial,
        outgoing_length_with(progress, start_length, size, settings) / 3.0_f32.sqrt(),
        1.0,
    );
    // Pin both base corners to their original axial plane as the nose retracts.
    (scale, (axial - radius) * 0.5)
}

fn outgoing_position_with(
    progress: f32,
    heading: Vec2,
    origin: Vec2,
    size: Vec2,
    start_length: f32,
    settings: &VisualSettings,
) -> Vec2 {
    let past_base = if settings.shapes.outgoing_nose_past_base {
        settings.shapes.outgoing_nose_depth
    } else {
        0.0
    };
    let trailing_depth = start_length / 3.0_f32.sqrt() * (0.5 + 1.5 * past_base);
    // Clear the retracted nose/base and the maximum four-half-width miter.
    let distance = ((size * 0.5).dot(heading.abs()) - origin.dot(heading)
        + trailing_depth
        + settings.shapes.outgoing_end_stroke_width * 2.0
        + settings.shapes.outgoing_edge_margin)
        .max(0.0);
    origin + heading * distance * settings.shapes.outgoing_movement_curve.sample(progress)
}

fn expansion_radius_with(age: f64, duration: f64, start: f32, end: f32, curve: MotionCurve) -> f32 {
    start.lerp(end, curve.sample((age / duration) as f32))
}

fn diamond_radius_with(age: f64, size: Vec2, duration: f64, settings: &ShapeSettings) -> f32 {
    let end = ((size.x + size.y) * settings.diamond_end_factor + settings.diamond_margin)
        .max(settings.diamond_start_radius);
    expansion_radius_with(
        age,
        duration,
        settings.diamond_start_radius,
        end,
        settings.diamond_expansion_curve,
    )
}

fn animate_diamonds(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    players: Query<&MidiPlayback>,
    time: PlaybackTime,
    settings: Res<VisualSettings>,
    palette: Res<ScenePalette>,
    mut diamonds: Query<DiamondAnimation>,
) {
    let size = windows
        .single()
        .ok()
        .map(|window| Vec2::new(window.width(), window.height()));
    for (entity, mut pulse, mut transform, mut outline, beat_clock, blend) in &mut diamonds {
        // Resource change ticks advance even without a primary window. Refresh
        // cached RGB before the drawing guard so those edits cannot be lost.
        if palette.is_changed() || settings.is_changed() || blend.is_changed() {
            pulse.color = palette
                .note_color_with(
                    blend.value(&settings),
                    pulse.note.velocity,
                    &settings.palettes,
                )
                .to_linear();
        }
        let Some(size) = size else {
            continue;
        };
        let song = pulse.note.song;
        advance_clock(&mut pulse.clock, song, &players, time.delta_seconds());
        let age = beat_clock.elapsed_beats(pulse.note.seconds, pulse.clock);
        if age >= pulse.duration_beats {
            commands.entity(entity).try_despawn();
            continue;
        }
        let radius = diamond_radius_with(age, size, pulse.duration_beats, &settings.shapes);
        transform.set_if_neq(Transform::from_scale(Vec3::splat(radius)));
        let next = NoteOutline {
            shape: OutlineShape::NoteDiamond,
            resolution: 0,
            width: settings.triangle_stroke_width,
            tessellation_width: None,
            color: pulse.color,
        };
        if *outline != next {
            *outline = next;
        }
    }
}

fn animate_geometry(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    players: Query<&MidiPlayback>,
    time: PlaybackTime,
    settings: Option<Res<VisualSettings>>,
    mut shapes: Query<TriangleAnimation>,
    targets: NoteTargets,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let Ok(window) = windows.single() else {
        return;
    };
    let size = Vec2::new(window.width(), window.height());
    for (entity, mut shape, mut transform, mut timing, beat_clock, mut target) in &mut shapes {
        let song = shape.note.song;
        let alive = advance_clock(&mut shape.clock, song, &players, time.delta_seconds());
        let age = shape.clock - shape.note.seconds;
        if target.0.is_none() {
            target.0 = targets.at(shape.note.seconds, beat_clock);
        }
        let destination = bass_spawn_origin(target.0.as_ref(), Some(window), &settings);
        if !alive && shape.phase == GeometryPhase::Triangle {
            commands.entity(entity).try_despawn();
            continue;
        }
        if age < 0.0 {
            let edge = triangle_origin(shape.from_right, shape.edge_percentile, size);
            transform.translation = flight_position(
                edge,
                destination,
                shape.clock,
                shape.note.approach_seconds,
                shape.note.seconds,
                settings.shapes.incoming_movement_curve,
            )
            .extend(0.0);
            transform.rotation = Quat::from_rotation_z((destination - edge).to_angle());
            transform.scale = Vec3::splat(triangle_size(&shape.note, &settings.shapes));
        } else {
            if shape.phase == GeometryPhase::Triangle && !settings.shapes.outgoing_enabled {
                commands.entity(entity).try_despawn();
                continue;
            }
            shape.phase = GeometryPhase::Outgoing;
            let age = beat_clock.elapsed_beats(shape.note.seconds, shape.clock);
            let flight = timing.0.get_or_insert_with(|| OutgoingFlight {
                duration_beats: settings.shapes.outgoing_duration_beats,
                heading: (destination
                    - triangle_origin(shape.from_right, shape.edge_percentile, size))
                .normalize_or(if shape.from_right {
                    Vec2::NEG_X
                } else {
                    Vec2::X
                }),
                start_length: 3.0_f32.sqrt() * triangle_size(&shape.note, &settings.shapes),
                origin: destination,
            });
            if age >= flight.duration_beats {
                commands.entity(entity).try_despawn();
                continue;
            }
            let progress = (age / flight.duration_beats) as f32;
            let (scale, offset) =
                outgoing_triangle_geometry(progress, flight.start_length, size, &settings.shapes);
            transform.translation = (outgoing_position_with(
                progress,
                flight.heading,
                flight.origin,
                size,
                flight.start_length,
                &settings,
            ) + flight.heading * offset)
                .extend(0.0);
            transform.rotation = Quat::from_rotation_z(flight.heading.to_angle());
            transform.scale = scale;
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
    mut shapes: Query<(
        &NoteGeometry,
        &mut NoteOutline,
        &OutgoingTiming,
        &VisualBeatClock,
    )>,
    settings: Res<VisualSettings>,
) {
    for (shape, mut outline, timing, beat_clock) in &mut shapes {
        let (geometry, width, tessellation_width) = match shape.phase {
            GeometryPhase::Triangle => (
                OutlineShape::ApproachTriangle,
                settings.triangle_stroke_width,
                None,
            ),
            GeometryPhase::Outgoing => {
                let progress = timing.0.as_ref().map_or(0.0, |flight| {
                    (beat_clock.elapsed_beats(shape.note.seconds, shape.clock)
                        / flight.duration_beats) as f32
                });
                let travel = settings.shapes.outgoing_movement_curve.sample(progress);
                (
                    OutlineShape::OutgoingTriangle,
                    settings
                        .shapes
                        .outgoing_start_stroke_width
                        .lerp(settings.shapes.outgoing_end_stroke_width, travel),
                    None,
                )
            }
        };
        let next = NoteOutline {
            shape: geometry,
            resolution: 0,
            width,
            tessellation_width,
            color: shape.color.to_linear(),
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

    fn cached_diamond_app() -> (App, Entity, Entity, Entity) {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_diamonds, animate_diamonds).chain());
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        let mut playback = MidiPlayback::new(default());
        playback.set_test_position(0.25);
        let song = app.world_mut().spawn(playback).id();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = true;
        app.world_mut().write_message(MidiNoteEvent {
            song,
            velocity: 73,
            ..note(60, 0)
        });
        app.update();
        let diamond = app
            .world_mut()
            .query_filtered::<Entity, With<DiamondPulse>>()
            .single(app.world())
            .unwrap();
        (app, song, window, diamond)
    }

    fn assert_diamond_color(app: &App, diamond: Entity) {
        let world = app.world();
        let settings = world.resource::<VisualSettings>();
        let pulse = world.get::<DiamondPulse>(diamond).unwrap();
        let blend = world.get::<TrackBlend>(diamond).unwrap();
        let expected = world
            .resource::<ScenePalette>()
            .note_color_with(
                blend.value(settings),
                pulse.note.velocity,
                &settings.palettes,
            )
            .to_linear();
        assert_eq!(world.get::<NoteOutline>(diamond).unwrap().color, expected);
    }

    #[test]
    fn diamond_color_edits_apply_with_spawning_disabled_paused_and_after_completion() {
        let (mut app, song, _, diamond) = cached_diamond_app();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(true, None);
        let original = *app.world().get::<Transform>(diamond).unwrap();
        for completed in [false, true] {
            if completed {
                app.world_mut().despawn(song);
            }
            for hidden in [true, false] {
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .diamonds_enabled = !hidden;
                *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Jewel;
                app.update();
                assert_diamond_color(&app, diamond);
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .palettes
                    .colors[ScenePalette::Jewel as usize][1] = [23, 209, 87];
                app.update();
                assert_diamond_color(&app, diamond);
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .palettes
                    .colors[ScenePalette::Jewel as usize][2] = [244, 53, 139];
                app.update();
                assert_diamond_color(&app, diamond);
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .fallback_track_blend = 0.17;
                app.update();
                assert_diamond_color(&app, diamond);
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .palettes
                    .note_brightness_gain = 0.61;
                app.update();
                assert_diamond_color(&app, diamond);
                app.world_mut().get_mut::<TrackBlend>(diamond).unwrap().0 = 0.83;
                app.update();
                assert_diamond_color(&app, diamond);
                app.update(); // An ordinary frame must retain the current color and phase.
                assert_diamond_color(&app, diamond);
                assert_eq!(*app.world().get::<Transform>(diamond).unwrap(), original);
                app.world_mut().get_mut::<TrackBlend>(diamond).unwrap().0 = f32::NAN;
            }
        }
    }

    #[test]
    fn diamond_color_edits_are_retained_until_a_window_is_available_again() {
        let (mut app, _, window, diamond) = cached_diamond_app();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = true;
        app.update();
        app.world_mut().despawn(window);
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Sunset;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .palettes
            .note_brightness_gain = 0.42;
        app.world_mut().get_mut::<TrackBlend>(diamond).unwrap().0 = 0.21;
        app.update();
        app.update(); // Change ticks expire while drawing has no primary window.
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        app.update();
        assert_diamond_color(&app, diamond);
    }

    #[test]
    fn diamonds_skip_disabled_onsets_and_existing_diamonds_finish_after_disabling() {
        use crate::midi::MidiSequence;

        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_diamonds, animate_diamonds).chain());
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
        let mut playback = MidiPlayback::new(MidiSequence::from_tempo_changes(&[
            (0.0, 120.0),
            (0.5, 240.0),
            (1.0, 90.0),
        ]));
        playback.set_test_position(0.25);
        let song = app.world_mut().spawn(playback).id();
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = false;
            settings.shapes.outgoing_enabled = false;
            settings.shapes.diamond_expansion_curve = MotionCurve::Linear;
        }
        let hit = MidiNoteEvent {
            song,
            seconds: 0.25,
            velocity: 64,
            ..note(60, 0)
        };
        for event in [
            hit,
            MidiNoteEvent { key: 36, ..hit },
            MidiNoteEvent {
                channel: DRUM_CHANNEL,
                ..hit
            },
            MidiNoteEvent {
                kind: NoteKind::Off,
                ..hit
            },
            MidiNoteEvent {
                song: Entity::PLACEHOLDER,
                ..hit
            },
        ] {
            app.world_mut().write_message(event);
        }
        app.update();
        assert!(
            app.world_mut()
                .query::<&DiamondPulse>()
                .iter(app.world())
                .next()
                .is_none()
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = true;
        app.update();
        assert!(
            app.world_mut()
                .query::<&DiamondPulse>()
                .iter(app.world())
                .next()
                .is_none(),
            "enabling does not replay skipped onsets"
        );
        app.world_mut().write_message(hit);
        app.update();
        let diamond = app
            .world_mut()
            .query_filtered::<Entity, With<DiamondPulse>>()
            .single(app.world())
            .unwrap();
        let transform = app.world().get::<Transform>(diamond).unwrap();
        assert_eq!(transform.translation, Vec3::ZERO);
        assert_eq!(transform.rotation, Quat::IDENTITY);
        assert_eq!(transform.scale, Vec3::splat(16.0));
        let outline = app.world().get::<NoteOutline>(diamond).unwrap();
        assert_eq!(outline.shape, OutlineShape::NoteDiamond);
        assert_eq!(outline.color.alpha, 1.0);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = true;
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.0);
        app.update();
        // Half a beat at 120 BPM, followed by two beats at 240 BPM.
        let radius = 16.0 + (924.0 - 16.0) * (2.5 / 3.4) as f32;
        let expanded = *app.world().get::<Transform>(diamond).unwrap();
        assert!((expanded.scale.x - radius).abs() < 0.001);
        assert_eq!(
            app.world().get::<NoteOutline>(diamond).unwrap().color,
            ScenePalette::Neon.note_color(0.5, hit.velocity).to_linear()
        );

        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(true, None);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs(10));
        app.update();
        assert_eq!(*app.world().get::<Transform>(diamond).unwrap(), expanded);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = false;
        app.update();
        assert_eq!(
            app.world().get::<NoteOutline>(diamond).unwrap().color.alpha,
            1.0
        );
        // Appearance edits apply live while the captured 3.4-beat lifetime stays fixed.
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.diamonds_enabled = true;
            settings.shapes.diamond_expansion_beats = 30.0;
            settings.shapes.diamond_start_radius = 40.0;
            settings.triangle_stroke_width = 7.0;
        }
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(400.0, 900.0);
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        app.update();
        let radius = 40.0 + (674.0 - 40.0) * (2.5 / 3.4) as f32;
        assert!((app.world().get::<Transform>(diamond).unwrap().scale.x - radius).abs() < 0.001);
        let outline = app.world().get::<NoteOutline>(diamond).unwrap();
        assert_eq!(outline.width, 7.0);
        assert_eq!(
            outline.color,
            ScenePalette::Aurora
                .note_color(0.5, hit.velocity)
                .to_linear()
        );
        assert_eq!(
            app.world()
                .get::<DiamondPulse>(diamond)
                .unwrap()
                .duration_beats,
            3.4
        );

        // Existing diamonds finish through the retained 90 BPM tail while spawning is disabled.
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .diamonds_enabled = false;
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.5));
        app.update();
        assert!(app.world().get_entity(diamond).is_ok());
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.11));
        app.update();
        assert!(app.world().get_entity(diamond).is_err());
    }

    #[test]
    fn outgoing_triangles_bass_and_drums_follow_beats_through_changes_pause_and_completion() {
        use crate::midi::MidiSequence;
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiSeekEvent>()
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
            settings.shapes.outgoing_growth_curve = MotionCurve::Linear;
            settings.shapes.outgoing_movement_curve = MotionCurve::Linear;
            settings.shapes.bass_expansion_curve = MotionCurve::Linear;
            settings.shapes.min_despawn_radius = 0.0;
            settings.shapes.bass_end_factor = 0.001;
        }
        let mut playback = MidiPlayback::new(MidiSequence::from_tempo_changes(&[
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
        let line = app
            .world_mut()
            .query_filtered::<Entity, With<NoteGeometry>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            app.world().get::<NoteGeometry>(line).unwrap().phase,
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
            app.world().get::<NoteGeometry>(line).unwrap().phase,
            GeometryPhase::Outgoing
        );
        assert_eq!(
            app.world().get::<Transform>(line).unwrap().translation,
            Vec3::ZERO
        );
        // A hitch crosses a tempo change: half a beat at 120, then one at 240.
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.75);
        app.update();
        let progress = 1.5 / 3.4;
        let start_length = 34.0 * 3.0_f32.sqrt();
        let expected_line = start_length.lerp(Vec2::new(1000.0, 800.0).length(), progress as f32);
        let expected_position = Vec3::new(528.0 * progress as f32, 0.0, 0.0);
        assert!(
            (app.world().get::<Transform>(line).unwrap().scale.y * 3.0_f32.sqrt() - expected_line)
                .abs()
                < 0.001
        );
        assert!(
            (app.world().get::<Transform>(line).unwrap().translation - expected_position).length()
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
            (app.world().get::<Transform>(line).unwrap().scale.y * 3.0_f32.sqrt() - expected_line)
                .abs()
                < 0.001
        );
        assert!(
            (app.world().get::<Transform>(line).unwrap().translation - expected_position).length()
                < 0.001
        );
        // Duration edits affect new phases, while existing effects retain 3.4 beats.
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.outgoing_duration_beats = 30.0;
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
        assert!(app.world().get_entity(line).is_ok());
        assert!(
            rings
                .iter()
                .all(|&ring| app.world().get_entity(ring).is_ok())
        );
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.301));
        app.update();
        assert!(app.world().get_entity(line).is_err());
        assert!(
            rings
                .iter()
                .all(|&ring| app.world().get_entity(ring).is_err())
        );
    }

    #[test]
    fn outgoing_triangles_keep_the_incoming_heading_and_base_with_an_independent_duration() {
        for from_right in [false, true] {
            for edge_percentile in [0.0, 0.15, 0.5, 0.9, 1.0] {
                let mut app = App::new();
                app.init_resource::<Time<Real>>()
                    .init_resource::<VisualSettings>()
                    .add_systems(Update, (animate_geometry, update_note_outlines).chain());
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .incoming_movement_curve = MotionCurve::Linear;
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .outgoing_duration_beats = 8.0;
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .outgoing_start_stroke_width = 12.0;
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
                let song = app.world_mut().spawn(MidiPlayback::new(default())).id();
                let entity = app
                    .world_mut()
                    .spawn(NoteGeometry {
                        note: MidiNoteEvent {
                            song,
                            seconds: 1.0,
                            approach_seconds: 0.5,
                            ..note(60, 0)
                        },
                        from_right,
                        edge_percentile,
                        color: Color::WHITE,
                        phase: GeometryPhase::Triangle,
                        clock: 0.5,
                    })
                    .id();
                let position = |app: &mut App, seconds| {
                    app.world_mut()
                        .get_mut::<MidiPlayback>(song)
                        .unwrap()
                        .set_test_position(seconds);
                    app.update();
                };
                position(&mut app, 0.75);
                let incoming = *app.world().get::<Transform>(entity).unwrap();
                let origin = triangle_origin(from_right, edge_percentile, Vec2::new(1000.0, 800.0));
                assert!((incoming.translation.truncate() - origin * 0.5).length() < 0.001);
                assert_eq!(
                    app.world().get::<NoteGeometry>(entity).unwrap().phase,
                    GeometryPhase::Triangle
                );
                position(&mut app, 1.0);
                let onset = *app.world().get::<Transform>(entity).unwrap();
                let heading = (incoming.rotation * Vec3::X).truncate();
                let tangent = (onset.rotation * Vec3::Y).truncate();
                assert_eq!(onset.translation, Vec3::ZERO);
                assert!((onset.scale.x - incoming.scale.x).abs() < 0.001);
                assert!(heading.dot(tangent).abs() < 0.0001);
                assert!(heading.dot((onset.rotation * Vec3::X).truncate()) > 0.9999);
                assert_eq!(
                    app.world().get::<NoteOutline>(entity).unwrap().shape,
                    OutlineShape::OutgoingTriangle
                );
                assert_eq!(app.world().get::<NoteOutline>(entity).unwrap().width, 12.0);
                assert_eq!(
                    app.world()
                        .get::<NoteOutline>(entity)
                        .unwrap()
                        .tessellation_width,
                    None
                );
                position(&mut app, 2.0);
                let outgoing = *app.world().get::<Transform>(entity).unwrap();
                assert!(outgoing.translation.truncate().dot(heading) > 0.0);
                assert!(outgoing.translation.truncate().perp_dot(heading).abs() < 0.001);
                assert!(outgoing.scale.y > onset.scale.y);
                assert!(outgoing.scale.x < onset.scale.x);
                let expected_width = 12.0 - 10.0 * MotionCurve::CircularOut.sample(0.25);
                assert!(
                    (app.world().get::<NoteOutline>(entity).unwrap().width - expected_width).abs()
                        < 0.0001
                );
                // Resize and edit the next line's duration. This flight keeps
                // its original heading, base length and eight-beat deadline.
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .resolution
                    .set(400.0, 900.0);
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .outgoing_duration_beats = 1.0;
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.shapes.outgoing_start_stroke_width = 4.0;
                    settings.shapes.outgoing_end_stroke_width = 16.0;
                }
                position(&mut app, 3.0);
                let resized = app.world().get::<Transform>(entity).unwrap();
                assert!(heading.dot((resized.rotation * Vec3::X).truncate()) > 0.9999);
                let expected_width = 4.0 + 12.0 * MotionCurve::CircularOut.sample(0.5);
                let outline = app.world().get::<NoteOutline>(entity).unwrap();
                assert!((outline.width - expected_width).abs() < 0.0001);
                assert_eq!(outline.tessellation_width, None);
                assert_eq!(
                    app.world()
                        .get::<OutgoingTiming>(entity)
                        .unwrap()
                        .0
                        .as_ref()
                        .unwrap()
                        .duration_beats,
                    8.0
                );
                position(&mut app, 4.999);
                assert!(app.world().get_entity(entity).is_ok());
                position(&mut app, 5.0);
                assert!(app.world().get_entity(entity).is_err());
            }
        }
    }

    #[test]
    fn disabled_shapes_skip_spawning_and_triangle_phases_remain_independent() {
        for incoming in [false, true] {
            for outgoing in [false, true] {
                let mut app = App::new();
                app.init_resource::<Time<Real>>()
                    .init_resource::<VisualSettings>()
                    .init_resource::<ScenePalette>()
                    .add_message::<MidiNoteApproachEvent>()
                    .add_message::<MidiSeekEvent>()
                    .add_message::<MidiNoteEvent>()
                    .add_systems(
                        Update,
                        (
                            spawn_geometry,
                            spawn_bass_rings,
                            spawn_diamonds,
                            animate_geometry,
                            animate_bass,
                            animate_diamonds,
                            update_note_outlines,
                        )
                            .chain(),
                    );
                app.world_mut().spawn((Window::default(), PrimaryWindow));
                let mut playback = MidiPlayback::new(default());
                playback.set_test_position(0.0);
                let song = app.world_mut().spawn(playback).id();
                let hit = MidiNoteEvent {
                    song,
                    seconds: 0.5,
                    approach_seconds: 0.0,
                    ..note(60, 0)
                };
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.shapes.triangles_enabled = incoming;
                    settings.shapes.outgoing_enabled = outgoing;
                    settings.shapes.bass_rings_enabled = false;
                    settings.shapes.diamonds_enabled = false;
                }
                app.world_mut().write_message(MidiNoteApproachEvent(hit));
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteOutline>()
                        .iter(app.world())
                        .count(),
                    usize::from(incoming),
                    "disabled approaches must not create render entities"
                );
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(0.5);
                for event in [
                    hit,
                    MidiNoteEvent { key: 36, ..hit },
                    MidiNoteEvent {
                        channel: DRUM_CHANNEL,
                        ..hit
                    },
                ] {
                    app.world_mut().write_message(event);
                }
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteOutline>()
                        .iter(app.world())
                        .count(),
                    usize::from(outgoing),
                    "only the enabled outgoing phase may spawn at onset"
                );
                for shape in app.world_mut().query::<&NoteGeometry>().iter(app.world()) {
                    assert_eq!(shape.phase, GeometryPhase::Outgoing);
                }
                // Re-enabling does not recreate old notes. Only new onsets spawn.
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.shapes.triangles_enabled = true;
                    settings.shapes.outgoing_enabled = true;
                    settings.shapes.bass_rings_enabled = true;
                    settings.shapes.diamonds_enabled = true;
                }
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteOutline>()
                        .iter(app.world())
                        .count(),
                    usize::from(outgoing)
                );
                let next = MidiNoteEvent {
                    seconds: 1.0,
                    approach_seconds: 0.5,
                    ..hit
                };
                app.world_mut().write_message(MidiNoteApproachEvent(next));
                for event in [
                    hit,
                    MidiNoteEvent { key: 36, ..hit },
                    MidiNoteEvent {
                        channel: DRUM_CHANNEL,
                        ..hit
                    },
                ] {
                    app.world_mut().write_message(event);
                }
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteGeometry>()
                        .iter(app.world())
                        .count(),
                    usize::from(outgoing) + 1
                );
                assert_eq!(
                    app.world_mut()
                        .query::<&BassPulse>()
                        .iter(app.world())
                        .count(),
                    2
                );
                assert_eq!(
                    app.world_mut()
                        .query::<&DiamondPulse>()
                        .iter(app.world())
                        .count(),
                    1
                );
                // Disabling leaves existing artwork visible, with its original lifetime.
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.shapes.triangles_enabled = false;
                    settings.shapes.outgoing_enabled = false;
                    settings.shapes.bass_rings_enabled = false;
                    settings.shapes.diamonds_enabled = false;
                }
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteGeometry>()
                        .iter(app.world())
                        .count(),
                    usize::from(outgoing) + 1
                );
                assert!(
                    app.world_mut()
                        .query::<&NoteOutline>()
                        .iter(app.world())
                        .all(|outline| outline.color.alpha > 0.0)
                );
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(1.0);
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteGeometry>()
                        .iter(app.world())
                        .count(),
                    usize::from(outgoing),
                    "the existing approach finishes without starting a disabled outgoing phase"
                );
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(10.0);
                app.update();
                assert_eq!(
                    app.world_mut()
                        .query::<&NoteOutline>()
                        .iter(app.world())
                        .count(),
                    0
                );
            }
        }
    }

    #[test]
    fn outgoing_only_launches_follow_onset_toggles_and_clear_pending_notes_on_seek() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiSeekEvent>()
            .add_systems(Update, (spawn_geometry, animate_geometry).chain());
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let mut playback = MidiPlayback::new(default());
        playback.set_test_position(0.0);
        let song = app.world_mut().spawn(playback).id();
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangles_enabled = false;
            settings.shapes.outgoing_enabled = false;
        }
        let hit = MidiNoteEvent {
            song,
            seconds: 0.5,
            approach_seconds: 0.0,
            ..note(60, 0)
        };
        app.world_mut().write_message(MidiNoteApproachEvent(hit));
        app.update();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .outgoing_enabled = true;
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.5);
        app.update();
        let first = app
            .world_mut()
            .query::<&NoteGeometry>()
            .single(app.world())
            .unwrap();
        assert_eq!(first.phase, GeometryPhase::Outgoing);
        assert!(!first.from_right);
        app.world_mut()
            .write_message(MidiNoteApproachEvent(MidiNoteEvent {
                seconds: 1.0,
                approach_seconds: 0.5,
                ..hit
            }));
        app.update();
        app.world_mut()
            .write_message(MidiSeekEvent { song, seconds: 2.0 });
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(2.0);
        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&NoteGeometry>()
                .iter(app.world())
                .count(),
            1,
            "seeking drops queued outgoing-only notes instead of spawning skipped notes"
        );
    }

    #[test]
    fn live_size_edits_keep_the_outgoing_captured_base_length_and_retirement_deadline() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let entity = app
            .world_mut()
            .spawn(NoteGeometry {
                note: note(60, 0),
                from_right: false,
                edge_percentile: 0.5,
                color: Color::WHITE,
                phase: GeometryPhase::Outgoing,
                clock: 0.0,
            })
            .id();
        app.world_mut().run_system_once(animate_geometry).unwrap();
        let start_length = triangle_size(&note(60, 0), &ShapeSettings::default()) * 3.0_f32.sqrt();
        assert_eq!(
            app.world().get::<Transform>(entity).unwrap().scale.x,
            start_length / 3.0_f32.sqrt()
        );
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.shapes.triangle_base_size = 40.0;
            settings.shapes.outgoing_end_factor = 2.0;
            settings.shapes.outgoing_duration_beats = 30.0;
        }
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert_eq!(
            app.world().get::<Transform>(entity).unwrap().scale.x,
            start_length / 3.0_f32.sqrt()
        );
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
                    from_right: false,
                    edge_percentile: 0.5,
                    color: Color::WHITE,
                    phase: GeometryPhase::Outgoing,
                    clock: 0.25,
                },
                TrackBlend(0.0),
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
        assert_eq!(shape.phase, GeometryPhase::Outgoing);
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
    fn visual_tempos_scale_outgoing_durations_in_beats() {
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
            let line = app
                .world_mut()
                .spawn((
                    NoteGeometry {
                        note: onset_note,
                        clock: onset,
                        from_right: false,
                        edge_percentile: 0.5,
                        color: Color::WHITE,
                        phase: GeometryPhase::Outgoing,
                    },
                    MidiPlayback::new(crate::midi::MidiSequence::from_tempo_changes(&[(0.0, bpm)]))
                        .visual_beat_clock(),
                ))
                .id();
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(
                    beat * OUTGOING_DURATION_BEATS * 0.99,
                ));
            app.world_mut().run_system_once(animate_geometry).unwrap();
            assert!(app.world().get_entity(line).is_ok());
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(
                    beat * OUTGOING_DURATION_BEATS * 0.02,
                ));
            app.world_mut().run_system_once(animate_geometry).unwrap();
            assert!(app.world().get_entity(line).is_err());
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
    fn triangle_flights_alternate_sides_and_use_full_segment_percentiles_through_resizing() {
        use crate::midi::{MidiSequence, SongStage, TimedNote};

        // Repeated pitches share a percentile but alternate sides, and the
        // alternation continues across repeated section labels.
        let regions = [
            (
                0.0,
                1.0,
                vec![
                    (
                        60,
                        [Vec2::new(-500.0, -300.0), Vec2::new(-200.0, -700.0 / 3.0)],
                    ),
                    (
                        60,
                        [Vec2::new(500.0, -300.0), Vec2::new(200.0, -700.0 / 3.0)],
                    ),
                    (
                        60,
                        [Vec2::new(-500.0, -300.0), Vec2::new(-200.0, -700.0 / 3.0)],
                    ),
                    (61, [Vec2::new(500.0, 300.0), Vec2::new(200.0, 700.0 / 3.0)]),
                    (
                        84,
                        [Vec2::new(-300.0, 400.0), Vec2::new(-200.0, 1400.0 / 3.0)],
                    ),
                ],
            ),
            (
                2.0,
                2.0,
                vec![
                    (72, [Vec2::new(0.0, -400.0), Vec2::new(0.0, -500.0)]),
                    (78, [Vec2::new(-450.0, -400.0), Vec2::new(-200.0, -350.0)]),
                    (84, [Vec2::new(500.0, 0.0), Vec2::new(200.0, 0.0)]),
                    (90, [Vec2::new(-450.0, 400.0), Vec2::new(-200.0, 350.0)]),
                    (96, [Vec2::new(0.0, 400.0), Vec2::new(0.0, 500.0)]),
                ],
            ),
            (
                4.0,
                4.0,
                vec![(72, [Vec2::new(-500.0, 0.0), Vec2::new(-200.0, 0.0)])],
            ),
            (
                6.0,
                6.0,
                vec![
                    (60, [Vec2::new(0.0, -400.0), Vec2::new(0.0, -500.0)]),
                    (72, [Vec2::new(-500.0, 0.0), Vec2::new(-200.0, 0.0)]),
                    (84, [Vec2::new(0.0, 400.0), Vec2::new(0.0, 500.0)]),
                ],
            ),
        ];
        let mut sequence = MidiSequence {
            notes: regions
                .iter()
                .flat_map(|&(_, seconds, ref notes)| {
                    notes
                        .iter()
                        .enumerate()
                        .map(move |(track, &(key, _))| TimedNote {
                            seconds,
                            approach_seconds: seconds - 0.5,
                            track,
                            channel: 0,
                            key,
                            velocity: 100,
                            kind: NoteKind::On,
                        })
                })
                .collect(),
            stages: regions
                .iter()
                .map(|&(seconds, _, _)| SongStage {
                    seconds,
                    label: "verse".into(),
                })
                .collect(),
            ..default()
        };
        // Bass and drums count toward the full segment percentile distribution.
        for (key, channel) in [(24, 0), (120, DRUM_CHANNEL)] {
            sequence.notes.push(TimedNote {
                seconds: 1.0,
                approach_seconds: 0.5,
                track: 1,
                channel,
                key,
                velocity: 100,
                kind: NoteKind::On,
            });
        }
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiSeekEvent>()
            .add_systems(Update, (spawn_geometry, animate_geometry).chain());
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .incoming_movement_curve = MotionCurve::Linear;
        let window = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        let song = app.world_mut().spawn(MidiPlayback::new(sequence)).id();
        for (_, onset, notes) in regions {
            // Skipped bass/drum approaches do not consume a side in the sequence.
            for (key, channel) in [(24, 0), (120, DRUM_CHANNEL)] {
                app.world_mut()
                    .write_message(MidiNoteApproachEvent(MidiNoteEvent {
                        song,
                        seconds: onset,
                        approach_seconds: onset - 0.5,
                        ..note(key, channel)
                    }));
            }
            for (track, &(key, _)) in notes.iter().enumerate() {
                app.world_mut()
                    .write_message(MidiNoteApproachEvent(MidiNoteEvent {
                        song,
                        track,
                        seconds: onset,
                        approach_seconds: onset - 0.5,
                        ..note(key, 0)
                    }));
            }
            for (layout, (width, height, elapsed)) in [(1000.0, 800.0, 0.0), (400.0, 1000.0, 0.25)]
                .into_iter()
                .enumerate()
            {
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .resolution
                    .set(width, height);
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(onset - 0.5 + elapsed);
                // Color fallback edits do not move single-pitch percentiles.
                app.world_mut()
                    .resource_mut::<VisualSettings>()
                    .shapes
                    .fallback_track_blend = elapsed as f32;
                app.update();
                let world = app.world_mut();
                let mut shapes = world.query::<(&NoteGeometry, &Transform)>();
                let current: Vec<_> = shapes
                    .iter(world)
                    .filter(|(shape, _)| shape.note.seconds == onset)
                    .collect();
                assert_eq!(current.len(), notes.len());
                for (shape, transform) in current {
                    let origin = notes[shape.note.track].1[layout];
                    let expected = origin * (1.0 - elapsed as f32 / 0.5);
                    assert!((transform.translation.truncate() - expected).length() < 0.001);
                    assert!(
                        (transform.rotation * Vec3::X)
                            .truncate()
                            .dot((-origin).normalize())
                            > 0.9999
                    );
                    assert_eq!(shape.phase, GeometryPhase::Triangle);
                }
            }
            // Edit the incoming easing during flight without changing the
            // frozen source position, captured percentile or arrival deadline.
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .shapes
                .incoming_movement_curve = MotionCurve::QuadraticIn;
            app.update();
            {
                let world = app.world_mut();
                let mut shapes = world.query::<(&NoteGeometry, &Transform)>();
                for (shape, transform) in shapes
                    .iter(world)
                    .filter(|(shape, _)| shape.note.seconds == onset)
                {
                    let expected = notes[shape.note.track].1[1] * 0.75;
                    assert!((transform.translation.truncate() - expected).length() < 0.001);
                    assert_eq!(shape.phase, GeometryPhase::Triangle);
                }
            }
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .shapes
                .incoming_movement_curve = MotionCurve::Linear;
            app.world_mut()
                .get_mut::<MidiPlayback>(song)
                .unwrap()
                .set_test_position(onset);
            app.update();
            let world = app.world_mut();
            let mut shapes = world.query::<(&NoteGeometry, &Transform)>();
            for (shape, transform) in shapes
                .iter(world)
                .filter(|(shape, _)| shape.note.seconds == onset)
            {
                assert_eq!(shape.phase, GeometryPhase::Outgoing);
                assert_eq!(transform.translation, Vec3::ZERO);
            }
        }

        // After fourteen launches, consume the next left turn on the old song.
        // The replacement must also start left rather than inheriting right.
        let replacement = app.world_mut().spawn(MidiPlayback::new(default())).id();
        for firing_song in [song, replacement] {
            app.world_mut()
                .get_mut::<MidiPlayback>(firing_song)
                .unwrap()
                .set_test_position(7.5);
            app.world_mut()
                .write_message(MidiNoteApproachEvent(MidiNoteEvent {
                    song: firing_song,
                    seconds: 8.0,
                    approach_seconds: 7.5,
                    ..note(60, 0)
                }));
            app.update();
            let world = app.world_mut();
            let mut shapes = world.query::<&NoteGeometry>();
            let shape = shapes
                .iter(world)
                .find(|shape| shape.note.song == firing_song && shape.note.seconds == 8.0)
                .unwrap();
            assert!(!shape.from_right);
        }
    }

    #[test]
    fn triangles_bass_and_drums_use_source_track_colors_across_pitches_and_sections() {
        use crate::midi::{MidiSequence, SongStage, TimedNote};

        let mut inputs = Vec::new();
        for (seconds, keys) in [(0.0, [24, 60, 84]), (5.0, [36, 42, 72])] {
            for track in [1, 4, 9] {
                for key in keys {
                    for velocity in [1, 64, 127] {
                        for channel in [0, DRUM_CHANNEL] {
                            inputs.push((seconds, track, key, velocity, channel));
                        }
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
                .add_message::<MidiSeekEvent>()
                .add_message::<MidiNoteEvent>()
                .add_systems(Update, (spawn_geometry, spawn_bass_rings).chain());
            let sequence = MidiSequence {
                notes: inputs
                    .iter()
                    .map(|&(seconds, track, key, velocity, channel)| TimedNote {
                        seconds,
                        approach_seconds: seconds - 0.5,
                        track,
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
            for &(seconds, track, key, velocity, channel) in &inputs {
                let note = MidiNoteEvent {
                    song,
                    track,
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
            let expected_blend = |track| match track {
                1 => 0.0,
                4 => 0.5,
                9 => 1.0,
                _ => panic!("unexpected source track"),
            };
            let mut triangles = world.query::<(&NoteGeometry, &TrackBlend)>();
            assert_eq!(triangles.iter(world).count(), 27);
            for (shape, blend) in triangles.iter(world) {
                assert_eq!(blend.0, expected_blend(shape.note.track));
                assert_eq!(
                    shape.color,
                    palette.note_color(blend.0, shape.note.velocity)
                );
            }
            let mut rings = world.query::<(&BassPulse, &NoteOutline, &TrackBlend)>();
            assert_eq!(rings.iter(world).count(), 81);
            for (pulse, outline, blend) in rings.iter(world) {
                assert_eq!(blend.0, expected_blend(pulse.note.track));
                assert_eq!(
                    outline.color,
                    palette.note_color(blend.0, pulse.note.velocity).to_linear()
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
                TrackBlend(0.25),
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
                    phase: GeometryPhase::Outgoing,
                    from_right: false,
                    edge_percentile: 0.5,
                    color: ScenePalette::Neon.note_color(0.75, 110),
                },
                TrackBlend(0.75),
            ))
            .id();
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        app.world_mut().run_system_once(apply_palette).unwrap();
        let shape = app.world().get::<NoteGeometry>(shape).unwrap();
        assert_eq!(shape.color, ScenePalette::Aurora.note_color(0.75, 110));
        assert_eq!(shape.clock, 0.2);
        assert_eq!(shape.phase, GeometryPhase::Outgoing);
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
    fn triangle_origins_cover_each_half_perimeter_for_any_window_shape() {
        for size in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(400.0, 900.0),
            Vec2::splat(600.0),
        ] {
            let half = size * 0.5;
            let half_perimeter = size.x + size.y;
            for (from_right, x) in [(false, -half.x), (true, half.x)] {
                for (percentile, expected) in [
                    (0.0, Vec2::new(0.0, -half.y)),
                    (half.x / half_perimeter, Vec2::new(x, -half.y)),
                    (0.5, Vec2::new(x, 0.0)),
                    ((half.x + size.y) / half_perimeter, Vec2::new(x, half.y)),
                    (1.0, Vec2::new(0.0, half.y)),
                ] {
                    assert!(
                        (triangle_origin(from_right, percentile, size) - expected).length() < 0.001
                    );
                }
                let mut previous_y = -half.y;
                for step in 0..=1000 {
                    let percentile = step as f32 / 1000.0;
                    let point = triangle_origin(from_right, percentile, size);
                    assert!(point.x.abs() <= half.x + 0.001);
                    assert!(if from_right {
                        point.x >= 0.0
                    } else {
                        point.x <= 0.0
                    });
                    assert!(
                        (point.x.abs() - half.x).abs() < 0.001
                            || (point.y.abs() - half.y).abs() < 0.001
                    );
                    assert!(point.y >= previous_y && point.y <= half.y);
                    let mirrored = triangle_origin(!from_right, percentile, size);
                    assert_eq!(mirrored, Vec2::new(-point.x, point.y));
                    previous_y = point.y;
                }
            }
        }
    }

    #[test]
    fn incoming_easing_curves_preserve_launch_positions_and_note_deadlines() {
        for edge in [Vec2::new(640.0, 30.0), Vec2::new(-200.0, -360.0)] {
            for beat in [0.333, 0.5, 0.75, 1.0] {
                let launch = 4.0 - beat;
                for (curve, midpoint_remaining) in [
                    (MotionCurve::Linear, 0.5),
                    (MotionCurve::QuadraticIn, 0.75),
                    (MotionCurve::CircularOut, 1.0 - 0.8660254),
                    (MotionCurve::ExponentialIn, 992.0 / 1023.0),
                    (MotionCurve::ExponentialOut, 31.0 / 1023.0),
                ] {
                    assert_eq!(
                        flight_position(edge, Vec2::ZERO, launch, launch, 4.0, curve),
                        edge
                    );
                    assert!(
                        (flight_position(edge, Vec2::ZERO, 4.0 - beat * 0.5, launch, 4.0, curve)
                            - edge * midpoint_remaining)
                            .length()
                            < 0.001
                    );
                    assert_eq!(
                        flight_position(edge, Vec2::ZERO, 4.0, launch, 4.0, curve),
                        Vec2::ZERO
                    );
                    assert_eq!(
                        flight_position(edge, Vec2::ZERO, 4.05, launch, 4.0, curve),
                        Vec2::ZERO
                    );
                }
            }
        }
    }

    #[test]
    fn bass_expansion_eases_out_circularly_and_clamps_at_its_target() {
        for size in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(400.0, 900.0),
            Vec2::splat(200.0),
        ] {
            let start = size.min_element() * 0.095;
            let end = (size.length() * 0.5).max(300.0);
            assert_eq!(bass_radius(-1.0, size), start);
            assert!((bass_radius(BASS_EXPANSION_BEATS, size) - end).abs() < 0.001);
            assert!((bass_radius(20.0, size) - end).abs() < 0.001);
            let midpoint = (bass_radius(BASS_EXPANSION_BEATS * 0.5, size) - start) / (end - start);
            assert!((midpoint - 0.8660254).abs() < 0.00001);
            for (curve, expected) in [(MotionCurve::Linear, 0.5), (MotionCurve::QuadraticIn, 0.25)]
            {
                let settings = ShapeSettings {
                    bass_expansion_curve: curve,
                    ..default()
                };
                let radius = bass_radius_with(
                    BASS_EXPANSION_BEATS * 0.5,
                    size,
                    BASS_EXPANSION_BEATS,
                    &settings,
                );
                assert!((radius - start.lerp(end, expected)).abs() < 0.001);
            }
        }
    }

    #[test]
    fn triangles_predict_the_hit_target_and_meet_rings_across_tempos_pause_and_looping() {
        use crate::midi::MidiSequence;

        for (onset, onset_beats) in [(1.1, 2.1), (5.575, 15.525)] {
            for (fraction, circle, speed) in
                [(0.0, false, 0.25), (0.4, false, 2.0), (0.8, true, 1.0)]
            {
                let clip = OutlineClip::embedded();
                let future = clip.target_at_beats(onset_beats);
                let mut playback = MidiPlayback::new(MidiSequence::from_tempo_changes(&[
                    (0.0, 120.0),
                    (0.4, 60.0),
                    (0.8, 180.0),
                ]));
                let launch = playback.seconds_at_beat(playback.beats_at_seconds(onset) - 1.0);
                let displayed = clip.target_at_beats(playback.beats_at_seconds(launch));
                playback.set_playback_speed(speed, None);
                playback.set_test_position(launch);
                let mut app = App::new();
                app.init_resource::<Time<Real>>()
                    .init_resource::<VisualSettings>()
                    .init_resource::<ScenePalette>()
                    .insert_resource(clip)
                    .insert_resource(displayed)
                    .add_message::<MidiNoteApproachEvent>()
                    .add_message::<MidiSeekEvent>()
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
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.playback_speed = speed;
                    settings.shapes.incoming_movement_curve = MotionCurve::Linear;
                    settings.shapes.bass_spawn_fraction = fraction;
                    settings.shapes.bass_spawn_circle_enabled = circle;
                }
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
                let song = app.world_mut().spawn(playback).id();
                app.world_mut()
                    .write_message(MidiNoteApproachEvent(MidiNoteEvent {
                        song,
                        seconds: onset,
                        approach_seconds: launch,
                        ..note(72, 0)
                    }));
                app.update();
                let triangle = app
                    .world_mut()
                    .query_filtered::<Entity, With<NoteGeometry>>()
                    .single(app.world())
                    .unwrap();
                let target = app
                    .world()
                    .get::<TriangleTarget>(triangle)
                    .unwrap()
                    .0
                    .unwrap();
                assert!(target.point.abs_diff_eq(future.point, 1e-5));
                let expected = |app: &App| {
                    bass_spawn_origin(
                        Some(&future),
                        app.world().get::<Window>(window),
                        app.world().resource::<VisualSettings>(),
                    )
                };
                let shape = app.world().get::<NoteGeometry>(triangle).unwrap();
                let edge = triangle_origin(
                    shape.from_right,
                    shape.edge_percentile,
                    Vec2::new(1000.0, 800.0),
                );
                assert!(
                    app.world()
                        .get::<Transform>(triangle)
                        .unwrap()
                        .translation
                        .truncate()
                        .abs_diff_eq(edge, 1e-3)
                );
                let middle = (launch + onset) * 0.5;
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(middle);
                app.world_mut().resource_mut::<DancerBeatTarget>().point = Vec2::new(-0.35, 0.35);
                app.update();
                let halfway = *app.world().get::<Transform>(triangle).unwrap();
                assert!(
                    halfway
                        .translation
                        .truncate()
                        .abs_diff_eq(edge.lerp(expected(&app), 0.5), 1e-3)
                );
                assert!(
                    (halfway.rotation * Vec3::X)
                        .truncate()
                        .dot((expected(&app) - edge).normalize())
                        > 0.9999
                );

                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_paused(true, None);
                app.world_mut()
                    .resource_mut::<Time<Real>>()
                    .advance_by(Duration::from_secs(1));
                app.update();
                assert_eq!(*app.world().get::<Transform>(triangle).unwrap(), halfway);
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .resolution
                    .set(600.0, 1000.0);
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    if circle {
                        settings.shapes.bass_spawn_circle_radius = 220.0;
                    } else if fraction > 0.0 {
                        settings.shapes.bass_spawn_fraction = 0.7;
                    }
                }
                app.update();
                let shape = app.world().get::<NoteGeometry>(triangle).unwrap();
                let edge = triangle_origin(
                    shape.from_right,
                    shape.edge_percentile,
                    Vec2::new(600.0, 1000.0),
                );
                let destination = expected(&app);
                assert!(
                    app.world()
                        .get::<Transform>(triangle)
                        .unwrap()
                        .translation
                        .truncate()
                        .abs_diff_eq(edge.lerp(destination, 0.5), 1e-3)
                );
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_paused(false, None);
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(onset);
                app.world_mut().write_message(MidiNoteEvent {
                    song,
                    seconds: onset,
                    ..note(36, 0)
                });
                app.update();
                assert!(
                    app.world()
                        .get::<Transform>(triangle)
                        .unwrap()
                        .translation
                        .truncate()
                        .abs_diff_eq(destination, 1e-3)
                );
                let ring = app
                    .world_mut()
                    .query_filtered::<Entity, With<BassPulse>>()
                    .single(app.world())
                    .unwrap();
                assert!(
                    app.world()
                        .get::<Transform>(ring)
                        .unwrap()
                        .translation
                        .truncate()
                        .abs_diff_eq(destination, 1e-3)
                );

                // A delayed frame must sample each onset, rather than the current guide point.
                let later_onset = onset + 0.02;
                let later_target = app.world().resource::<OutlineClip>().target_at_beats(
                    app.world()
                        .get::<MidiPlayback>(song)
                        .unwrap()
                        .beats_at_seconds(later_onset),
                );
                let later_destination = bass_spawn_origin(
                    Some(&later_target),
                    app.world().get::<Window>(window),
                    app.world().resource::<VisualSettings>(),
                );
                app.world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(onset + 0.05);
                app.world_mut().write_message(MidiNoteEvent {
                    song,
                    seconds: later_onset,
                    ..note(38, DRUM_CHANNEL)
                });
                app.update();
                let world = app.world_mut();
                let mut rings = world.query::<(&BassPulse, &Transform)>();
                assert_eq!(rings.iter(world).count(), 2);
                for (pulse, transform) in rings.iter(world) {
                    let expected = if pulse.note.seconds == onset {
                        destination
                    } else {
                        later_destination
                    };
                    assert!(transform.translation.truncate().abs_diff_eq(expected, 1e-3));
                }
                {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.shapes.bass_spawn_fraction = 0.0;
                    settings.shapes.bass_spawn_circle_enabled = false;
                }
                app.update();
                let flight = app
                    .world()
                    .get::<OutgoingTiming>(triangle)
                    .unwrap()
                    .0
                    .as_ref()
                    .unwrap();
                assert!(flight.origin.abs_diff_eq(destination, 1e-3));
                let direction = (app
                    .world()
                    .get::<Transform>(triangle)
                    .unwrap()
                    .translation
                    .truncate()
                    - destination)
                    .normalize();
                assert!(direction.dot(flight.heading) > 0.9999);
            }
        }
    }

    #[test]
    fn outgoing_triangles_use_independent_growth_and_movement_curves_and_clear_every_viewport_edge()
    {
        let start = 34.0 * 3.0_f32.sqrt();
        for size in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(400.0, 900.0),
            Vec2::splat(200.0),
        ] {
            let mut settings = VisualSettings::default();
            settings.shapes.outgoing_end_stroke_width = 40.0;
            settings.shapes.outgoing_growth_curve = MotionCurve::CircularOut;
            let end = size.length();
            assert_eq!(
                outgoing_length_with(0.0, start, size, &settings.shapes),
                start
            );
            assert_eq!(
                outgoing_length_with(1.0, start, size, &settings.shapes),
                end
            );
            assert_eq!(
                outgoing_length_with(2.0, start, size, &settings.shapes),
                end
            );
            let midpoint = outgoing_length_with(0.5, start, size, &settings.shapes);
            assert!((midpoint - start.lerp(end, 0.8660254)).abs() < 0.001);
            for heading in [
                Vec2::X,
                Vec2::NEG_X,
                Vec2::new(0.8, 0.6),
                Vec2::new(-0.6, -0.8),
            ] {
                for origin in [Vec2::ZERO, size * 0.3, size * -0.35] {
                    assert_eq!(
                        outgoing_position_with(0.0, heading, origin, size, start, &settings),
                        origin
                    );
                    let exit = outgoing_position_with(1.0, heading, origin, size, start, &settings);
                    let midpoint =
                        outgoing_position_with(0.5, heading, origin, size, start, &settings);
                    assert!((midpoint - origin.lerp(exit, 0.8660254)).length() < 0.001);
                    // The entire perpendicular line plane, including its stroke, is
                    // beyond all four viewport corners at the movement deadline.
                    for corner in [
                        size * 0.5,
                        -size * 0.5,
                        Vec2::new(size.x, -size.y) * 0.5,
                        Vec2::new(-size.x, size.y) * 0.5,
                    ] {
                        assert!(
                            (exit - corner).dot(heading)
                                > settings.shapes.outgoing_end_stroke_width * 0.5
                        );
                    }
                }
            }
            settings.shapes.outgoing_growth_curve = MotionCurve::QuadraticIn;
            settings.shapes.outgoing_movement_curve = MotionCurve::Linear;
            let length = outgoing_length_with(0.5, start, size, &settings.shapes);
            let position = outgoing_position_with(0.5, Vec2::X, Vec2::ZERO, size, start, &settings);
            let exit = outgoing_position_with(1.0, Vec2::X, Vec2::ZERO, size, start, &settings);
            assert!((length - start.lerp(end, 0.25)).abs() < 0.001);
            assert!((position - exit * 0.5).length() < 0.001);
            settings.shapes.outgoing_growth_curve = MotionCurve::Linear;
            assert_eq!(
                outgoing_position_with(0.5, Vec2::X, Vec2::ZERO, size, start, &settings),
                position
            );
            let length = outgoing_length_with(0.5, start, size, &settings.shapes);
            assert!((length - start.lerp(end, 0.5)).abs() < 0.001);
            settings.shapes.outgoing_movement_curve = MotionCurve::QuadraticIn;
            assert_eq!(
                outgoing_length_with(0.5, start, size, &settings.shapes),
                length
            );
            assert!(
                (outgoing_position_with(0.5, Vec2::X, Vec2::ZERO, size, start, &settings)
                    - exit * 0.25)
                    .length()
                    < 0.001
            );
        }
    }

    #[test]
    fn triangle_growth_spreads_the_base_and_retracts_the_nose_with_optional_inversion() {
        let radius = 34.0;
        let start = radius * 3.0_f32.sqrt();
        let size = Vec2::new(1000.0, 800.0);
        let mut settings = ShapeSettings {
            outgoing_growth_curve: MotionCurve::Linear,
            ..default()
        };
        let (scale, offset) = outgoing_triangle_geometry(0.0, start, size, &settings);
        assert!((scale.truncate() - Vec2::splat(radius)).length() < 0.0001);
        assert_eq!(offset, 0.0);
        let (middle, offset) = outgoing_triangle_geometry(0.5, start, size, &settings);
        assert!((middle.x - 17.0).abs() < 0.0001);
        assert!((offset - -8.5).abs() < 0.0001);
        assert!(((-0.5 * middle.x + offset) - -17.0).abs() < 0.0001);
        assert!(middle.y > scale.y);
        assert!((middle.x + offset - 8.5).abs() < 0.0001);
        let (flat, offset) = outgoing_triangle_geometry(1.0, start, size, &settings);
        assert!(flat.is_finite());
        assert!((flat.x + offset - -17.0).abs() < 0.002);
        settings.outgoing_nose_past_base = true;
        for (depth, nose) in [(0.5, -42.5), (1.5, -93.5)] {
            settings.outgoing_nose_depth = depth;
            let (inverted, offset) = outgoing_triangle_geometry(1.0, start, size, &settings);
            assert!(inverted.x < 0.0);
            assert!((inverted.x + offset - nose).abs() < 0.0001);
            assert!((-0.5 * inverted.x + offset - -17.0).abs() < 0.0001);
        }
        settings.outgoing_nose_past_base = false;
        settings.outgoing_growth_curve = MotionCurve::QuadraticIn;
        let (slower, _) = outgoing_triangle_geometry(0.5, start, size, &settings);
        assert!((slower.x - 25.5).abs() < 0.0001);
        assert!(slower.y < middle.y);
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
        // Finishing audio preserves each ring's phase, track color and velocity brightness.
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
            // Both melodic and drum notes belong to the same single track.
            let expected = ScenePalette::Aurora.note_color(0.5, velocity).to_linear();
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
    fn bass_and_drums_capture_the_displayed_target_and_keep_their_spawn_centers() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .insert_resource(DancerBeatTarget {
                point: Vec2::new(0.2, -0.25),
                aspect_ratio: 0.8576,
            })
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_bass_rings, animate_bass).chain());
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_circle_enabled = false;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .dancer
            .enabled = false;
        let size = Vec2::new(1000.0, 800.0);
        app.world_mut().spawn((
            Window {
                resolution: (1000, 800).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        let mut playback = MidiPlayback::new(default());
        playback.set_test_position(0.0);
        let song = app.world_mut().spawn(playback).id();
        let origin = app
            .world()
            .resource::<DancerBeatTarget>()
            .position(size, &app.world().resource::<VisualSettings>().dancer)
            * 0.5;
        for (key, channel) in [(36, 0), (42, DRUM_CHANNEL)] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(key, channel)
            });
        }
        app.update();
        let first: Vec<_> = app
            .world_mut()
            .query_filtered::<(Entity, &Transform), With<BassPulse>>()
            .iter(app.world())
            .map(|(entity, transform)| {
                assert_eq!(transform.translation.truncate(), origin);
                (entity, transform.rotation)
            })
            .collect();
        assert_eq!(first.len(), 2);
        app.world_mut().resource_mut::<DancerBeatTarget>().point = Vec2::new(-0.25, 0.1);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_fraction = 0.75;
        let next_origin = app
            .world()
            .resource::<DancerBeatTarget>()
            .position(size, &app.world().resource::<VisualSettings>().dancer)
            * 0.75;
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(38, DRUM_CHANNEL)
        });
        app.update();
        let world = app.world_mut();
        let mut rings = world.query_filtered::<(Entity, &Transform), With<BassPulse>>();
        assert_eq!(rings.iter(world).count(), 3);
        for (entity, transform) in rings.iter(world) {
            if let Some((_, rotation)) = first.iter().find(|(id, _)| *id == entity) {
                assert_eq!(transform.translation.truncate(), origin);
                assert_eq!(transform.rotation, *rotation);
            } else {
                assert_eq!(transform.translation.truncate(), next_origin);
            }
        }
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_fraction = 0.0;
        for (key, channel) in [(36, 0), (42, DRUM_CHANNEL)] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(key, channel)
            });
        }
        app.update();
        let world = app.world_mut();
        let mut rings = world.query_filtered::<&Transform, With<BassPulse>>();
        assert_eq!(
            rings
                .iter(world)
                .filter(|t| t.translation == Vec3::ZERO)
                .count(),
            2
        );
        assert_eq!(
            rings
                .iter(world)
                .filter(|t| t.translation.truncate() == origin)
                .count(),
            2
        );
        assert_eq!(
            rings
                .iter(world)
                .filter(|t| t.translation.truncate() == next_origin)
                .count(),
            1
        );
    }

    #[test]
    fn circle_lock_places_the_origin_on_the_circle_and_toward_the_dancer() {
        let mut settings = VisualSettings::default();
        settings.shapes.bass_spawn_circle_enabled = true;
        settings.shapes.bass_spawn_circle_radius = 150.0;
        for (width, height) in [(1280, 720), (600, 1000)] {
            let window = Window {
                resolution: (width, height).into(),
                ..default()
            };
            for point in [
                Vec2::new(0.2, 0.1),
                Vec2::new(-0.2, 0.1),
                Vec2::new(-0.2, -0.1),
                Vec2::new(0.2, -0.1),
                Vec2::ZERO,
            ] {
                let target = DancerBeatTarget {
                    point,
                    aspect_ratio: 0.8576,
                };
                let endpoint =
                    target.position(Vec2::new(window.width(), window.height()), &settings.dancer);
                for fraction in [0.0, 0.5, 1.0] {
                    settings.shapes.bass_spawn_fraction = fraction;
                    let origin = bass_spawn_origin(Some(&target), Some(&window), &settings);
                    assert!((origin.length() - 150.0).abs() < 1e-3);
                    if endpoint == Vec2::ZERO {
                        assert_eq!(origin, Vec2::X * 150.0);
                    } else {
                        assert!(origin.normalize().perp_dot(endpoint.normalize()).abs() < 1e-6);
                        assert!(origin.dot(endpoint) > 0.0);
                    }
                }
            }
        }
        let target = DancerBeatTarget {
            point: Vec2::X,
            aspect_ratio: 1.0,
        };
        for (radius, expected) in [
            (0.0, 0.0),
            (-1.0, 0.0),
            (3000.0, 2048.0),
            (f32::NAN, ShapeSettings::default().bass_spawn_circle_radius),
            (
                f32::INFINITY,
                ShapeSettings::default().bass_spawn_circle_radius,
            ),
        ] {
            settings.shapes.bass_spawn_circle_radius = radius;
            assert_eq!(
                bass_spawn_origin(Some(&target), Some(&Window::default()), &settings),
                Vec2::X * expected
            );
        }
    }

    #[test]
    fn spawn_guide_distance_and_visibility_apply_live_while_the_dancer_is_hidden() {
        use crate::note_outline::{OutlineCache, OutlineMaterial};

        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<ColorMaterial>>()
            .init_resource::<Assets<OutlineMaterial>>()
            .init_resource::<OutlineCache>()
            .insert_resource(DancerBeatTarget {
                point: Vec2::new(0.25, -0.2),
                aspect_ratio: 0.8576,
            });
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_circle_enabled = false;
        let window = Window::default();
        let target_position = app.world().resource::<DancerBeatTarget>().position(
            Vec2::new(window.width(), window.height()),
            &app.world().resource::<VisualSettings>().dancer,
        );
        let window_entity = app.world_mut().spawn((window, PrimaryWindow)).id();
        app.world_mut()
            .run_system_once(spawn_bass_spawn_guide)
            .unwrap();
        app.world_mut().run_system_once(sync_meshes).unwrap();
        let world = app.world_mut();
        let mut guides = world.query::<(Entity, &BassSpawnGuide)>();
        let mut find = |kind| {
            guides
                .iter(world)
                .find(|(_, guide)| **guide == kind)
                .unwrap()
                .0
        };
        let (dot, line, circle) = (
            find(BassSpawnGuide::Point),
            find(BassSpawnGuide::Line),
            find(BassSpawnGuide::Circle),
        );
        let circle_mesh = world.get::<Mesh2d>(circle).unwrap().0.clone();
        let circle_outline = world.get::<NoteOutline>(circle).unwrap();
        assert_eq!(circle_outline.shape, OutlineShape::SpawnCircle);
        assert_eq!(circle_outline.resolution, 512);
        assert_eq!(circle_outline.width, 2.0);
        assert_eq!(circle_outline.color, Color::srgb(1.0, 0.0, 0.0).to_linear());
        assert!(
            world
                .get::<MeshMaterial2d<OutlineMaterial>>(circle)
                .is_some()
        );
        assert!(
            !world
                .resource::<Assets<Mesh>>()
                .get(&circle_mesh)
                .unwrap()
                .indices()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            app.world()
                .resource::<VisualSettings>()
                .shapes
                .bass_spawn_fraction,
            0.5
        );
        assert!(
            !app.world()
                .resource::<VisualSettings>()
                .shapes
                .show_bass_spawn_point
        );
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        assert_eq!(
            *app.world().get::<Visibility>(dot).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(line).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(circle).unwrap(),
            Visibility::Hidden
        );
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.dancer.enabled = false;
            settings.shapes.show_bass_spawn_point = true;
        }
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        assert_eq!(
            *app.world().get::<Visibility>(dot).unwrap(),
            Visibility::Visible
        );
        assert_ne!(
            app.world()
                .get::<Transform>(dot)
                .unwrap()
                .translation
                .truncate(),
            Vec2::ZERO
        );
        for (fraction, expected) in [
            (0.0, 0.0),
            (0.25, 0.25),
            (0.5, 0.5),
            (0.75, 0.75),
            (1.0, 1.0),
            (-1.0, 0.0),
            (2.0, 1.0),
            (f32::NAN, 0.5),
            (f32::INFINITY, 0.5),
        ] {
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .shapes
                .bass_spawn_fraction = fraction;
            app.world_mut()
                .run_system_once(update_bass_spawn_guide)
                .unwrap();
            assert!(
                app.world()
                    .get::<Transform>(dot)
                    .unwrap()
                    .translation
                    .truncate()
                    .abs_diff_eq(target_position * expected, 1e-4)
            );
            let transform = app.world().get::<Transform>(line).unwrap();
            assert!(
                transform
                    .transform_point(Vec3::new(-0.5, 0.0, 0.0))
                    .truncate()
                    .abs_diff_eq(Vec2::ZERO, 1e-4)
            );
            assert!(
                transform
                    .transform_point(Vec3::new(0.5, 0.0, 0.0))
                    .truncate()
                    .abs_diff_eq(target_position, 1e-4)
            );
            assert_eq!(transform.scale.y, 2.0);
            assert_eq!(
                *app.world().get::<Visibility>(line).unwrap(),
                Visibility::Visible
            );
        }
        assert_eq!(
            *app.world().get::<Visibility>(dot).unwrap(),
            Visibility::Visible
        );
        for radius in [400.0, 60.0] {
            {
                let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                settings.shapes.bass_spawn_circle_enabled = true;
                settings.shapes.bass_spawn_circle_radius = radius;
                settings.shapes.bass_spawn_fraction = 0.0;
            }
            app.world_mut()
                .run_system_once(update_bass_spawn_guide)
                .unwrap();
            let position = app
                .world()
                .get::<Transform>(dot)
                .unwrap()
                .translation
                .truncate();
            assert!((position.length() - radius).abs() < 1e-3);
            let transform = app.world().get::<Transform>(line).unwrap();
            let endpoint = transform
                .transform_point(Vec3::new(0.5, 0.0, 0.0))
                .truncate();
            assert!(endpoint.abs_diff_eq(
                target_position.normalize() * target_position.length().max(radius),
                1e-4
            ));
            assert!(position.normalize().perp_dot(endpoint.normalize()).abs() < 1e-6);
            assert_eq!(
                *app.world().get::<Visibility>(circle).unwrap(),
                Visibility::Visible
            );
            let transform = app.world().get::<Transform>(circle).unwrap();
            assert_eq!(transform.translation.truncate(), Vec2::ZERO);
            assert_eq!(transform.scale, Vec3::new(radius, radius, 1.0));
            app.world_mut().run_system_once(sync_meshes).unwrap();
            assert_eq!(app.world().get::<Mesh2d>(circle).unwrap().0, circle_mesh);
        }
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_circle_radius = 0.0;
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        assert_eq!(
            *app.world().get::<Visibility>(circle).unwrap(),
            Visibility::Hidden
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_circle_radius = 100.0;
        app.world_mut()
            .entity_mut(window_entity)
            .remove::<PrimaryWindow>();
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        for guide in [dot, line, circle] {
            assert_eq!(
                *app.world().get::<Visibility>(guide).unwrap(),
                Visibility::Hidden
            );
        }
        app.world_mut()
            .entity_mut(window_entity)
            .insert(PrimaryWindow);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .bass_spawn_circle_enabled = false;
        app.world_mut().resource_mut::<DancerBeatTarget>().point = Vec2::ZERO;
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        assert_eq!(
            *app.world().get::<Visibility>(line).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(dot).unwrap(),
            Visibility::Visible
        );
        assert_eq!(
            *app.world().get::<Visibility>(circle).unwrap(),
            Visibility::Hidden
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .shapes
            .show_bass_spawn_point = false;
        app.world_mut()
            .run_system_once(update_bass_spawn_guide)
            .unwrap();
        assert_eq!(
            *app.world().get::<Visibility>(dot).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(line).unwrap(),
            Visibility::Hidden
        );
    }

    #[test]
    fn off_center_bass_and_drums_keep_the_centered_expansion_taper_and_lifetime() {
        for size in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(720.0, 1280.0),
            Vec2::splat(200.0),
        ] {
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
            let mut rings = Vec::new();
            for origin in [
                Vec2::ZERO,
                Vec2::new(size.x * 0.5 - 2.0, 0.0),
                Vec2::new(2.0 - size.x * 0.5, 0.0),
                Vec2::new(0.0, size.y * 0.5 - 2.0),
                Vec2::new(0.0, 2.0 - size.y * 0.5),
            ] {
                for shape in [BassShape::Circle, BassShape::Polygon(4)] {
                    let entity = app
                        .world_mut()
                        .spawn((
                            BassPulse {
                                note: note(
                                    36,
                                    if shape == BassShape::Circle {
                                        0
                                    } else {
                                        DRUM_CHANNEL
                                    },
                                ),
                                clock: 0.0,
                            },
                            BassGeometry { shape, ..default() },
                            Transform::from_translation(origin.extend(0.0)),
                        ))
                        .id();
                    rings.push((entity, origin));
                }
            }
            let reference = rings[0].0;
            let mut last_radius = 0.0;
            for step in 0..=160 {
                for &(entity, _) in &rings {
                    if let Some(mut pulse) = app.world_mut().get_mut::<BassPulse>(entity) {
                        pulse.clock = BASS_EXPANSION_BEATS * 0.5 * f64::from(step) / 160.0;
                    }
                }
                app.world_mut().run_system_once(animate_bass).unwrap();
                let expected = app
                    .world()
                    .get::<Transform>(reference)
                    .copied()
                    .zip(app.world().get::<NoteOutline>(reference).cloned());
                for &(entity, origin) in &rings {
                    assert_eq!(
                        app.world().get_entity(entity).is_ok(),
                        expected.is_some(),
                        "ring at {origin:?} retired earlier than the centered ring in {size:?}"
                    );
                    if let Some((transform, outline)) = &expected {
                        let actual = app.world().get::<Transform>(entity).unwrap();
                        let actual_outline = app.world().get::<NoteOutline>(entity).unwrap();
                        assert_eq!(actual.translation.truncate(), origin);
                        assert_eq!(actual.scale, transform.scale);
                        assert_eq!(actual_outline.width, outline.width);
                        assert_eq!(actual_outline.color.alpha, outline.color.alpha);
                        // These origins are only 2px from an edge; their strokes
                        // must stay alive while expanding well beyond that edge.
                        assert!(actual_outline.color.alpha > 0.0);
                    }
                }
                if let Some((transform, _)) = expected {
                    last_radius = transform.scale.x;
                } else {
                    break;
                }
            }
            assert!(app.world().get_entity(reference).is_err());
            assert!(last_radius >= (size.min_element() * 0.5).max(300.0) * 0.98);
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
    fn a_final_outgoing_finishes_after_audio_ends_and_then_despawns() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>();
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let burst = app
            .world_mut()
            .spawn(NoteGeometry {
                note: note(60, 0),
                from_right: false,
                edge_percentile: 0.5,
                color: ScenePalette::Neon.note_color(0.5, 100),
                phase: GeometryPhase::Outgoing,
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
            .advance_by(Duration::from_secs_f64(OUTGOING_DURATION_BEATS * 0.5));
        app.world_mut().run_system_once(animate_geometry).unwrap();
        assert!(app.world().get_entity(burst).is_err());
    }
}
