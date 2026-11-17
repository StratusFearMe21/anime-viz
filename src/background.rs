//! Twelve pitch-class strips reacting to the marked loudest stems, before scene bloom.

use bevy::{
    asset::embedded_asset,
    camera::visibility::RenderLayers,
    prelude::*,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
    sprite_render::{AlphaMode2d, Material2d, Material2dPlugin},
    window::PrimaryWindow,
};
use palette::{FromColor, Okhsl, Srgb};

use crate::{
    midi::{DRUM_CHANNEL, NoteKind},
    midi_playback::{
        MidiNoteEvent, MidiPlayback, MidiPlaybackSystems, MidiSeekEvent, VisualBeatClock,
    },
    player::{MusicPlayer, PlaybackTime},
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::{BackgroundSettings, LayoutMode, VisualSettings},
};

pub struct PitchBackgroundPlugin;

impl Plugin for PitchBackgroundPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "background_laser.wgsl");
        app.add_plugins(Material2dPlugin::<LaserMaterial>::default())
            .init_resource::<VisualSettings>()
            .init_resource::<PitchFlashes>()
            .init_resource::<ScenePalette>()
            .add_systems(Startup, (setup_background, setup_lasers))
            .add_systems(
                Update,
                (
                    reset_on_seek,
                    update_flashes,
                    draw_background,
                    spawn_lasers,
                    animate_lasers,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}

const PITCH_CLASSES: usize = 12;

fn reset_on_seek(
    mut seeks: MessageReader<MidiSeekEvent>,
    player: Res<MusicPlayer>,
    mut flashes: ResMut<PitchFlashes>,
    lasers: Query<Entity, With<PitchLaser>>,
    mut commands: Commands,
) {
    let mut sought = false;
    for seek in seeks.read() {
        sought |= Some(seek.song) == player.song_entity();
    }
    if sought {
        flashes.hits.fill(None);
        for entity in &lasers {
            commands.entity(entity).try_despawn();
        }
    }
}
#[cfg(test)]
const ATTACK_SECONDS: f64 = 0.02;
/// Starting OKHSL lightness at middle C, before octave scaling and scene bloom.
const SEGMENT_LIGHTNESS_BASELINE: f32 = 0.4;
/// Added OKHSL lightness above the triggering note's octave-dependent peak.
#[cfg(test)]
const SEGMENT_LASER_LIGHTNESS_BOOST: f32 = 0.2;
/// MIDI notes must be strictly longer than this duration to spawn a laser.
#[cfg(test)]
const SEGMENT_LASER_MIN_NOTE_SECONDS: f64 = 0.1;
/// Fraction/multiple of the MIDI note's duration used for travel to the screen edge.
#[cfg(test)]
const SEGMENT_LASER_DURATION_SCALE: f64 = 1.0;
/// Maximum bolt length in logical pixels, independent of the viewport size.
#[cfg(test)]
const SEGMENT_LASER_LENGTH: f32 = 75.0;
/// Bolt thickness in logical pixels, independent of the viewport size.
#[cfg(test)]
const SEGMENT_LASER_WIDTH: f32 = 10.0;

/// Pitch order follows the longer viewport axis, retaining landscape at a tie.
#[derive(Clone, Copy)]
struct PitchLayout {
    portrait: bool,
    along: f32,
    across: f32,
}

impl PitchLayout {
    fn with_settings(size: Vec2, settings: &BackgroundSettings) -> Self {
        let portrait = match settings.layout {
            LayoutMode::Automatic => size.y > size.x * settings.portrait_ratio,
            LayoutMode::Portrait => true,
            LayoutMode::Landscape => false,
        };
        let (along, across) = if portrait {
            (size.y, size.x)
        } else {
            (size.x, size.y)
        };
        Self {
            portrait,
            along,
            across,
        }
    }

    fn point(self, along: f32, across: f32) -> Vec2 {
        if self.portrait {
            Vec2::new(across, along)
        } else {
            Vec2::new(along, across)
        }
    }

    fn strip_size(self) -> Vec2 {
        self.point(self.along / PITCH_CLASSES as f32, self.across)
    }

    fn strip_center(self, pitch: usize) -> Vec2 {
        self.point(
            ((pitch as f32 + 0.5) / PITCH_CLASSES as f32 - 0.5) * self.along,
            0.0,
        )
    }
}

/// Increasing pitch is right in landscape and up in portrait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaserDirection {
    Decreasing,
    Increasing,
}

impl LaserDirection {
    fn sign(self) -> f32 {
        match self {
            Self::Decreasing => -1.0,
            Self::Increasing => 1.0,
        }
    }
}

#[derive(Resource)]
struct LaserMesh(Handle<Mesh>);

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
struct LaserMaterial {
    #[uniform(0)]
    color: LinearRgba,
    /// Bolt length and thickness in logical pixels; z/w are reserved.
    #[uniform(0)]
    geometry: Vec4,
}

impl Material2d for LaserMaterial {
    fn fragment_shader() -> ShaderRef {
        "embedded://oscili_bevy/background_laser.wgsl".into()
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

#[derive(Component)]
struct PitchLaser {
    pitch: usize,
    song: Entity,
    onset: f64,
    clock: f64,
    duration_seconds: f64,
    peak_lightness: f32,
    direction: LaserDirection,
    /// Relative position across the source strip, sampled once at spawn.
    cross_fraction: f32,
}

impl PitchLaser {
    #[cfg(test)]
    fn new(note: &MidiNoteEvent, playback: &MidiPlayback) -> Option<Self> {
        Self::with_settings(note, playback, &VisualSettings::default())
    }

    fn with_settings(
        note: &MidiNoteEvent,
        playback: &MidiPlayback,
        settings: &VisualSettings,
    ) -> Option<Self> {
        let end_seconds = note.end_seconds?;
        let duration_seconds = (end_seconds - note.seconds) * settings.lasers.duration_scale;
        let clock = playback.position_seconds().unwrap_or(note.seconds);
        if !duration_seconds.is_finite()
            || duration_seconds <= 0.0
            // Use the original MIDI interval, independently of the travel scale.
            || end_seconds <= note.seconds + settings.lasers.min_note_seconds
            || clock < note.seconds
            || clock >= note.seconds + duration_seconds
        {
            return None;
        }
        let pitch = usize::from(note.key % PITCH_CLASSES as u8);
        Some(Self {
            pitch,
            song: note.song,
            onset: note.seconds,
            clock,
            duration_seconds,
            peak_lightness: octave_lightness(note.key),
            direction: if pitch < usize::from(settings.lasers.direction_split) {
                LaserDirection::Increasing
            } else {
                LaserDirection::Decreasing
            },
            cross_fraction: rand::random::<f32>(),
        })
    }

    fn progress(&self) -> f32 {
        ((self.clock - self.onset) / self.duration_seconds) as f32
    }

    fn advance(&mut self, playback: Option<&MidiPlayback>, delta: f64) {
        advance_clock(&mut self.clock, playback, delta);
    }

    fn origin_along(&self, width: f32) -> f32 {
        ((self.pitch as f32 + 0.5) / PITCH_CLASSES as f32 - 0.5) * width
    }

    fn head_along(&self, width: f32) -> f32 {
        let start = self.origin_along(width);
        let edge = self.direction.sign() * width * 0.5;
        start + (edge - start) * self.progress().clamp(0.0, 1.0)
    }

    fn dimensions_with(&self, size: Vec2, settings: &VisualSettings) -> Vec2 {
        let layout = PitchLayout::with_settings(size, &settings.background);
        // Grow out of the source, then keep the original fixed bolt dimensions.
        let length = (self.head_along(layout.along) - self.origin_along(layout.along))
            .abs()
            .clamp(0.001, settings.lasers.length);
        Vec2::new(length, settings.lasers.width)
    }

    #[cfg(test)]
    fn transform(&self, size: Vec2) -> Transform {
        self.transform_with(size, &VisualSettings::default())
    }

    fn transform_with(&self, size: Vec2, settings: &VisualSettings) -> Transform {
        let layout = PitchLayout::with_settings(size, &settings.background);
        let dimensions = self.dimensions_with(size, settings);
        let center = layout.point(
            self.head_along(layout.along) - self.direction.sign() * dimensions.x * 0.5,
            (self.cross_fraction - 0.5) * (layout.across - dimensions.y).max(0.0),
        );
        let heading = layout.point(self.direction.sign(), 0.0);
        Transform {
            translation: center.extend(1.0),
            rotation: Quat::from_rotation_z(heading.to_angle()),
            scale: dimensions.extend(1.0),
        }
    }

    #[cfg(test)]
    fn material(&self, size: Vec2, palette: ScenePalette) -> LaserMaterial {
        self.material_with(size, palette, &VisualSettings::default())
    }

    fn material_with(
        &self,
        size: Vec2,
        palette: ScenePalette,
        settings: &VisualSettings,
    ) -> LaserMaterial {
        let dimensions = self.dimensions_with(size, settings);
        LaserMaterial {
            color: segment_color_with(
                restyle_lightness(self.peak_lightness, &settings.background)
                    + settings.lasers.lightness_boost,
                palette,
                settings,
            )
            .to_linear(),
            geometry: Vec4::new(
                dimensions.x,
                dimensions.y,
                settings.lasers.tail_fraction,
                settings.lasers.edge_softness,
            ),
        }
    }
}

#[derive(Component)]
struct BackgroundStrip(usize);

#[derive(Clone)]
struct PitchFlash {
    song: Entity,
    onset: f64,
    clock: f64,
    beat_clock: VisualBeatClock,
    lifetime_beats: f64,
    attack_seconds: f64,
    attack_beats: f64,
    initial_lightness: f32,
    peak_lightness: f32,
}

impl PitchFlash {
    fn expired_at(&self, clock: f64) -> bool {
        self.beat_clock.elapsed_beats(self.onset, clock) >= self.lifetime_beats
    }

    #[cfg(test)]
    fn lightness_at(&self, clock: f64) -> f32 {
        self.lightness_with_peak(clock, self.peak_lightness)
    }

    fn lightness_with_peak(&self, clock: f64, peak: f32) -> f32 {
        let age_seconds = clock - self.onset;
        let age_beats = self.beat_clock.elapsed_beats(self.onset, clock);
        if age_seconds < 0.0 || age_beats >= self.lifetime_beats {
            return 0.0;
        }
        if age_seconds < self.attack_seconds {
            self.initial_lightness
                + (peak - self.initial_lightness) * smoothstep(age_seconds / self.attack_seconds)
        } else {
            peak * (1.0
                - smoothstep(
                    (age_beats - self.attack_beats) / (self.lifetime_beats - self.attack_beats),
                ))
        }
    }

    fn lightness_with(&self, clock: f64, settings: &BackgroundSettings) -> f32 {
        self.lightness_with_peak(clock, restyle_lightness(self.peak_lightness, settings))
    }

    fn advance(&mut self, playback: Option<&MidiPlayback>, delta: f64) {
        advance_clock(&mut self.clock, playback, delta);
    }
}

fn advance_clock(clock: &mut f64, playback: Option<&MidiPlayback>, delta: f64) {
    if let Some(playback) = playback {
        if let Some(position) = playback.position_seconds() {
            *clock = position;
        }
    } else {
        // Let the final flash/laser finish after the audio entity is removed.
        *clock += delta;
    }
}

fn smoothstep(value: f64) -> f32 {
    let value = value.clamp(0.0, 1.0) as f32;
    value * value * (3.0 - 2.0 * value)
}

/// Scale by octave relative to middle C (MIDI 60), whose one-based octave is 6.
/// All twelve notes within an octave share a peak, including partial end octaves.
fn octave_lightness(key: u8) -> f32 {
    (SEGMENT_LIGHTNESS_BASELINE * f32::from(key / 12 + 1) / 6.0).clamp(0.0, 1.0)
}

fn restyle_lightness(peak: f32, settings: &BackgroundSettings) -> f32 {
    (peak * settings.lightness_baseline / SEGMENT_LIGHTNESS_BASELINE * 6.0
        / settings.reference_octave)
        .clamp(0.0, 1.0)
}

#[cfg(test)]
fn segment_color(lightness: f32, palette: ScenePalette) -> Color {
    segment_color_with(lightness, palette, &VisualSettings::default())
}
fn segment_color_with(lightness: f32, palette: ScenePalette, settings: &VisualSettings) -> Color {
    if lightness <= 0.0 {
        return Color::BLACK;
    }
    let mut color: Okhsl<f32> = Okhsl::from_color(palette.primary_with(&settings.palettes));
    color.lightness = lightness.clamp(0.0, 1.0);
    let rgb: Srgb<f32> = Srgb::from_color(color);
    Color::srgb(rgb.red, rgb.green, rgb.blue)
}

fn strip_color(lightness: f32, palette: ScenePalette, settings: &VisualSettings) -> Color {
    let flash = segment_color_with(lightness, palette, settings);
    let [r, g, b] = settings.rendering.background_color;
    if [r, g, b] == [0, 0, 0] {
        return flash;
    }
    let base = Color::srgb_u8(r, g, b).to_linear();
    let hit = flash.to_linear();
    Color::linear_rgb(
        base.red + hit.red,
        base.green + hit.green,
        base.blue + hit.blue,
    )
}

#[derive(Resource, Default)]
struct PitchFlashes {
    song: Option<Entity>,
    hits: [Option<PitchFlash>; PITCH_CLASSES],
}

impl PitchFlashes {
    fn sync_song(&mut self, song: Option<Entity>) {
        if let Some(song) = song
            && self.song != Some(song)
        {
            self.song = Some(song);
            self.hits.fill(None);
        }
    }

    fn accepts_note(&self, note: &MidiNoteEvent, playback: &MidiPlayback) -> bool {
        self.song == Some(note.song)
            && note.kind == NoteKind::On
            && note.channel != DRUM_CHANNEL
            && playback.is_loudest_at(note.track, note.seconds)
    }

    #[cfg(test)]
    fn trigger(&mut self, note: &MidiNoteEvent, playback: &MidiPlayback) {
        self.trigger_with(note, playback, &BackgroundSettings::default());
    }
    fn trigger_with(
        &mut self,
        note: &MidiNoteEvent,
        playback: &MidiPlayback,
        settings: &BackgroundSettings,
    ) {
        if !self.accepts_note(note, playback) {
            return;
        }
        let beat_clock = playback.visual_beat_clock();
        let duration_seconds = beat_clock.seconds_for_beats(note.seconds, settings.lifetime_beats);
        let clock = playback.position_seconds().unwrap_or(note.seconds);
        if !duration_seconds.is_finite()
            || duration_seconds <= 0.0
            || clock < note.seconds
            || beat_clock.elapsed_beats(note.seconds, clock) >= settings.lifetime_beats
        {
            return;
        }
        let pitch = usize::from(note.key % PITCH_CLASSES as u8);
        let peak_lightness = octave_lightness(note.key);
        if let Some(hit) = &mut self.hits[pitch]
            && hit.onset == note.seconds
        {
            // Chord order must not let a lower octave dim a simultaneous high one.
            hit.peak_lightness = hit.peak_lightness.max(peak_lightness);
            return;
        }
        let initial_lightness = self.hits[pitch]
            .as_ref()
            .map_or(0.0, |hit| hit.lightness_with(note.seconds, settings));
        // Keep the attack short in seconds; the remaining fade follows musical beats.
        let attack_seconds = settings
            .attack_seconds
            .min(beat_clock.seconds_for_beats(note.seconds, settings.attack_fraction))
            .min(duration_seconds * 0.99);
        let attack_beats = beat_clock.elapsed_beats(note.seconds, note.seconds + attack_seconds);
        self.hits[pitch] = Some(PitchFlash {
            song: note.song,
            onset: note.seconds,
            clock,
            beat_clock,
            lifetime_beats: settings.lifetime_beats,
            attack_seconds,
            attack_beats,
            initial_lightness,
            peak_lightness,
        });
    }
}

fn setup_background(mut commands: Commands) {
    for pitch in 0..PITCH_CLASSES {
        commands.spawn((
            Name::new(format!("Background pitch class {pitch}")),
            BackgroundStrip(pitch),
            Sprite::from_color(Color::BLACK, Vec2::ONE),
            RenderLayers::layer(2),
        ));
    }
}

fn setup_lasers(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>) {
    commands.insert_resource(LaserMesh(meshes.add(Rectangle::new(1.0, 1.0))));
}

fn spawn_lasers(
    mut commands: Commands,
    mut notes: MessageReader<MidiNoteEvent>,
    playbacks: Query<&MidiPlayback>,
    flashes: Res<PitchFlashes>,
    scene: (Res<LaserMesh>, Option<Res<VisualSettings>>),
    mut materials: ResMut<Assets<LaserMaterial>>,
) {
    let (mesh, settings) = scene;
    let settings = settings.as_deref().cloned().unwrap_or_default();
    if !settings.lasers.enabled {
        notes.clear();
        return;
    }
    for note in notes.read() {
        let Ok(playback) = playbacks.get(note.song) else {
            continue;
        };
        if !flashes.accepts_note(note, playback) {
            continue;
        }
        let Some(laser) = PitchLaser::with_settings(note, playback, &settings) else {
            continue;
        };
        // Every onset owns its material and clock, even simultaneous/unison notes.
        commands.spawn((
            Name::new(format!(
                "Segment laser: MIDI {} at {:.3}s",
                note.key, note.seconds
            )),
            laser,
            Mesh2d(mesh.0.clone()),
            MeshMaterial2d(materials.add(LaserMaterial {
                color: LinearRgba::NONE,
                geometry: Vec4::ZERO,
            })),
            RenderLayers::layer(2),
        ));
    }
}

fn animate_lasers(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    playbacks: Query<&MidiPlayback>,
    time: PlaybackTime,
    scene: (
        Res<PitchFlashes>,
        Res<ScenePalette>,
        Option<Res<VisualSettings>>,
    ),
    mut lasers: Query<(
        Entity,
        &mut PitchLaser,
        &MeshMaterial2d<LaserMaterial>,
        &mut Transform,
    )>,
    mut materials: ResMut<Assets<LaserMaterial>>,
) {
    let (flashes, palette, settings) = scene;
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let size = windows
        .single()
        .ok()
        .map(|window| Vec2::new(window.width(), window.height()));
    for (entity, mut laser, material, mut transform) in &mut lasers {
        if !settings.lasers.enabled || flashes.song != Some(laser.song) {
            commands.entity(entity).try_despawn();
            continue;
        }
        let playback = playbacks.get(laser.song).ok();
        laser.advance(playback, time.delta_seconds());
        if laser.progress() >= 1.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        let Some(size) = size else {
            continue;
        };
        laser.direction = if laser.pitch < usize::from(settings.lasers.direction_split) {
            LaserDirection::Increasing
        } else {
            LaserDirection::Decreasing
        };
        *transform = laser.transform_with(size, &settings);
        if let Some(mut material) = materials.get_mut(&material.0) {
            let next = laser.material_with(size, *palette, &settings);
            if material.color != next.color || material.geometry != next.geometry {
                *material = next;
            }
        }
    }
}

fn update_flashes(
    player: Res<MusicPlayer>,
    playbacks: Query<&MidiPlayback>,
    mut notes: MessageReader<MidiNoteEvent>,
    time: PlaybackTime,
    mut flashes: ResMut<PitchFlashes>,
    settings: Option<Res<VisualSettings>>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    flashes.sync_song(player.song_entity());
    for slot in &mut flashes.hits {
        if let Some(hit) = slot {
            hit.advance(playbacks.get(hit.song).ok(), time.delta_seconds());
            if hit.expired_at(hit.clock) {
                *slot = None;
            }
        }
    }
    for note in notes.read() {
        if let Ok(playback) = playbacks.get(note.song) {
            flashes.trigger_with(note, playback, &settings.background);
        }
    }
}

fn draw_background(
    windows: Query<&Window, With<PrimaryWindow>>,
    flashes: Res<PitchFlashes>,
    palette: Res<ScenePalette>,
    settings: Option<Res<VisualSettings>>,
    mut strips: Query<(
        &BackgroundStrip,
        &mut Sprite,
        &mut Transform,
        &mut Visibility,
    )>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let layout = PitchLayout::with_settings(
        Vec2::new(window.width(), window.height()),
        &settings.background,
    );
    for (strip, mut sprite, mut transform, mut visibility) in &mut strips {
        visibility.set_if_neq(if settings.background.enabled {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
        let lightness = flashes.hits[strip.0].as_ref().map_or(0.0, |hit| {
            hit.lightness_with(hit.clock, &settings.background)
        });
        let color = strip_color(lightness, *palette, &settings);
        let size = Some(layout.strip_size());
        if sprite.color != color || sprite.custom_size != size {
            sprite.color = color;
            sprite.custom_size = size;
        }
        let translation = layout.strip_center(strip.0).extend(0.0);
        if transform.translation != translation {
            transform.translation = translation;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::{LoudestTracks, MidiSequence};
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn disabling_lasers_clears_active_bolts_and_does_not_replay_disabled_notes() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<LaserMaterial>>()
            .init_resource::<ScenePalette>()
            .init_resource::<Time<Real>>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_lasers, animate_lasers).chain());
        let song = app.world_mut().spawn(playback()).id();
        app.insert_resource(PitchFlashes {
            song: Some(song),
            ..default()
        });
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        app.world_mut().run_system_once(setup_lasers).unwrap();
        let hit = MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        };
        let count = |app: &mut App| {
            app.world_mut()
                .query_filtered::<Entity, With<PitchLaser>>()
                .iter(app.world())
                .count()
        };

        app.world_mut().write_message(hit);
        app.update();
        assert_eq!(count(&mut app), 1);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .lasers
            .enabled = false;
        app.world_mut().write_message(hit);
        app.update();
        assert_eq!(count(&mut app), 0);

        app.world_mut()
            .resource_mut::<VisualSettings>()
            .lasers
            .enabled = true;
        // Keep buffered messages alive so re-enabling cannot hide a stale-reader bug.
        app.world_mut().run_schedule(Update);
        assert_eq!(count(&mut app), 0);
        app.world_mut().write_message(hit);
        app.update();
        assert_eq!(count(&mut app), 1);
    }

    #[test]
    fn settings_resize_active_lasers_without_changing_their_travel_deadline() {
        use crate::settings::VisualSettings;
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<LaserMaterial>>()
            .init_resource::<ScenePalette>()
            .init_resource::<Time<Real>>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_lasers, animate_lasers).chain());
        let song = app.world_mut().spawn(playback()).id();
        app.insert_resource(PitchFlashes {
            song: Some(song),
            ..default()
        });
        app.world_mut().spawn((
            Window {
                resolution: (1200, 600).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        app.world_mut().run_system_once(setup_lasers).unwrap();
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        });
        app.update();
        let entity = app
            .world_mut()
            .query_filtered::<Entity, With<PitchLaser>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<PitchLaser>(entity).unwrap().clock = 0.25;
        app.update();
        assert_eq!(
            app.world()
                .get::<Transform>(entity)
                .unwrap()
                .scale
                .truncate(),
            Vec2::new(75.0, 10.0)
        );
        let cross = app
            .world()
            .get::<PitchLaser>(entity)
            .unwrap()
            .cross_fraction;
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.lasers.length = 120.0;
            settings.lasers.width = 18.0;
            settings.lasers.duration_scale = 9.0;
            settings.lasers.tail_fraction = 0.6;
        }
        app.update();
        let laser = app.world().get::<PitchLaser>(entity).unwrap();
        assert_eq!(laser.duration_seconds, 0.5);
        assert_eq!(laser.clock, 0.25);
        assert_eq!(laser.cross_fraction, cross);
        assert_eq!(
            app.world()
                .get::<Transform>(entity)
                .unwrap()
                .scale
                .truncate(),
            Vec2::new(120.0, 18.0)
        );
        let material = &app
            .world()
            .get::<MeshMaterial2d<LaserMaterial>>(entity)
            .unwrap()
            .0;
        assert_eq!(
            app.world()
                .resource::<Assets<LaserMaterial>>()
                .get(material)
                .unwrap()
                .geometry
                .z,
            0.6
        );
        let original_color = app
            .world()
            .resource::<Assets<LaserMaterial>>()
            .get(material)
            .unwrap()
            .color;
        let handle = material.clone();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .rendering
            .background_color = [255, 0, 0];
        app.update();
        assert_eq!(
            app.world()
                .resource::<Assets<LaserMaterial>>()
                .get(&handle)
                .unwrap()
                .color,
            original_color
        );
    }

    #[test]
    fn background_settings_restyle_frozen_flashes_and_preserve_their_envelope() {
        use crate::settings::{LayoutMode, VisualSettings};
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>();
        app.world_mut().spawn((
            Window {
                resolution: (1200, 600).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        let mut hits = flashes();
        hits.trigger(&note(0.0, 60, 2), &playback());
        hits.hits[0].as_mut().unwrap().clock = 0.25;
        app.insert_resource(hits);
        app.world_mut().run_system_once(setup_background).unwrap();
        app.world_mut().run_system_once(draw_background).unwrap();
        let strip = app
            .world_mut()
            .query::<(Entity, &BackgroundStrip)>()
            .iter(app.world())
            .find(|(_, strip)| strip.0 == 0)
            .unwrap()
            .0;
        let before = app.world().get::<Sprite>(strip).unwrap().color;
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.background.lightness_baseline = 0.8;
            settings.background.lifetime_beats = 4.0;
            settings.background.attack_seconds = 0.2;
            settings.background.layout = LayoutMode::Portrait;
        }
        app.world_mut().run_system_once(draw_background).unwrap();
        assert_ne!(app.world().get::<Sprite>(strip).unwrap().color, before);
        assert_eq!(
            app.world().get::<Sprite>(strip).unwrap().custom_size,
            Some(Vec2::new(1200.0, 50.0))
        );
        let hit = app.world().resource::<PitchFlashes>().hits[0]
            .as_ref()
            .unwrap();
        assert_eq!(hit.lifetime_beats, 1.0);
        assert_eq!(hit.lightness_at(0.5), 0.0);
    }

    fn playback() -> MidiPlayback {
        playback_with_tempos(&[])
    }

    fn playback_with_tempos(changes: &[(f64, f64)]) -> MidiPlayback {
        MidiPlayback::new(MidiSequence {
            loudest: vec![
                LoudestTracks {
                    seconds: 0.0,
                    tracks: vec![2, 4],
                },
                LoudestTracks {
                    seconds: 0.5,
                    tracks: vec![3, 4],
                },
            ],
            ..MidiSequence::with_test_tempos(changes)
        })
    }

    fn note(seconds: f64, key: u8, track: usize) -> MidiNoteEvent {
        MidiNoteEvent {
            song: Entity::from_raw_u32(1).unwrap(),
            seconds,
            approach_seconds: seconds - 0.5,
            end_seconds: Some(seconds + 0.5),
            track,
            channel: 1,
            key,
            velocity: 100,
            kind: NoteKind::On,
        }
    }

    fn flashes() -> PitchFlashes {
        PitchFlashes {
            song: Some(note(0.0, 60, 2).song),
            ..default()
        }
    }

    #[test]
    fn only_note_ons_from_the_marked_melodic_tracks_trigger_at_their_own_onset() {
        let playback = playback();
        let mut flashes = flashes();
        // Historical membership matters even if these arrive in one slow frame.
        flashes.trigger(&note(0.0, 60, 2), &playback);
        flashes.trigger(&note(0.5, 61, 2), &playback);
        flashes.trigger(&note(0.5, 62, 4), &playback);
        assert!(flashes.hits[0].is_some());
        assert!(flashes.hits[1].is_none());
        assert!(flashes.hits[2].is_some());
        flashes.trigger(
            &MidiNoteEvent {
                kind: NoteKind::Off,
                ..note(0.5, 63, 4)
            },
            &playback,
        );
        flashes.trigger(
            &MidiNoteEvent {
                channel: DRUM_CHANNEL,
                ..note(0.5, 64, 4)
            },
            &playback,
        );
        flashes.trigger(
            &MidiNoteEvent {
                song: Entity::PLACEHOLDER,
                ..note(0.5, 65, 4)
            },
            &playback,
        );
        assert!(flashes.hits[3..].iter().all(Option::is_none));
        flashes.trigger(
            &note(0.5, 66, 4),
            &MidiPlayback::new(MidiSequence::default()),
        );
        assert!(flashes.hits[6].is_none());
    }

    #[test]
    fn all_octaves_map_to_the_same_twelve_pitch_classes() {
        let mut flashes = flashes();
        for key in 0..=127 {
            flashes.trigger(&note(0.0, key, 2), &playback());
            assert!(flashes.hits[usize::from(key % 12)].is_some());
        }
        assert!(flashes.hits.iter().all(Option::is_some));
    }

    #[test]
    fn starting_lightness_increases_by_octave_with_middle_c_as_the_reference() {
        let mut previous = 0.0;
        for first_key in (0..=127u8).step_by(12) {
            let mut flashes = flashes();
            flashes.trigger(&note(0.0, first_key, 2), &playback());
            let peak = flashes.hits[0]
                .as_ref()
                .unwrap()
                .lightness_at(ATTACK_SECONDS);
            assert!(peak >= previous && (0.0..=1.0).contains(&peak));
            for key in first_key..=first_key.saturating_add(11).min(127) {
                flashes.trigger(&note(0.0, key, 2), &playback());
                assert_eq!(
                    flashes.hits[usize::from(key % 12)]
                        .as_ref()
                        .unwrap()
                        .lightness_at(ATTACK_SECONDS),
                    peak
                );
            }
            previous = peak;
        }
        assert!(
            (octave_lightness(36) - (SEGMENT_LIGHTNESS_BASELINE * 2.0 / 3.0).clamp(0.0, 1.0)).abs()
                < 1e-6
        ); // C2
        assert_eq!(octave_lightness(60), SEGMENT_LIGHTNESS_BASELINE); // C4
        assert!(
            (octave_lightness(84) - (SEGMENT_LIGHTNESS_BASELINE * 4.0 / 3.0).clamp(0.0, 1.0)).abs()
                < 1e-6
        ); // C6
    }

    #[test]
    fn segment_color_changes_okhsl_lightness_while_preserving_palette_hue_and_saturation() {
        for palette in ScenePalette::ALL {
            let reference: Okhsl<f32> = Okhsl::from_color(palette.primary_srgb());
            for lightness in [0.1, 0.3, SEGMENT_LIGHTNESS_BASELINE, 0.7, 0.9] {
                let rgb = segment_color(lightness, palette).to_srgba();
                let actual: Okhsl<f32> = Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue));
                assert!((actual.lightness - lightness).abs() < 0.001);
                assert!((actual.saturation - reference.saturation).abs() < 0.001);
                let hue_error = (actual.hue.into_positive_degrees()
                    - reference.hue.into_positive_degrees()
                    + 180.0)
                    .rem_euclid(360.0)
                    - 180.0;
                assert!(
                    hue_error.abs() < 0.05,
                    "{palette:?}, L={lightness}, hue error={hue_error}"
                );
            }
            assert_eq!(segment_color(0.0, palette), Color::BLACK);
        }
    }

    #[test]
    fn simultaneous_octaves_use_the_brightest_peak_in_either_event_order() {
        for keys in [[36, 60, 84], [84, 60, 36]] {
            let mut flashes = flashes();
            for (index, key) in keys.into_iter().enumerate() {
                flashes.trigger(
                    &note(0.0, key, if index % 2 == 0 { 2 } else { 4 }),
                    &playback(),
                );
            }
            let hit = flashes.hits[0].as_ref().unwrap();
            assert_eq!(hit.lightness_at(ATTACK_SECONDS), octave_lightness(84));
            assert_eq!(hit.lightness_at(0.5), 0.0);
        }
    }

    #[test]
    fn lower_octave_retrigger_eases_to_its_lower_peak_without_a_brightness_cut() {
        let mut flashes = flashes();
        flashes.trigger(&note(0.0, 84, 2), &playback());
        let before = flashes.hits[0].as_ref().unwrap().lightness_at(0.2);
        flashes.trigger(&note(0.2, 36, 2), &playback());
        let hit = flashes.hits[0].as_ref().unwrap();
        assert_eq!(hit.lightness_at(0.2), before);
        assert!(before > octave_lightness(36));
        assert_eq!(hit.lightness_at(0.22), octave_lightness(36));
        assert_eq!(hit.lightness_at(0.7), 0.0);
    }

    #[test]
    fn flash_attacks_quickly_and_fades_to_black_over_the_captured_beat() {
        for beat_seconds in [0.15, 0.5, 1.0, 3.0] {
            let mut flashes = flashes();
            let note = MidiNoteEvent {
                approach_seconds: -beat_seconds,
                ..note(0.0, 60, 2)
            };
            flashes.trigger(&note, &playback_with_tempos(&[(0.0, 60.0 / beat_seconds)]));
            let hit = flashes.hits[0].as_ref().unwrap();
            let peak = ATTACK_SECONDS.min(beat_seconds * 0.1);
            assert_eq!(hit.lightness_at(0.0), 0.0);
            assert_eq!(hit.lightness_at(peak), SEGMENT_LIGHTNESS_BASELINE);
            assert!(hit.lightness_at(peak * 0.5) > 0.0);
            assert!(hit.lightness_at(beat_seconds * 0.5) < SEGMENT_LIGHTNESS_BASELINE);
            assert!(hit.lightness_at(beat_seconds * 0.9) > 0.0);
            assert_eq!(hit.lightness_at(beat_seconds), 0.0);
        }
    }

    #[test]
    fn flash_fade_counts_fractional_beats_across_changes_pauses_and_completion() {
        let mut playback = playback_with_tempos(&[(0.0, 120.0), (0.5, 240.0), (1.0, 90.0)]);
        playback.set_test_position(0.25);
        let mut flashes = flashes();
        let settings = BackgroundSettings {
            lifetime_beats: 3.4,
            attack_seconds: 0.0,
            ..default()
        };
        flashes.trigger_with(&note(0.25, 60, 4), &playback, &settings);
        let hit = flashes.hits[0].as_mut().unwrap();
        playback.set_test_position(0.75);
        hit.advance(Some(&playback), 0.5);
        let expected = SEGMENT_LIGHTNESS_BASELINE * (1.0 - smoothstep(1.5 / 3.4));
        assert!((hit.lightness_at(hit.clock) - expected).abs() < 1e-6);
        playback.set_paused(true, None);
        playback.set_test_position(1.2);
        hit.advance(Some(&playback), 10.0);
        assert!((hit.lightness_at(hit.clock) - expected).abs() < 1e-6);
        playback.set_paused(false, None);
        playback.set_test_position(1.2);
        hit.advance(Some(&playback), 0.0);
        let expected = SEGMENT_LIGHTNESS_BASELINE * (1.0 - smoothstep(2.8 / 3.4));
        assert!((hit.lightness_at(hit.clock) - expected).abs() < 1e-6);
        drop(playback);
        hit.advance(None, 0.1);
        assert!(!hit.expired_at(hit.clock));
        assert!(hit.lightness_at(hit.clock) > 0.0);
        hit.advance(None, 0.301);
        assert!(hit.expired_at(hit.clock));
        assert_eq!(hit.lightness_at(hit.clock), 0.0);
    }

    #[test]
    fn hitch_skips_flashes_that_already_expired_on_the_tempo_map() {
        let mut playback = playback_with_tempos(&[(0.0, 120.0), (0.5, 240.0)]);
        playback.set_test_position(1.1);
        let mut flashes = flashes();
        flashes.trigger_with(
            &note(0.5, 60, 4),
            &playback,
            &BackgroundSettings {
                lifetime_beats: 2.0,
                ..default()
            },
        );
        assert!(flashes.hits.iter().all(Option::is_none));
    }

    #[test]
    fn repeating_a_pitch_restarts_the_flash_without_cutting_its_brightness() {
        let mut flashes = flashes();
        flashes.trigger(&note(0.0, 60, 2), &playback());
        let previous = flashes.hits[0].as_ref().unwrap().lightness_at(0.2);
        flashes.trigger(&note(0.2, 72, 2), &playback());
        let hit = flashes.hits[0].as_ref().unwrap();
        assert_eq!(hit.lightness_at(0.2), previous);
        assert_eq!(hit.lightness_at(0.22), octave_lightness(72));
        assert_eq!(hit.lightness_at(0.7), 0.0);
    }

    #[test]
    fn flashes_freeze_with_the_audio_finish_after_completion_and_reset_on_replacement() {
        let mut flashes = flashes();
        flashes.trigger(&note(0.0, 60, 2), &playback());
        let hit = flashes.hits[0].as_mut().unwrap();
        hit.advance(Some(&playback()), 0.1);
        assert_eq!(hit.clock, 0.0);
        hit.advance(None, 0.25);
        assert!(hit.lightness_at(hit.clock) > 0.0);
        hit.advance(None, 0.25);
        assert_eq!(hit.lightness_at(hit.clock), 0.0);
        flashes.sync_song(None);
        assert!(flashes.hits[0].is_some());
        flashes.sync_song(Some(Entity::PLACEHOLDER));
        assert!(flashes.hits.iter().all(Option::is_none));
    }

    #[test]
    fn background_sprites_cover_the_window_on_the_background_layer_and_resize() {
        let mut app = App::new();
        app.insert_resource(flashes())
            .init_resource::<ScenePalette>();
        let window = app
            .world_mut()
            .spawn((
                Window {
                    resolution: (1200, 600).into(),
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();
        let mut hit = PitchFlash {
            song: note(0.0, 60, 2).song,
            onset: 0.0,
            clock: 0.02,
            beat_clock: VisualBeatClock::default(),
            lifetime_beats: 1.0,
            attack_seconds: 0.02,
            attack_beats: 0.04,
            initial_lightness: 0.0,
            peak_lightness: SEGMENT_LIGHTNESS_BASELINE,
        };
        app.world_mut().resource_mut::<PitchFlashes>().hits[0] = Some(hit.clone());
        app.world_mut().run_system_once(setup_background).unwrap();
        for size in [
            Vec2::new(1200.0, 600.0),
            Vec2::new(2400.0, 900.0),
            Vec2::new(600.0, 1200.0),
            Vec2::new(900.0, 2400.0),
            Vec2::splat(900.0),
            Vec2::new(1200.0, 600.0),
        ] {
            app.world_mut()
                .get_mut::<Window>(window)
                .unwrap()
                .resolution
                .set(size.x, size.y);
            app.world_mut().run_system_once(draw_background).unwrap();
            let world = app.world_mut();
            let mut query = world.query::<(&BackgroundStrip, &Sprite, &Transform, &RenderLayers)>();
            assert_eq!(query.iter(world).count(), 12);
            for (strip, sprite, transform, layers) in query.iter(world) {
                assert_eq!(*layers, RenderLayers::layer(2));
                let (expected_size, expected_center) = if size.y > size.x {
                    let height = size.y / PITCH_CLASSES as f32;
                    (
                        Vec2::new(size.x, height),
                        Vec2::new(0.0, -size.y * 0.5 + (strip.0 as f32 + 0.5) * height),
                    )
                } else {
                    let width = size.x / PITCH_CLASSES as f32;
                    (
                        Vec2::new(width, size.y),
                        Vec2::new(-size.x * 0.5 + (strip.0 as f32 + 0.5) * width, 0.0),
                    )
                };
                assert_eq!(sprite.custom_size, Some(expected_size));
                assert!(
                    (transform.translation.truncate() - expected_center)
                        .abs()
                        .max_element()
                        < 0.001
                );
                if strip.0 == 0 {
                    let rgb = sprite.color.to_srgba();
                    let actual: Okhsl<f32> =
                        Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue));
                    assert!((actual.lightness - SEGMENT_LIGHTNESS_BASELINE).abs() < 0.001);
                } else {
                    assert_eq!(sprite.color.to_linear(), Color::BLACK.to_linear());
                }
            }
        }
        hit.clock = 0.5;
        app.world_mut().resource_mut::<PitchFlashes>().hits[0] = Some(hit.clone());
        app.world_mut().run_system_once(draw_background).unwrap();
        let world = app.world_mut();
        let mut query = world.query::<(&BackgroundStrip, &Sprite)>();
        assert!(
            query
                .iter(world)
                .all(|(_, sprite)| sprite.color.to_linear() == Color::BLACK.to_linear())
        );
    }

    #[test]
    fn laser_reaches_its_chosen_screen_edge_at_note_off_independently_of_visual_bpm() {
        for duration in [
            SEGMENT_LASER_MIN_NOTE_SECONDS + 0.000001,
            0.15,
            0.5,
            1.0,
            3.0,
        ] {
            for beat in [0.25, 1.0] {
                let mut laser = PitchLaser::new(
                    &MidiNoteEvent {
                        end_seconds: Some(duration),
                        approach_seconds: -beat,
                        ..note(0.0, 60, 2)
                    },
                    &playback(),
                )
                .unwrap();
                laser.cross_fraction = 0.5;
                for pitch in 0..PITCH_CLASSES {
                    laser.pitch = pitch;
                    for direction in [LaserDirection::Decreasing, LaserDirection::Increasing] {
                        laser.direction = direction;
                        for size in [
                            Vec2::new(1200.0, 600.0),
                            Vec2::new(2400.0, 900.0),
                            Vec2::new(600.0, 1200.0),
                            Vec2::splat(900.0),
                        ] {
                            let (span, axis) = if size.y > size.x {
                                (size.y, Vec2::Y)
                            } else {
                                (size.x, Vec2::X)
                            };
                            let origin =
                                -span * 0.5 + (pitch as f32 + 0.5) * span / PITCH_CLASSES as f32;
                            let edge = direction.sign() * span * 0.5;
                            for progress in [0.0, 0.25, 0.5, 1.0] {
                                laser.clock = duration * SEGMENT_LASER_DURATION_SCALE * progress;
                                let transform = laser.transform(size);
                                let head = transform.transform_point(Vec3::X * 0.5);
                                let expected = axis * (origin + (edge - origin) * progress as f32);
                                assert!((head.truncate() - expected).abs().max_element() < 0.001);
                                assert!(
                                    transform.scale.x > 0.0
                                        && transform.scale.x <= SEGMENT_LASER_LENGTH
                                );
                                assert_eq!(transform.scale.y, SEGMENT_LASER_WIDTH);
                            }
                        }
                    }
                }
                let mut playback = playback();
                playback.set_visual_bpm(240.0);
                assert_eq!(
                    laser.duration_seconds,
                    duration * SEGMENT_LASER_DURATION_SCALE
                );
            }
        }
        for end in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(SEGMENT_LASER_MIN_NOTE_SECONDS * 0.5),
            Some(SEGMENT_LASER_MIN_NOTE_SECONDS),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            assert!(
                PitchLaser::new(
                    &MidiNoteEvent {
                        end_seconds: end,
                        ..note(0.0, 60, 2)
                    },
                    &playback()
                )
                .is_none()
            );
        }
        for onset in [0.0, 1.0, 1000.0] {
            for (duration, expected) in [
                (SEGMENT_LASER_MIN_NOTE_SECONDS * 0.5, false),
                (SEGMENT_LASER_MIN_NOTE_SECONDS, false),
                (SEGMENT_LASER_MIN_NOTE_SECONDS + 0.000001, true),
            ] {
                let hit = MidiNoteEvent {
                    end_seconds: Some(onset + duration),
                    ..note(onset, 60, 2)
                };
                assert_eq!(
                    PitchLaser::new(&hit, &playback()).is_some(),
                    expected,
                    "onset={onset}, duration={duration}"
                );
            }
        }
    }

    #[test]
    fn pitch_halves_shoot_right_left_or_up_down_with_the_current_orientation() {
        for key in 0..=127 {
            let laser = PitchLaser::new(&note(0.0, key, 2), &playback()).unwrap();
            let positive = key % 12 < 6;
            assert_eq!(
                laser.direction,
                if positive {
                    LaserDirection::Increasing
                } else {
                    LaserDirection::Decreasing
                }
            );
            for size in [
                Vec2::new(1200.0, 600.0),
                Vec2::new(600.0, 1200.0),
                Vec2::splat(600.0),
            ] {
                let axis = if size.y > size.x { Vec3::Y } else { Vec3::X };
                let expected = axis * if positive { 1.0 } else { -1.0 };
                let heading = laser.transform(size).rotation * Vec3::X;
                assert!(
                    (heading - expected).abs().max_element() < 0.00001,
                    "MIDI key {key}, {size:?}"
                );
            }
        }
    }

    #[test]
    fn laser_keeps_its_random_cross_position_through_resizes_and_orientation_changes() {
        let mut laser = PitchLaser::new(&note(0.0, 60, 2), &playback()).unwrap();
        assert!((0.0..1.0).contains(&laser.cross_fraction));
        for fraction in [0.0, 0.25, 0.5, 0.75, 1.0] {
            laser.cross_fraction = fraction;
            for size in [
                Vec2::new(1200.0, 600.0),
                Vec2::new(2400.0, 900.0),
                Vec2::new(600.0, 1200.0),
                Vec2::splat(900.0),
            ] {
                let across = if size.y > size.x { size.x } else { size.y };
                let limit = (across - SEGMENT_LASER_WIDTH).max(0.0) * 0.5;
                for direction in [LaserDirection::Decreasing, LaserDirection::Increasing] {
                    laser.direction = direction;
                    for progress in [0.0, 0.25, 0.5, 1.0] {
                        laser.clock = laser.duration_seconds * progress;
                        let transform = laser.transform(size);
                        let head = transform.transform_point(Vec3::X * 0.5);
                        let position = if size.y > size.x { head.x } else { head.y };
                        let center = if size.y > size.x {
                            transform.translation.x
                        } else {
                            transform.translation.y
                        };
                        assert!((position - (fraction * 2.0 - 1.0) * limit).abs() < 0.001);
                        assert!(center.abs() <= limit);
                        assert_eq!(laser.cross_fraction, fraction);
                    }
                }
            }
        }
    }

    #[test]
    fn resizing_keeps_fixed_laser_dimensions_while_adapting_its_position_and_heading() {
        let mut laser = PitchLaser::new(&note(0.0, 60, 2), &playback()).unwrap();
        laser.cross_fraction = 0.75;
        laser.clock = laser.duration_seconds * 0.5;
        for size in [
            Vec2::new(1200.0, 600.0),
            Vec2::new(2400.0, 600.0),
            Vec2::splat(1200.0),
            Vec2::new(600.0, 300.0),
            Vec2::new(600.0, 1200.0),
            Vec2::new(120.0, 3000.0),
            Vec2::new(1200.0, 600.0),
        ] {
            let transform = laser.transform(size);
            let material = laser.material(size, ScenePalette::Neon);
            assert_eq!(
                transform.scale,
                Vec3::new(SEGMENT_LASER_LENGTH, SEGMENT_LASER_WIDTH, 1.0)
            );
            assert_eq!(material.geometry.xy(), transform.scale.truncate());
            let (span, across, axis) = if size.y > size.x {
                (size.y, size.x, Vec2::Y)
            } else {
                (size.x, size.y, Vec2::X)
            };
            let origin = -span * 0.5 + span / 24.0;
            let expected_tip = origin + (span * 0.5 - origin) * 0.5;
            let tip = transform.transform_point(Vec3::X * 0.5).truncate();
            assert!((tip.dot(axis) - expected_tip).abs() < 0.001);
            let expected_cross = 0.25 * (across - SEGMENT_LASER_WIDTH);
            assert!((tip.dot(Vec2::ONE - axis) - expected_cross).abs() < 0.001);
            assert_eq!(laser.cross_fraction, 0.75);
            assert_eq!(laser.direction, LaserDirection::Increasing);
            assert_eq!(laser.progress(), 0.5);
        }
    }

    #[test]
    fn laser_boosts_okhsl_lightness_and_retains_each_notes_hue_and_saturation() {
        for palette in ScenePalette::ALL {
            let reference: Okhsl<f32> = Okhsl::from_color(palette.primary_srgb());
            for key in [36, 60, 84, 127] {
                let laser = PitchLaser::new(&note(0.0, key, 2), &playback()).unwrap();
                let rgb =
                    Color::from(laser.material(Vec2::new(100.0, 600.0), palette).color).to_srgba();
                let actual: Okhsl<f32> = Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue));
                let expected =
                    (octave_lightness(key) + SEGMENT_LASER_LIGHTNESS_BOOST).clamp(0.0, 1.0);
                assert!((actual.lightness - expected).abs() < 0.001);
                if expected > 0.0 && expected < 1.0 {
                    assert!((actual.saturation - reference.saturation).abs() < 0.001);
                    let hue_error = (actual.hue.into_positive_degrees()
                        - reference.hue.into_positive_degrees()
                        + 180.0)
                        .rem_euclid(360.0)
                        - 180.0;
                    assert!(hue_error.abs() < 0.05, "{palette:?}, MIDI {key}");
                }
            }
        }
    }

    #[test]
    fn repeated_segment_notes_keep_independent_lasers_through_pause_completion_and_replacement() {
        use std::time::Duration;

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<LaserMaterial>>()
            .init_resource::<ScenePalette>()
            .init_resource::<Time<Real>>()
            .add_message::<MidiNoteEvent>()
            .add_systems(Update, (spawn_lasers, animate_lasers).chain());
        let song = app.world_mut().spawn(playback()).id();
        app.insert_resource(PitchFlashes {
            song: Some(song),
            ..default()
        });
        app.world_mut().spawn((
            Window {
                resolution: (1200, 600).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        app.world_mut().run_system_once(setup_lasers).unwrap();
        let hit = |seconds, key| MidiNoteEvent {
            song,
            ..note(seconds, key, 2)
        };
        app.world_mut().write_message(hit(0.0, 60));
        app.world_mut().write_message(hit(0.0, 84));
        for rejected in [
            MidiNoteEvent {
                end_seconds: Some(SEGMENT_LASER_MIN_NOTE_SECONDS * 0.5),
                ..hit(0.0, 60)
            },
            MidiNoteEvent {
                end_seconds: Some(SEGMENT_LASER_MIN_NOTE_SECONDS),
                ..hit(0.0, 60)
            },
            MidiNoteEvent {
                kind: NoteKind::Off,
                ..hit(0.0, 60)
            },
            MidiNoteEvent {
                channel: DRUM_CHANNEL,
                ..hit(0.0, 60)
            },
            MidiNoteEvent {
                track: 3,
                ..hit(0.0, 60)
            },
        ] {
            app.world_mut().write_message(rejected);
        }
        app.update();
        let first: Vec<_> = app
            .world_mut()
            .query_filtered::<Entity, With<PitchLaser>>()
            .iter(app.world())
            .collect();
        assert_eq!(first.len(), 2);
        let directions: Vec<_> = first
            .iter()
            .map(|entity| {
                let laser = app.world().get::<PitchLaser>(*entity).unwrap();
                (laser.direction, laser.cross_fraction)
            })
            .collect();
        for entity in &first {
            app.world_mut()
                .get_mut::<PitchLaser>(*entity)
                .unwrap()
                .clock = 0.2;
        }
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_visual_bpm(240.0);
        app.world_mut().write_message(MidiNoteEvent {
            approach_seconds: -0.05,
            end_seconds: Some(0.95),
            ..hit(0.2, 36)
        });
        app.update();
        for (entity, (direction, height)) in first.iter().zip(directions) {
            let laser = app.world().get::<PitchLaser>(*entity).unwrap();
            assert_eq!(laser.direction, direction);
            assert_eq!(laser.cross_fraction, height);
        }
        let world = app.world_mut();
        let lasers: Vec<_> = world
            .query::<(
                &PitchLaser,
                &MeshMaterial2d<LaserMaterial>,
                &Transform,
                &RenderLayers,
            )>()
            .iter(world)
            .collect();
        assert_eq!(lasers.len(), 3);
        for (laser, material, transform, layers) in &lasers {
            assert_eq!(laser.pitch, 0);
            assert_eq!(**layers, RenderLayers::layer(2));
            let expected_height = (laser.cross_fraction - 0.5) * (600.0 - SEGMENT_LASER_WIDTH);
            assert!((transform.translation.y - expected_height).abs() < 0.001);
            assert_eq!(transform.translation.z, 1.0);
            assert_eq!(transform.scale.y, SEGMENT_LASER_WIDTH);
            let tip = transform.transform_point(Vec3::X * 0.5);
            let edge = laser.direction.sign() * 600.0;
            let expected_tip = -550.0 + (edge + 550.0) * laser.progress();
            assert!((tip.x - expected_tip).abs() < 0.001);
            let uniform = world
                .resource::<Assets<LaserMaterial>>()
                .get(&material.0)
                .unwrap();
            if laser.onset == 0.0 {
                assert_eq!(laser.clock, 0.2);
                assert_eq!(laser.duration_seconds, 0.5 * SEGMENT_LASER_DURATION_SCALE);
                assert_eq!(uniform.geometry.xy(), transform.scale.truncate());
            } else {
                assert_eq!(laser.peak_lightness, octave_lightness(36));
                assert_eq!(laser.duration_seconds, 0.75 * SEGMENT_LASER_DURATION_SCALE);
                assert!(uniform.geometry.x > 0.0 && uniform.geometry.x < 0.01);
            }
        }
        assert_ne!(lasers[0].1.0, lasers[1].1.0);
        assert_ne!(lasers[0].1.0, lasers[2].1.0);
        // A frozen sampler clock also freezes the laser despite real time passing.
        let mut paused = playback();
        paused.set_paused(true, Some(0.2));
        app.world_mut().entity_mut(song).insert(paused);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.1));
        app.world_mut().run_system_once(animate_lasers).unwrap();
        for entity in &first {
            assert_eq!(app.world().get::<PitchLaser>(*entity).unwrap().clock, 0.2);
        }
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.2));
        app.world_mut().run_system_once(animate_lasers).unwrap();
        assert_eq!(app.world().get::<PitchLaser>(first[0]).unwrap().clock, 0.4);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.1));
        app.world_mut().run_system_once(animate_lasers).unwrap();
        for entity in &first {
            assert!(app.world().get_entity(*entity).is_err());
        }
        assert_eq!(
            app.world_mut()
                .query::<&PitchLaser>()
                .iter(app.world())
                .count(),
            1
        );
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(1.0));
        app.world_mut().run_system_once(animate_lasers).unwrap();
        assert_eq!(
            app.world_mut()
                .query::<&PitchLaser>()
                .iter(app.world())
                .count(),
            0
        );
        // Replacement clears a fresh in-flight laser immediately.
        let laser = PitchLaser::new(&hit(0.0, 60), &playback()).unwrap();
        let material = app
            .world_mut()
            .resource_mut::<Assets<LaserMaterial>>()
            .add(laser.material(Vec2::ONE, ScenePalette::Neon));
        let old = app
            .world_mut()
            .spawn((laser, MeshMaterial2d(material), Transform::default()))
            .id();
        app.world_mut()
            .resource_mut::<PitchFlashes>()
            .sync_song(Some(Entity::PLACEHOLDER));
        app.world_mut().run_system_once(animate_lasers).unwrap();
        assert!(app.world().get_entity(old).is_err());
    }

    #[cfg(target_os = "linux")]
    mod gpu {
        use super::*;
        use bevy::{
            app::AppExit,
            render::view::screenshot::{Screenshot, ScreenshotCaptured, save_to_disk},
            window::WindowResizeConstraints,
            winit::{WinitPlugin, WinitSettings},
        };
        use bevy_egui::EguiPlugin;
        use std::{
            path::PathBuf,
            sync::{Arc, Mutex},
            time::{Duration, Instant},
        };

        #[derive(Debug)]
        struct Sample {
            size: UVec2,
            scale: f32,
            edge_glow: f32,
            toolbar: Srgba,
            center: Srgba,
            corner: Srgba,
            primary: Srgba,
            last_pitch: Srgba,
            artwork_magenta_minimum: f32,
            laser_pixels: [Srgba; 2],
            laser_glow: f32,
            laser_extent: UVec2,
        }

        #[derive(Resource)]
        struct Smoke {
            samples: Arc<Mutex<Vec<Sample>>>,
            directory: PathBuf,
            phase: usize,
            frames: u32,
            pending: bool,
            last_resize_phase: usize,
            lasers_spawned: bool,
            started: Instant,
            changed: Instant,
        }

        fn laser_probe(size: UVec2, scale: f32, direction: LaserDirection) -> UVec2 {
            let portrait = size.y > size.x;
            let (span, across) = if portrait {
                (size.y as f32, size.x as f32)
            } else {
                (size.x as f32, size.y as f32)
            };
            let (pitch, cross_fraction) = match direction {
                LaserDirection::Decreasing => (6, 0.25),
                LaserDirection::Increasing => (5, 0.75),
            };
            let origin = ((pitch as f32 + 0.5) / PITCH_CLASSES as f32 - 0.5) * span;
            let edge = direction.sign() * span * 0.5;
            let along = origin + (edge - origin) * 0.8
                - direction.sign() * SEGMENT_LASER_LENGTH * scale * 0.25;
            let cross = (cross_fraction - 0.5) * (across - SEGMENT_LASER_WIDTH * scale).max(0.0);
            let world = if portrait {
                Vec2::new(cross, along)
            } else {
                Vec2::new(along, cross)
            };
            UVec2::new(
                (size.x as f32 * 0.5 + world.x).round() as u32,
                (size.y as f32 * 0.5 - world.y).round() as u32,
            )
        }

        fn laser_extent(image: &Image, size: UVec2, scale: f32) -> UVec2 {
            let probe = laser_probe(size, scale, LaserDirection::Increasing);
            let bright = |x, y| {
                let rgb = image.get_color_at(x, y).unwrap().to_srgba();
                // Reject the neutral toolbar if the laser points upward.
                rgb.green > 0.05 && rgb.green > rgb.red * 1.5
            };
            let (length, thickness) = if size.y > size.x {
                let length = (0..size.y / 4).filter(|&y| bright(probe.x, y)).count();
                let margin = (SEGMENT_LASER_WIDTH * scale * 2.0).ceil() as u32;
                let thickness = (probe.x.saturating_sub(margin)..(probe.x + margin).min(size.x))
                    .filter(|&x| bright(x, probe.y))
                    .count();
                (length, thickness)
            } else {
                let length = (size.x * 3 / 4..size.x)
                    .filter(|&x| bright(x, probe.y))
                    .count();
                let margin = (SEGMENT_LASER_WIDTH * scale * 2.0).ceil() as u32;
                let thickness = (probe.y.saturating_sub(margin)..(probe.y + margin).min(size.y))
                    .filter(|&y| bright(probe.x, y))
                    .count();
                (length, thickness)
            };
            UVec2::new(length as u32, thickness as u32)
        }

        fn capture(
            event: On<ScreenshotCaptured>,
            mut smoke: ResMut<Smoke>,
            windows: Query<&Window, With<PrimaryWindow>>,
        ) {
            let size = event.image.size();
            let scale = windows.single().unwrap().scale_factor();
            // Probe just OUTSIDE the first region, far from any artwork.
            // Bloom must spread its color into this otherwise black pixel.
            let (edge_probe, primary_probe, last_probe) = if size.y > size.x {
                (
                    UVec2::new(
                        size.x / 8,
                        size.y - (size.y as f32 / 12.0).ceil() as u32 - 4,
                    ),
                    UVec2::new(size.x / 8, size.y - size.y / 24),
                    UVec2::new(size.x / 8, size.y / 24),
                )
            } else {
                (
                    UVec2::new((size.x as f32 / 12.0).ceil() as u32 + 4, size.y / 8),
                    UVec2::new(size.x / 24, size.y / 8),
                    UVec2::new(size.x - size.x / 24, size.y / 8),
                )
            };
            let edge = event
                .image
                .get_color_at(edge_probe.x, edge_probe.y)
                .unwrap()
                .to_srgba();
            let edge_glow = edge.red.max(edge.green).max(edge.blue);
            let toolbar = event.image.get_color_at(3, 3).unwrap().to_srgba();
            // Sample an area around the center so a fully covering star must
            // hide the dancer gizmos as well as the background meshes.
            let mut artwork_magenta_minimum = 1.0f32;
            for y in size.y / 2 - 64..size.y / 2 + 64 {
                for x in size.x / 2 - 64..size.x / 2 + 64 {
                    let color = event.image.get_color_at(x, y).unwrap().to_srgba();
                    artwork_magenta_minimum =
                        artwork_magenta_minimum.min(color.red).min(color.blue);
                }
            }
            smoke.samples.lock().unwrap().push(Sample {
                size,
                scale,
                edge_glow,
                toolbar,
                artwork_magenta_minimum,
                laser_pixels: [LaserDirection::Decreasing, LaserDirection::Increasing].map(
                    |direction| {
                        let probe = laser_probe(size, scale, direction);
                        event
                            .image
                            .get_color_at(probe.x, probe.y)
                            .unwrap()
                            .to_srgba()
                    },
                ),
                laser_glow: {
                    let mut probe = laser_probe(size, scale, LaserDirection::Decreasing);
                    let offset = ((SEGMENT_LASER_WIDTH * 0.5 + 4.0) * scale).ceil() as u32;
                    if size.y > size.x {
                        probe.x += offset;
                    } else {
                        probe.y += offset;
                    }
                    let rgb = event
                        .image
                        .get_color_at(probe.x, probe.y)
                        .unwrap()
                        .to_srgba();
                    rgb.red.max(rgb.green).max(rgb.blue)
                },
                laser_extent: if smoke.phase >= 9 {
                    laser_extent(&event.image, size, scale)
                } else {
                    UVec2::ZERO
                },
                center: event
                    .image
                    .get_color_at(size.x / 2, size.y / 2)
                    .unwrap()
                    .to_srgba(),
                corner: event
                    .image
                    .get_color_at(size.x - 8, size.y - 32)
                    .unwrap()
                    .to_srgba(),
                primary: event
                    .image
                    .get_color_at(primary_probe.x, primary_probe.y)
                    .unwrap()
                    .to_srgba(),
                last_pitch: event
                    .image
                    .get_color_at(last_probe.x, last_probe.y)
                    .unwrap()
                    .to_srgba(),
            });
            smoke.phase += 1;
            smoke.frames = 0;
            smoke.pending = false;
            smoke.changed = Instant::now();
        }

        fn drive(
            mut commands: Commands,
            mut smoke: ResMut<Smoke>,
            mut settings: ResMut<crate::settings::VisualSettings>,
            mut windows: Query<&mut Window, With<PrimaryWindow>>,
            mut exit: MessageWriter<AppExit>,
            mut theme: ResMut<crate::scene_theme::StageTheme>,
            laser_assets: (Res<LaserMesh>, ResMut<Assets<LaserMaterial>>),
        ) {
            assert!(
                smoke.started.elapsed() < Duration::from_secs(60),
                "GPU capture timed out"
            );
            if smoke.phase == 23 {
                exit.write(AppExit::Success);
                return;
            }
            settings.bloom_amount = [
                0.0, 0.5, 1.0, 1.0, 0.5, 0.5, 0.5, 0.5, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.5, 0.0,
            ]
            .get(smoke.phase)
            .copied()
            .unwrap_or(0.0);
            if (16..=17).contains(&smoke.phase) {
                settings.rendering.msaa = Msaa::Off;
                settings.rendering.parallel_schedules = true;
                settings.rendering.tonemapping = if smoke.phase == 17 {
                    bevy::core_pipeline::tonemapping::Tonemapping::Reinhard
                } else {
                    bevy::core_pipeline::tonemapping::Tonemapping::None
                };
            } else if smoke.phase == 18 {
                settings.rendering.msaa = Msaa::Sample4;
                settings.rendering.background_color = [24, 8, 16];
                settings.rendering.tonemapping =
                    bevy::core_pipeline::tonemapping::Tonemapping::None;
            } else if smoke.phase >= 19 {
                settings.rendering = crate::settings::RenderingSettings::default();
            }
            if smoke.phase >= 20 {
                let category = match smoke.phase {
                    20 => crate::settings::SettingsCategory::Lasers,
                    21 => crate::settings::SettingsCategory::Palettes,
                    _ => crate::settings::SettingsCategory::Rendering,
                };
                commands.queue(move |world: &mut World| {
                    let mut panel = world.resource_mut::<crate::settings::SettingsPanel>();
                    panel.open = true;
                    panel.category = category;
                });
            }
            if (4..9).contains(&smoke.phase) {
                theme.preview_wipe(
                    ScenePalette::Neon,
                    [0.08, 0.25, 0.55, 0.775, 1.0][smoke.phase - 4],
                );
            }
            let resize = match smoke.phase {
                3 => Some(Vec2::new(720.0, 480.0)),
                10 | 15 | 19 => Some(Vec2::new(960.0, 600.0)),
                12 | 18 => Some(Vec2::new(480.0, 720.0)),
                13 => Some(Vec2::new(600.0, 960.0)),
                _ => None,
            };
            if let Some(size) = resize
                && smoke.last_resize_phase != smoke.phase
            {
                let mut window = windows.single_mut().unwrap();
                window.resize_constraints = constraints(size.x, size.y);
                window.resolution.set(size.x, size.y);
                smoke.last_resize_phase = smoke.phase;
            }
            if smoke.phase == 9 && !smoke.lasers_spawned {
                let (mesh, mut materials) = laser_assets;
                for (direction, key) in [
                    (LaserDirection::Decreasing, 66),
                    (LaserDirection::Increasing, 41),
                ] {
                    let laser = PitchLaser {
                        pitch: usize::from(key % PITCH_CLASSES as u8),
                        direction,
                        cross_fraction: match direction {
                            LaserDirection::Decreasing => 0.25,
                            LaserDirection::Increasing => 0.75,
                        },
                        song: Entity::PLACEHOLDER,
                        onset: 0.0,
                        // Hold both lasers still while capturing actual GPU output.
                        clock: f64::MAX * 0.8,
                        duration_seconds: f64::MAX,
                        peak_lightness: octave_lightness(key),
                    };
                    let material = materials.add(laser.material(Vec2::ONE, ScenePalette::Aurora));
                    commands.spawn((
                        laser,
                        Mesh2d(mesh.0.clone()),
                        MeshMaterial2d(material),
                        RenderLayers::layer(2),
                    ));
                }
                smoke.lasers_spawned = true;
            }
            smoke.frames += 1;
            let delay = match smoke.phase {
                0 => 2,
                8 => 3,
                _ => 1,
            };
            if !smoke.pending
                && smoke.frames >= 32
                && smoke.changed.elapsed() >= Duration::from_secs(delay)
            {
                smoke.pending = true;
                let path = smoke
                    .directory
                    .join(format!("scene-bloom-{}.png", smoke.phase));
                commands
                    .spawn(Screenshot::primary_window())
                    .observe(save_to_disk(path))
                    .observe(capture);
            }
        }

        fn constraints(width: f32, height: f32) -> WindowResizeConstraints {
            WindowResizeConstraints {
                min_width: width,
                max_width: width,
                min_height: height,
                max_height: height,
            }
        }

        #[test]
        #[ignore = "opens a native window and requires a working display/GPU"]
        fn scene_bloom_includes_segments_keeps_toolbar_crisp_and_survives_resize() {
            let directory = std::env::var_os("OSCILI_RENDER_SMOKE_DIR").map_or_else(
                || std::env::temp_dir().join(format!("oscili-bloom-smoke-{}", std::process::id())),
                PathBuf::from,
            );
            std::fs::create_dir_all(&directory).unwrap();
            let samples = Arc::new(Mutex::new(Vec::new()));
            let mut flashes = PitchFlashes {
                song: Some(Entity::PLACEHOLDER),
                ..default()
            };
            // Hold a real background sprite at its peak throughout the captures.
            flashes.hits[0] = Some(PitchFlash {
                attack_seconds: 0.02,
                song: Entity::PLACEHOLDER,
                onset: 0.0,
                clock: 0.02,
                beat_clock: VisualBeatClock::default(),
                lifetime_beats: f64::MAX,
                attack_beats: 0.04,
                initial_lightness: 0.0,
                peak_lightness: SEGMENT_LIGHTNESS_BASELINE,
            });
            let now = Instant::now();
            let mut app = App::new();
            app.insert_resource(ClearColor(Color::BLACK))
                .insert_resource(flashes)
                .insert_resource(Smoke {
                    samples: samples.clone(),
                    directory: directory.clone(),
                    phase: 0,
                    frames: 0,
                    pending: false,
                    last_resize_phase: 0,
                    lasers_spawned: false,
                    started: now,
                    changed: now,
                })
                .insert_resource(WinitSettings::continuous())
                .add_plugins((
                    DefaultPlugins
                        .set(WindowPlugin {
                            primary_window: Some(Window {
                                title: "Oscili bloom verification".into(),
                                resolution: (960, 600).into(),
                                resize_constraints: constraints(960.0, 600.0),
                                ..default()
                            }),
                            ..default()
                        })
                        .set(WinitPlugin {
                            run_on_any_thread: true,
                        }),
                    EguiPlugin::default(),
                    crate::settings::VisualSettingsPlugin,
                    crate::bloom::SceneBloomPlugin,
                    crate::player::MusicPlayerPlugin,
                    crate::midi_playback::MidiPlaybackPlugin,
                    crate::scene_theme::SceneThemePlugin,
                    PitchBackgroundPlugin,
                    crate::visualizer::VisualizerPlugin,
                    crate::dancer::DancerPlugin,
                ))
                .init_asset::<bevy_seedling::prelude::AudioSample>()
                .add_systems(PreUpdate, drive)
                .add_systems(
                    bevy_egui::EguiPrimaryContextPass,
                    crate::toolbar.run_if(crate::toolbars_visible),
                );
            crate::configure_frame_schedules(&mut app);
            app.world_mut()
                .resource_mut::<crate::settings::VisualSettings>()
                .bloom_amount = 0.0;
            assert!(app.run().is_success());
            let samples = samples.lock().unwrap();
            assert_eq!(samples.len(), 23);
            assert!(
                samples[17].primary.green < samples[16].primary.green,
                "tone mapping should change the displayed scene"
            );
            let expected_background = Color::srgb_u8(24, 8, 16).to_srgba();
            assert!((samples[18].last_pitch.red - expected_background.red).abs() < 0.005);
            assert!((samples[18].last_pitch.green - expected_background.green).abs() < 0.005);
            assert!((samples[19].primary.green - samples[15].primary.green).abs() < 0.005);

            for index in [9, 10, 12, 13, 15] {
                let sample = &samples[index];
                assert_eq!(
                    sample.edge_glow, 0.0,
                    "unexpected glow far from the lasers: {sample:?}"
                );
                assert_eq!(
                    sample.laser_glow, 0.0,
                    "laser must stay thin without bloom: {sample:?}"
                );
                for (pixel, key) in sample.laser_pixels.iter().zip([66, 41]) {
                    let expected = segment_color(
                        octave_lightness(key) + SEGMENT_LASER_LIGHTNESS_BOOST,
                        ScenePalette::Aurora,
                    )
                    .to_srgba();
                    assert!(
                        (pixel.red - expected.red).abs() < 0.02
                            && (pixel.green - expected.green).abs() < 0.02
                            && (pixel.blue - expected.blue).abs() < 0.02,
                        "both independent lasers must survive with their own octave lightness: {sample:?}, expected {expected:?}"
                    );
                }
            }
            for (before, after) in [(9, 10), (10, 12), (12, 13), (10, 15)] {
                let dpi_scale = samples[after].scale / samples[before].scale;
                let expected = samples[before].laser_extent.as_vec2() * dpi_scale;
                let actual = samples[after].laser_extent.as_vec2();
                assert!(
                    (actual - expected).abs().max_element() <= 2.0,
                    "laser dimensions must stay fixed through resizing and orientation changes: {:?} -> {:?}, expected {expected:?}",
                    samples[before],
                    samples[after]
                );
            }
            for index in [12, 13] {
                let sample = &samples[index];
                assert!(
                    sample.size.y > sample.size.x,
                    "expected portrait: {sample:?}"
                );
                let expected =
                    segment_color(SEGMENT_LIGHTNESS_BASELINE, ScenePalette::Aurora).to_srgba();
                assert!(
                    (sample.primary.red - expected.red).abs() < 0.005
                        && (sample.primary.green - expected.green).abs() < 0.005
                        && (sample.primary.blue - expected.blue).abs() < 0.005,
                    "C must flash at the bottom in portrait: {sample:?}"
                );
                assert_eq!(
                    sample.last_pitch,
                    Color::BLACK.to_srgba(),
                    "B must remain black at the top: {sample:?}"
                );
            }
            assert!(samples[15].size.x > samples[15].size.y);
            assert!(
                samples[11].laser_glow > 0.0 && samples[14].laser_glow > 0.0,
                "lasers must feed bloom in both orientations"
            );
            assert_eq!(samples[0].edge_glow, 0.0);
            assert!(
                samples[1].edge_glow > samples[0].edge_glow,
                "background must feed bloom: {samples:?}"
            );
            assert!(samples[2].edge_glow >= samples[1].edge_glow);
            assert_eq!(samples[0].toolbar, samples[1].toolbar);
            assert_eq!(samples[0].toolbar, samples[2].toolbar);
            assert_ne!(samples[0].size, samples[3].size);
            assert!(samples[3].edge_glow > 0.0);
            // At the start of growth, the star is visible but still translucent.
            for channel in [samples[4].center.red, samples[4].center.blue] {
                assert!(
                    (0.1..0.9).contains(&channel),
                    "star must fade in: {samples:?}"
                );
            }
            // Mid-growth and mid-fade must remain visibly translucent even
            // with the HDR peak. Neon's outgoing color 2 (hot pink) must persist after
            // switching the scene to Aurora, including the covering fade-out.
            for sample in [&samples[5], &samples[7]] {
                for channel in [sample.center.red, sample.center.blue] {
                    assert!(
                        (0.4..0.9).contains(&channel),
                        "star fade clipped: {sample:?}"
                    );
                }
            }
            assert!(samples[4].center.red > samples[4].center.green);
            assert!(samples[5].center.green < 0.35);
            assert!(
                samples[7].corner.red > samples[7].corner.blue && samples[7].corner.green < 0.35,
                "fade-out must retain Neon's hot pink: {:?}",
                samples[7]
            );
            assert!(samples[5].center.red > samples[4].center.red);
            assert!(samples[5].corner.blue < 0.1); // Growing star has not covered the screen yet.
            assert!(
                samples[6].corner.red > 0.9
                    && samples[6].corner.green < 0.95
                    && samples[6].corner.blue > 0.9
            );
            assert!(samples[6].artwork_magenta_minimum > 0.9);
            for (sample, palette) in [(0, ScenePalette::Neon), (8, ScenePalette::Aurora)] {
                let expected = segment_color(SEGMENT_LIGHTNESS_BASELINE, palette).to_srgba();
                let actual = samples[sample].primary;
                assert!((actual.red - expected.red).abs() < 0.005);
                assert!((actual.green - expected.green).abs() < 0.005);
                assert!((actual.blue - expected.blue).abs() < 0.005);
            }
            assert!(
                samples
                    .iter()
                    .all(|sample| sample.toolbar == samples[0].toolbar)
            );
            println!(
                "Native scene bloom verified: {samples:?}; screenshots: {}",
                directory.display()
            );
        }
    }
}
