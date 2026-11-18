//! Vector poses traced from the source video, played against the song's audio clock.

use bevy::{
    camera::visibility::RenderLayers, gizmos::config::GizmoConfigGroup, prelude::*,
    window::PrimaryWindow,
};
use palette::{FromColor, Okhsl, Srgb};
use serde::Deserialize;

use crate::{
    midi::NoteKind,
    midi_playback::{MidiNoteEvent, MidiPlayback, MidiPlaybackSystems, MidiSeekEvent},
    player::{MusicPlayer, SongAudio},
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::{DancerVisualSettings, VisualSettings},
    visualizer::is_bass_with,
};

pub struct DancerPlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct DancerPoseSystems;

/// The target in the displayed pose, normalized in the same space as its lines.
#[derive(Resource, Clone, Copy)]
pub(crate) struct DancerBeatTarget {
    pub point: Vec2,
    pub aspect_ratio: f32,
}

impl DancerBeatTarget {
    pub fn position(&self, size: Vec2, settings: &DancerVisualSettings) -> Vec2 {
        self.point * dancer_height(size, self.aspect_ratio, settings)
    }
}

fn dancer_height(size: Vec2, aspect_ratio: f32, settings: &DancerVisualSettings) -> f32 {
    (size.y * settings.height_fraction)
        .min(size.x * settings.width_fraction / aspect_ratio)
        .max(settings.min_height)
}

impl Plugin for DancerPlugin {
    fn build(&self, app: &mut App) {
        let clip = OutlineClip::embedded();
        info!(
            "Loaded {} vector dance poses ({:.2}s at {:.0} BPM)",
            clip.frames.len(),
            clip.duration_seconds,
            clip.source_bpm
        );
        app.insert_resource(DancerBeatTarget {
            point: clip.beat_target_at(0.0),
            aspect_ratio: clip.aspect_ratio,
        })
        .insert_resource(clip)
        .init_resource::<ScenePalette>()
        .init_resource::<VisualSettings>()
        .init_resource::<BassFlash>()
        .init_gizmo_group::<DancerGizmos>()
        .add_systems(Startup, spawn_dancer)
        .add_systems(
            Update,
            (
                apply_stroke_settings,
                reset_on_seek,
                advance_dancer,
                update_beat_target,
                update_bass_flash,
                draw_dancer,
            )
                .chain()
                .in_set(DancerPoseSystems)
                .after(MidiPlaybackSystems)
                .after(SceneThemeSystems),
        );
    }
}

#[derive(Default, Reflect, GizmoConfigGroup)]
struct DancerGizmos;

#[derive(Resource)]
struct BassFlash {
    song: Option<Entity>,
    envelope: f32,
    velocity: u8,
    decay_seconds: f32,
}

impl Default for BassFlash {
    fn default() -> Self {
        Self {
            song: None,
            envelope: 0.0,
            velocity: 0,
            decay_seconds: 0.23,
        }
    }
}

impl BassFlash {
    fn decay(&mut self, seconds: f32) {
        self.envelope *= (-seconds / self.decay_seconds).exp();
    }

    #[cfg(test)]
    fn hit(&mut self, velocity: u8) {
        self.hit_with(velocity, &DancerVisualSettings::default());
    }
    fn hit_with(&mut self, velocity: u8, settings: &DancerVisualSettings) {
        let strength = (settings.flash_floor
            + settings.flash_velocity_gain * f32::from(velocity) / 127.0)
            .clamp(0.0, 1.0);
        let current = self.envelope
            * (settings.flash_floor
                + settings.flash_velocity_gain * f32::from(self.velocity) / 127.0)
                .clamp(0.0, 1.0);
        if strength >= current {
            self.envelope = 1.0;
            self.velocity = velocity;
            self.decay_seconds = settings.flash_decay_seconds;
        }
    }

    #[cfg(test)]
    fn color(&self, palette: ScenePalette) -> Color {
        self.color_with(palette, &VisualSettings::default())
    }
    fn color_with(&self, palette: ScenePalette, settings: &VisualSettings) -> Color {
        let mut color: Okhsl<f32> = Okhsl::from_color(palette.primary_with(&settings.palettes));
        // Preserve the palette's complete baseline color. Bright palettes still
        // have headroom to flash without a hard cap dimming their resting pose.
        let strength = self.envelope
            * (settings.dancer.flash_floor
                + settings.dancer.flash_velocity_gain * f32::from(self.velocity) / 127.0)
                .clamp(0.0, 1.0);
        color.lightness += (1.0 - color.lightness) * strength * settings.dancer.flash_headroom;
        let rgb: Srgb<f32> = Srgb::from_color(color);
        Color::srgb(rgb.red, rgb.green, rgb.blue)
    }
}

#[derive(Deserialize, Resource)]
pub(crate) struct OutlineClip {
    version: u32,
    source_bpm: f64,
    duration_seconds: f64,
    aspect_ratio: f32,
    interpolation: String,
    frames: Vec<OutlineFrame>,
}

#[derive(Deserialize)]
struct OutlineFrame {
    seconds: f64,
    beat_target: [f32; 2],
    outline: Vec<[f32; 2]>,
    details: Vec<Vec<[f32; 2]>>,
    outline_from: Vec<[f32; 2]>,
    outline_to: Vec<[f32; 2]>,
    details_forward: Vec<Vec<[f32; 2]>>,
    details_backward: Vec<Vec<[f32; 2]>>,
}

impl OutlineClip {
    pub(crate) fn embedded() -> Self {
        Self::from_json(include_str!("../assets/animations/anime-dancing.json"))
            .expect("embedded dancer keyframes must be valid")
    }

    pub(crate) fn target_at_beats(&self, beats: f64) -> DancerBeatTarget {
        DancerBeatTarget {
            point: self.beat_target_at(beats.max(0.0) * 60.0 / self.source_bpm),
            aspect_ratio: self.aspect_ratio,
        }
    }

    fn from_json(json: &str) -> Result<Self, String> {
        let clip: Self = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if clip.version != 3 || clip.interpolation != "motion_guided_linear" {
            return Err("unsupported outline animation format".into());
        }
        if !clip.source_bpm.is_finite()
            || clip.source_bpm <= 0.0
            || !clip.duration_seconds.is_finite()
            || clip.duration_seconds <= 0.0
            || !clip.aspect_ratio.is_finite()
            || clip.aspect_ratio <= 0.0
        {
            return Err(
                "animation tempo, duration and aspect ratio must be positive and finite".into(),
            );
        }
        if clip.frames.first().is_none_or(|frame| frame.seconds != 0.0) {
            return Err("animation must begin with a keyframe at zero".into());
        }
        for (index, frame) in clip.frames.iter().enumerate() {
            if frame.beat_target.iter().any(|value| !value.is_finite()) {
                return Err("beat targets must contain finite points".into());
            }
            if !frame.seconds.is_finite()
                || frame.seconds >= clip.duration_seconds
                || (index > 0 && frame.seconds <= clip.frames[index - 1].seconds)
            {
                return Err("keyframe timestamps must increase within the clip's duration".into());
            }
            if frame.outline.len() < 4 || frame.outline.first() != frame.outline.last() {
                return Err("each pose needs a closed silhouette".into());
            }
            if frame.outline_from.len() != frame.outline_to.len()
                || frame.outline_from.len() < 4
                || frame.outline_from.first() != frame.outline_from.last()
                || frame.outline_to.first() != frame.outline_to.last()
                || frame.details.len() != frame.details_forward.len()
                || frame.details.len() != frame.details_backward.len()
            {
                return Err("invalid contour correspondence".into());
            }
            for ((path, forward), backward) in frame
                .details
                .iter()
                .zip(&frame.details_forward)
                .zip(&frame.details_backward)
            {
                if path.len() != forward.len() || path.len() != backward.len() {
                    return Err("interior stroke correspondence must preserve point counts".into());
                }
            }
            for path in [&frame.outline, &frame.outline_from, &frame.outline_to]
                .into_iter()
                .chain(&frame.details)
                .chain(&frame.details_forward)
                .chain(&frame.details_backward)
            {
                if path.len() < 2 || path.iter().flatten().any(|value| !value.is_finite()) {
                    return Err("outline paths must contain finite points".into());
                }
            }
        }
        Ok(clip)
    }

    fn frame_at(&self, seconds: f64) -> (&OutlineFrame, &OutlineFrame, f32) {
        let phase = seconds.rem_euclid(self.duration_seconds);
        let index = self
            .frames
            .partition_point(|frame| frame.seconds <= phase)
            .saturating_sub(1);
        let current = &self.frames[index];
        let next = &self.frames[(index + 1) % self.frames.len()];
        let end = if index + 1 == self.frames.len() {
            self.duration_seconds
        } else {
            next.seconds
        };
        let alpha = ((phase - current.seconds) / (end - current.seconds)) as f32;
        (current, next, alpha)
    }

    fn beat_target_at(&self, seconds: f64) -> Vec2 {
        let (current, next, alpha) = self.frame_at(seconds);
        Vec2::from_array(current.beat_target).lerp(Vec2::from_array(next.beat_target), alpha)
    }
}

fn interpolate_path<'a>(
    from: &'a [[f32; 2]],
    to: &'a [[f32; 2]],
    alpha: f32,
) -> impl Iterator<Item = Vec2> + 'a {
    from.iter()
        .zip(to)
        .map(move |(a, b)| Vec2::from_array(*a).lerp(Vec2::from_array(*b), alpha))
}

/// A clock in musical beats, accumulated from actual audio playhead movement.
/// Changing BPM changes speed continuously instead of jumping to a different pose.
#[derive(Component, Default)]
struct OutlineDancer {
    song: Option<Entity>,
    last_position: f64,
    beats: f64,
    clock_started: bool,
}

impl OutlineDancer {
    fn seek_to(&mut self, song: Entity, seconds: f64, playback: Option<&MidiPlayback>) {
        self.song = Some(song);
        self.last_position = seconds;
        self.beats = playback.map_or(seconds * 2.0, |clock| clock.beats_at_seconds(seconds));
        self.clock_started = false;
    }

    #[cfg(test)]
    fn advance(
        &mut self,
        song: Option<Entity>,
        position: Option<f64>,
        bpm: f64,
        delta: f64,
        playing: bool,
    ) {
        self.advance_with(
            song,
            position,
            (bpm, None, 1.0),
            delta,
            playing,
            &DancerVisualSettings::default(),
        );
    }
    fn advance_with(
        &mut self,
        song: Option<Entity>,
        position: Option<f64>,
        tempo: (f64, Option<&MidiPlayback>, f64),
        delta: f64,
        playing: bool,
        settings: &DancerVisualSettings,
    ) {
        if song != self.song {
            self.song = song;
            self.last_position = 0.0;
            self.clock_started = false;
            // Freeze the final pose at completion; a newly selected song starts from zero.
            if song.is_some() {
                self.beats = 0.0;
            }
        }
        let Some(mut position) = position
            .filter(|value| value.is_finite())
            .map(|value| value.max(0.0))
        else {
            return; // No sampler, a paused song, or visual pre-roll: keep the pose still.
        };
        if !playing {
            return;
        }
        // Audio playheads arrive at buffer boundaries. Smooth that clock at render
        // frequency while remaining anchored to audio; long frame stalls catch up directly.
        if self.clock_started && delta > 0.0 && delta < settings.smoothing_frame_limit {
            let predicted = self.last_position + delta * tempo.2;
            position = predicted
                + (position - predicted)
                    * (1.0 - (-delta / settings.clock_correction_seconds).exp());
        }
        let (bpm, playback, _) = tempo;
        if bpm.is_finite() && bpm > 0.0 {
            self.beats += playback.map_or(
                (position - self.last_position).max(0.0) * bpm / 60.0,
                |clock| {
                    (clock.beats_at_seconds(position) - clock.beats_at_seconds(self.last_position))
                        .max(0.0)
                },
            );
        }
        self.last_position = position.max(self.last_position);
        self.clock_started = true;
    }

    fn source_seconds(&self, source_bpm: f64) -> f64 {
        self.beats * 60.0 / source_bpm
    }
}

fn spawn_dancer(mut commands: Commands, mut configs: ResMut<GizmoConfigStore>) {
    let (config, _) = configs.config_mut::<DancerGizmos>();
    config.render_layers = RenderLayers::layer(1);
    config.line.width = 2.5;
    commands.spawn((
        Name::new("BPM-synchronized outline dancer"),
        OutlineDancer::default(),
    ));
}

fn apply_stroke_settings(settings: Res<VisualSettings>, mut configs: ResMut<GizmoConfigStore>) {
    if !settings.is_changed() {
        return;
    }
    if configs.config::<DancerGizmos>().0.line.width != settings.dancer_stroke_width {
        configs.config_mut::<DancerGizmos>().0.line.width = settings.dancer_stroke_width;
    }
}

fn reset_on_seek(
    mut seeks: MessageReader<MidiSeekEvent>,
    player: Res<MusicPlayer>,
    clocks: Query<&MidiPlayback>,
    mut dancers: Query<&mut OutlineDancer>,
    mut flash: ResMut<BassFlash>,
) {
    for seek in seeks
        .read()
        .filter(|seek| Some(seek.song) == player.song_entity())
    {
        for mut dancer in &mut dancers {
            dancer.seek_to(seek.song, seek.seconds, clocks.get(seek.song).ok());
        }
        flash.envelope = 0.0;
    }
}

fn advance_dancer(
    player: Res<MusicPlayer>,
    clocks: Query<&MidiPlayback>,
    audio: SongAudio,
    mut dancers: Query<&mut OutlineDancer>,
    time: Res<Time<Real>>,
    settings: Res<VisualSettings>,
) {
    let song = player.song_entity();
    let sampler_position = song.and_then(|entity| audio.position_seconds(entity));
    let position = song
        .and_then(|entity| clocks.get(entity).ok())
        .and_then(MidiPlayback::position_seconds)
        // MIDI-backed playback includes a pre-roll; otherwise read audio directly.
        .or(sampler_position);
    let bpm = player.tempo().map_or(120.0, |(bpm, _)| bpm);
    let playing = !player.is_paused() && sampler_position.is_some();
    for mut dancer in &mut dancers {
        dancer.advance_with(
            song,
            position,
            (
                bpm,
                song.and_then(|entity| clocks.get(entity).ok()),
                player.playback_speed(),
            ),
            time.delta_secs_f64(),
            playing,
            &settings.dancer,
        );
    }
}

fn update_beat_target(
    clip: Res<OutlineClip>,
    dancers: Query<&OutlineDancer>,
    mut target: ResMut<DancerBeatTarget>,
) {
    if let Ok(dancer) = dancers.single() {
        target.point = clip.beat_target_at(dancer.source_seconds(clip.source_bpm));
    }
}

fn update_bass_flash(
    player: Res<MusicPlayer>,
    mut hits: MessageReader<MidiNoteEvent>,
    time: Res<Time<Real>>,
    mut flash: ResMut<BassFlash>,
    settings: Res<VisualSettings>,
) {
    let song = player.song_entity();
    if flash.song != song {
        flash.song = song;
        flash.envelope = 0.0;
    }
    if !player.is_paused() {
        flash.decay(time.delta_secs() * player.playback_speed() as f32);
    }
    for note in hits.read() {
        if Some(note.song) == song
            && note.kind == NoteKind::On
            && is_bass_with(note, settings.shapes.bass_cutoff)
        {
            flash.hit_with(note.velocity, &settings.dancer);
        }
    }
}

fn draw_dancer(
    mut gizmos: Gizmos<DancerGizmos>,
    clip: Res<OutlineClip>,
    windows: Query<&Window, With<PrimaryWindow>>,
    dancers: Query<&OutlineDancer>,
    settings: Res<VisualSettings>,
    flash: Res<BassFlash>,
    palette: Res<ScenePalette>,
) {
    if !settings.dancer.enabled {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let height = dancer_height(
        Vec2::new(window.width(), window.height()),
        clip.aspect_ratio,
        &settings.dancer,
    );
    for dancer in &dancers {
        let (pose, next, alpha) = clip.frame_at(dancer.source_seconds(clip.source_bpm));
        // Reuse the linear conversion across all of the interior strokes too.
        let color = flash.color_with(*palette, &settings).to_linear();
        gizmos.linestrip_2d(
            interpolate_path(&pose.outline_from, &pose.outline_to, alpha)
                .map(|point| point * height),
            color,
        );
        if settings.dancer.full_outline {
            // Advect both drawings with video motion and blend strokes that appear or
            // disappear under occlusion, rather than switching the details abruptly.
            for (path, forward) in pose.details.iter().zip(&pose.details_forward) {
                gizmos.linestrip_2d(
                    interpolate_path(path, forward, alpha).map(|point| point * height),
                    color.with_alpha(1.0 - alpha),
                );
            }
            for (backward, path) in next.details_backward.iter().zip(&next.details) {
                gizmos.linestrip_2d(
                    interpolate_path(backward, path, alpha).map(|point| point * height),
                    color.with_alpha(alpha),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    #[ignore = "opens a native window and requires a working display/GPU"]
    fn native_rings_spawn_at_interpolated_dancer_targets() {
        use crate::{
            bloom::SceneBloomPlugin,
            midi_playback::MidiNoteApproachEvent,
            note_outline::{NoteOutline, OutlineShape},
            visualizer::VisualizerPlugin,
        };
        use bevy::{
            render::view::screenshot::{Screenshot, ScreenshotCaptured},
            winit::WinitPlugin,
        };
        use std::time::{Duration, Instant};

        const PHASES: [f64; 8] = [0.045, 0.9, 3.645, 7.695, 0.0, 1.8, 4.5, 1.35];
        #[derive(Resource)]
        struct Smoke {
            song: Entity,
            phase: usize,
            frames: usize,
            pending: bool,
            started: Instant,
            changed: Instant,
            directory: std::path::PathBuf,
        }
        #[derive(bevy::ecs::system::SystemParam)]
        struct NoteMessages<'w> {
            hits: MessageWriter<'w, MidiNoteEvent>,
            approaches: MessageWriter<'w, MidiNoteApproachEvent>,
        }
        fn configure_smoke_settings(
            smoke: Res<Smoke>,
            mut settings: ResMut<VisualSettings>,
            mut clocks: Query<&mut MidiPlayback>,
        ) {
            settings.shapes.bass_spawn_fraction =
                [0.25, 1.0, 0.0, 0.75, 0.5, 0.5, 0.5, 0.75][smoke.phase.min(PHASES.len() - 1)];
            settings.shapes.bass_spawn_circle_enabled = (3..=5).contains(&smoke.phase);
            settings.shapes.bass_spawn_circle_radius = if smoke.phase >= 5 {
                80.0
            } else if smoke.phase == 4 {
                180.0
            } else {
                150.0
            };
            settings.shapes.show_bass_spawn_point = !matches!(smoke.phase, 1 | 3);
            settings.dancer.enabled = smoke.phase != 3;
            // The foot target is close to the bottom edge. Keep its ring alive
            // beyond a 300px radius, as a centered ring would be at this age.
            clocks.single_mut().unwrap().set_test_position(
                PHASES[smoke.phase.min(PHASES.len() - 1)]
                    + if smoke.phase == 1 { 0.3 } else { 0.0 },
            );
        }
        fn drive(
            mut commands: Commands,
            mut smoke: ResMut<Smoke>,
            mut dancers: Query<&mut OutlineDancer>,
            outlines: Query<Entity, With<NoteOutline>>,
            mut notes: NoteMessages,
            mut window: Single<&mut Window>,
            mut exit: MessageWriter<AppExit>,
        ) {
            assert!(
                smoke.started.elapsed() < Duration::from_secs(45),
                "target capture timed out"
            );
            if smoke.phase == PHASES.len() {
                exit.write(AppExit::Success);
                return;
            }
            for mut dancer in &mut dancers {
                dancer.beats = PHASES[smoke.phase] * 2.0;
            }
            if smoke.frames == 0 {
                if smoke.phase == 4 {
                    window.resize_constraints = bevy::window::WindowResizeConstraints {
                        min_width: 600.0,
                        max_width: 600.0,
                        min_height: 900.0,
                        max_height: 900.0,
                    };
                    window.resolution.set(600.0, 900.0);
                }
                for entity in &outlines {
                    commands.entity(entity).despawn();
                }
            }
            // Let native DPI/window-size acknowledgements settle before capturing
            // a fixed origin; active rings intentionally do not follow later resizes.
            if smoke.frames == 60 {
                for (key, channel) in [(36, 0), (42, crate::midi::DRUM_CHANNEL)] {
                    notes.hits.write(MidiNoteEvent {
                        song: smoke.song,
                        seconds: PHASES[smoke.phase],
                        approach_seconds: PHASES[smoke.phase] - 0.5,
                        end_seconds: None,
                        track: 0,
                        channel,
                        key,
                        velocity: 127,
                        kind: NoteKind::On,
                    });
                }
                let triangle_onset =
                    PHASES[smoke.phase] + if smoke.phase == 7 { 0.25 } else { 0.0 };
                notes.approaches.write(MidiNoteApproachEvent(MidiNoteEvent {
                    song: smoke.song,
                    seconds: triangle_onset,
                    approach_seconds: triangle_onset - 0.5,
                    end_seconds: None,
                    track: 0,
                    channel: 0,
                    key: 72,
                    velocity: 127,
                    kind: NoteKind::On,
                }));
            }
            smoke.frames += 1;
            let delay = if smoke.phase == 0 { 3.0 } else { 0.6 };
            if smoke.frames >= 90 && !smoke.pending && smoke.changed.elapsed().as_secs_f32() > delay
            {
                smoke.pending = true;
                commands
                    .spawn(Screenshot::primary_window())
                    .observe(capture);
            }
        }
        fn capture(
            event: On<ScreenshotCaptured>,
            mut smoke: ResMut<Smoke>,
            target: Res<DancerBeatTarget>,
            settings: Res<VisualSettings>,
            window: Single<&Window>,
            outlines: Query<(&NoteOutline, &Transform)>,
            clip: Res<OutlineClip>,
        ) {
            let size = Vec2::new(window.width(), window.height());
            let endpoint = target.position(size, &settings.dancer);
            let expected = if settings.shapes.bass_spawn_circle_enabled {
                endpoint.normalize_or(Vec2::X) * settings.shapes.bass_spawn_circle_radius
            } else {
                endpoint * settings.shapes.bass_spawn_fraction
            };
            let rings: Vec<_> = outlines
                .iter()
                .filter(|(outline, _)| matches!(outline.shape, OutlineShape::Bass(_)))
                .collect();
            assert_eq!(rings.len(), 2);
            let radius = rings[0].1.scale.x;
            if smoke.phase == 1 {
                assert!(
                    radius > 300.0,
                    "off-center ring should expand past the nearby edge"
                );
            }
            for (_, transform) in rings {
                assert!(
                    transform.translation.truncate().abs_diff_eq(expected, 1e-4),
                    "phase {}: ring {:?}, target {expected:?}, window {size:?}",
                    smoke.phase,
                    transform.translation
                );
            }
            if smoke.phase == 7 {
                let future = clip
                    .target_at_beats((PHASES[smoke.phase] + 0.25) * 2.0)
                    .position(size, &settings.dancer)
                    * settings.shapes.bass_spawn_fraction;
                let edge = Vec2::new(size.x * 0.5, 0.0);
                let position =
                    edge.lerp(future, settings.shapes.incoming_movement_curve.sample(0.5));
                let triangles: Vec<_> = outlines
                    .iter()
                    .filter(|(outline, _)| outline.shape == OutlineShape::ApproachTriangle)
                    .collect();
                assert_eq!(triangles.len(), 1);
                assert!(
                    triangles[0]
                        .1
                        .translation
                        .truncate()
                        .abs_diff_eq(position, 1e-3),
                    "incoming triangle must follow its predicted destination"
                );
                assert!(
                    (triangles[0].1.rotation * Vec3::X)
                        .truncate()
                        .dot((future - edge).normalize())
                        > 0.9999
                );
            } else if smoke.phase != 1 {
                let triangles: Vec<_> = outlines
                    .iter()
                    .filter(|(outline, _)| outline.shape == OutlineShape::OutgoingTriangle)
                    .collect();
                assert_eq!(triangles.len(), 1);
                assert!(
                    triangles[0]
                        .1
                        .translation
                        .truncate()
                        .abs_diff_eq(expected, 1e-4),
                    "triangle and rings must meet at the predicted hit point"
                );
            }
            let image = event.image.clone().try_into_dynamic().unwrap().to_rgb8();
            let scale = Vec2::new(image.width() as f32, image.height() as f32) / size;
            if settings.shapes.show_bass_spawn_point {
                let pixel = Vec2::new(size.x * 0.5 + expected.x, size.y * 0.5 - expected.y) * scale;
                let [r, g, b] = image
                    .get_pixel(pixel.x.round() as u32, pixel.y.round() as u32)
                    .0;
                assert!(
                    r > 200 && g < 30 && b < 30,
                    "spawn dot must be red: {r},{g},{b}"
                );
            }
            // The full guide remains visible even at 0% or 100%; sample both
            // ends away from the dot, including phases where the guide is off.
            for fraction in [0.1, 0.9] {
                let world = target.position(size, &settings.dancer) * fraction;
                let pixel = Vec2::new(size.x * 0.5 + world.x, size.y * 0.5 - world.y) * scale;
                let [r, g, b] = image
                    .get_pixel(pixel.x.round() as u32, pixel.y.round() as u32)
                    .0;
                assert_eq!(
                    r > 160 && g < 60 && b < 60,
                    settings.shapes.show_bass_spawn_point,
                    "interpolation line visibility at phase {}, fraction {fraction}: {r},{g},{b}",
                    smoke.phase
                );
            }
            // Equal logical radii along both axes verify a circular guide in
            // landscape and portrait, including live radius/visibility changes.
            for direction in [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y] {
                let world = direction * settings.shapes.bass_spawn_circle_radius;
                let pixel = Vec2::new(size.x * 0.5 + world.x, size.y * 0.5 - world.y) * scale;
                let [r, g, b] = image
                    .get_pixel(pixel.x.round() as u32, pixel.y.round() as u32)
                    .0;
                assert_eq!(
                    r > 160 && g < 60 && b < 60,
                    settings.shapes.show_bass_spawn_point
                        && settings.shapes.bass_spawn_circle_enabled,
                    "circle guide at phase {}, direction {direction:?}: {r},{g},{b}",
                    smoke.phase
                );
            }
            // Probe the actual rendered bass circle at all four cardinal points.
            let mut probes = 0;
            for direction in [Vec2::X, Vec2::NEG_X, Vec2::Y, Vec2::NEG_Y] {
                let world = expected + direction * radius;
                let pixel = Vec2::new(size.x * 0.5 + world.x, size.y * 0.5 - world.y) * scale;
                if pixel.x < 0.0
                    || pixel.y < 0.0
                    || pixel.x >= image.width() as f32 - 1.0
                    || pixel.y >= image.height() as f32 - 1.0
                {
                    continue;
                }
                probes += 1;
                let [r, g, b] = image
                    .get_pixel(pixel.x.round() as u32, pixel.y.round() as u32)
                    .0;
                assert!(
                    r > 100 && u16::from(r) + u16::from(g) + u16::from(b) > 250,
                    "missing ring at {pixel:?}, phase {}: {r},{g},{b}",
                    smoke.phase
                );
            }
            assert!(
                probes >= 2,
                "the offscreen portion must leave a visible expanding ring"
            );
            image
                .save(smoke.directory.join(format!("target-{}.png", smoke.phase)))
                .unwrap();
            smoke.phase += 1;
            smoke.frames = 0;
            smoke.pending = false;
            smoke.changed = Instant::now();
        }
        let mut app = App::new();
        app.add_plugins((
            DefaultPlugins
                .build()
                .disable::<bevy::pbr::PbrPlugin>()
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Oscili dancer target verification".into(),
                        resolution: (1000, 720).into(),
                        resize_constraints: bevy::window::WindowResizeConstraints {
                            min_width: 1000.0,
                            max_width: 1000.0,
                            min_height: 720.0,
                            max_height: 720.0,
                        },
                        ..default()
                    }),
                    ..default()
                })
                .set(WinitPlugin {
                    run_on_any_thread: true,
                }),
            bevy_egui::EguiPlugin::default(),
        ))
        .insert_resource(ClearColor(Color::BLACK))
        .insert_resource(bevy::winit::WinitSettings::continuous())
        .init_resource::<MusicPlayer>()
        .init_resource::<VisualSettings>()
        .add_message::<MidiSeekEvent>()
        .add_message::<MidiNoteEvent>()
        .add_message::<MidiNoteApproachEvent>()
        .add_plugins((SceneBloomPlugin, VisualizerPlugin, DancerPlugin))
        .add_systems(bevy_egui::EguiPrimaryContextPass, || {})
        .add_systems(
            Update,
            (configure_smoke_settings, drive)
                .chain()
                .before(DancerPoseSystems),
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .bloom_amount = 0.0;
        let mut playback = MidiPlayback::new(default());
        playback.set_test_position(0.0);
        let song = app.world_mut().spawn(playback).id();
        let directory =
            std::env::temp_dir().join(format!("oscili-dancer-targets-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        app.insert_resource(Smoke {
            song,
            phase: 0,
            frames: 0,
            pending: false,
            started: Instant::now(),
            changed: Instant::now(),
            directory: directory.clone(),
        });
        assert_eq!(app.run(), AppExit::Success);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), PHASES.len());
        println!("Dancer/ring captures: {}", directory.display());
    }

    #[test]
    fn seeking_restores_absolute_dance_phase_across_tempos_in_both_directions() {
        let song = Entity::from_bits(1);
        let playback = MidiPlayback::new(crate::midi::MidiSequence::with_test_tempos(&[
            (0.0, 120.0),
            (1.0, 60.0),
        ]));
        let mut dancer = OutlineDancer::default();
        dancer.seek_to(song, 3.0, Some(&playback));
        assert_eq!(dancer.beats, 4.0);
        dancer.advance_with(
            Some(song),
            Some(3.1),
            (60.0, Some(&playback), 1.0),
            0.1,
            true,
            &DancerVisualSettings::default(),
        );
        assert!((dancer.beats - 4.1).abs() < 1e-10);
        dancer.seek_to(song, 0.25, Some(&playback));
        dancer.advance_with(
            Some(song),
            Some(0.3),
            (120.0, Some(&playback), 1.0),
            0.05,
            false,
            &DancerVisualSettings::default(),
        );
        assert_eq!(dancer.beats, 0.5); // A paused seek displays its new pose immediately.
        dancer.advance_with(
            Some(song),
            Some(0.3),
            (120.0, Some(&playback), 1.0),
            0.05,
            true,
            &DancerVisualSettings::default(),
        );
        assert!((dancer.beats - 0.6).abs() < 1e-10);
        dancer.seek_to(song, 2.0, None);
        assert_eq!(dancer.beats, 4.0); // Audio-only fallback.
    }

    #[test]
    fn dancer_settings_update_the_outline_without_restarting_the_pose_or_flash() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_gizmo_group::<DancerGizmos>();
        let entity = app
            .world_mut()
            .spawn(OutlineDancer {
                beats: 3.0,
                ..default()
            })
            .id();
        {
            let mut s = app.world_mut().resource_mut::<VisualSettings>();
            s.dancer.full_outline = true;
            s.dancer.min_height = 500.0;
            s.dancer_stroke_width = 6.0;
        }
        app.world_mut()
            .run_system_once(apply_stroke_settings)
            .unwrap();
        assert_eq!(
            app.world()
                .resource::<GizmoConfigStore>()
                .config::<DancerGizmos>()
                .0
                .line
                .width,
            6.0
        );
        assert_eq!(app.world().get::<OutlineDancer>(entity).unwrap().beats, 3.0);
        let mut flash = BassFlash::default();
        flash.hit(127);
        let mut settings = app.world().resource::<VisualSettings>().clone();
        settings.dancer.flash_decay_seconds = 9.0;
        settings.dancer.flash_headroom = 0.0;
        let color = flash.color_with(ScenePalette::Neon, &settings).to_srgba();
        assert!(
            color.red.abs() < 0.0001
                && (color.green - 229.0 / 255.0).abs() < 0.0001
                && (color.blue - 1.0).abs() < 0.0001,
            "baseline color: {color:?}"
        );
        settings.dancer.flash_headroom = 0.8;
        settings.dancer.flash_floor = 0.0;
        settings.dancer.flash_velocity_gain = 0.0;
        assert_eq!(
            flash.color_with(ScenePalette::Neon, &settings).to_srgba(),
            color
        );
        flash.decay(0.23);
        assert!((flash.envelope - 0.36787945).abs() < 0.00001);
    }

    fn clip() -> OutlineClip {
        OutlineClip::from_json(include_str!("../assets/animations/anime-dancing.json")).unwrap()
    }

    #[test]
    fn beat_target_interpolates_all_frames_and_the_loop_with_the_drawn_pose_scale() {
        let clip = clip();
        for (index, frame) in clip.frames.iter().enumerate() {
            let next = &clip.frames[(index + 1) % clip.frames.len()];
            let end = if index + 1 == clip.frames.len() {
                clip.duration_seconds
            } else {
                next.seconds
            };
            let from = Vec2::from_array(frame.beat_target);
            let to = Vec2::from_array(next.beat_target);
            assert!(clip.beat_target_at(frame.seconds).abs_diff_eq(from, 1e-5));
            let point = clip.beat_target_at((frame.seconds + end) * 0.5);
            assert!(point.abs_diff_eq((from + to) * 0.5, 1e-5));
            let target = DancerBeatTarget {
                point,
                aspect_ratio: clip.aspect_ratio,
            };
            for (size, expected_height) in [
                (Vec2::new(1280.0, 720.0), 720.0 * 0.72),
                (Vec2::new(500.0, 1000.0), 500.0 * 0.86 / clip.aspect_ratio),
                (Vec2::splat(200.0), 400.0),
            ] {
                assert!(
                    target
                        .position(size, &DancerVisualSettings::default())
                        .abs_diff_eq(point * expected_height, 1e-4)
                );
            }
        }
        assert_eq!(
            clip.beat_target_at(clip.duration_seconds),
            clip.beat_target_at(0.0)
        );
    }

    #[test]
    fn beat_target_follows_hidden_paused_seeked_and_completed_dance_poses() {
        let clip = clip();
        let first = clip.beat_target_at(0.0);
        let destination = clip.beat_target_at(1.35);
        let mut app = App::new();
        app.insert_resource(DancerBeatTarget {
            point: first,
            aspect_ratio: clip.aspect_ratio,
        })
        .insert_resource(clip)
        .init_resource::<VisualSettings>();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .dancer
            .enabled = false;
        let song = Entity::from_bits(1);
        let mut dancer = OutlineDancer::default();
        dancer.seek_to(song, 1.35, None);
        let entity = app.world_mut().spawn(dancer).id();
        app.world_mut().run_system_once(update_beat_target).unwrap();
        assert!(
            app.world()
                .resource::<DancerBeatTarget>()
                .point
                .abs_diff_eq(destination, 1e-5)
        );
        for current_song in [Some(song), None] {
            app.world_mut()
                .get_mut::<OutlineDancer>(entity)
                .unwrap()
                .advance(current_song, Some(2.0), 120.0, 0.1, false);
            app.world_mut().run_system_once(update_beat_target).unwrap();
            assert!(
                app.world()
                    .resource::<DancerBeatTarget>()
                    .point
                    .abs_diff_eq(destination, 1e-5)
            );
        }
    }

    #[test]
    fn missing_or_invalid_beat_targets_are_rejected() {
        let original: serde_json::Value =
            serde_json::from_str(include_str!("../assets/animations/anime-dancing.json")).unwrap();
        for value in [
            serde_json::Value::Null,
            serde_json::json!([0.0]),
            serde_json::json!([0.0, "bad"]),
        ] {
            let mut invalid = original.clone();
            invalid["frames"][0]["beat_target"] = value;
            assert!(OutlineClip::from_json(&invalid.to_string()).is_err());
        }
        let mut missing = original;
        missing["frames"][0]
            .as_object_mut()
            .unwrap()
            .remove("beat_target");
        assert!(OutlineClip::from_json(&missing.to_string()).is_err());
    }

    #[test]
    fn baked_asset_contains_every_source_pose_and_wraps_at_the_original_duration() {
        let clip = clip();
        assert_eq!(clip.frames.len(), 86);
        assert_eq!(clip.source_bpm, 120.0);
        assert_eq!(clip.duration_seconds, 7.74);
        for (index, pose) in clip.frames.iter().enumerate() {
            assert!((pose.seconds - index as f64 * 0.09).abs() < 1e-9);
            assert!(std::ptr::eq(clip.frame_at(pose.seconds).0, pose));
            assert!(!pose.details.is_empty());
        }
        assert_ne!(clip.frames[0].outline, clip.frames[1].outline);
        assert!(std::ptr::eq(clip.frame_at(7.739).0, &clip.frames[85]));
        assert!(std::ptr::eq(clip.frame_at(7.74).0, &clip.frames[0]));
    }

    #[test]
    fn every_transition_interpolates_and_joins_the_next_contour_including_the_loop() {
        use std::collections::HashSet;
        let clip = clip();
        let point_set = |points: &[[f32; 2]]| {
            points
                .iter()
                .map(|point| (point[0].to_bits(), point[1].to_bits()))
                .collect::<HashSet<_>>()
        };
        for (index, frame) in clip.frames.iter().enumerate() {
            let next = &clip.frames[(index + 1) % clip.frames.len()];
            assert_eq!(point_set(&frame.outline_to), point_set(&next.outline_from));
            let end = if index + 1 == clip.frames.len() {
                clip.duration_seconds
            } else {
                next.seconds
            };
            let (sample, _, alpha) = clip.frame_at((frame.seconds + end) * 0.5);
            assert!(std::ptr::eq(sample, frame));
            assert!((alpha - 0.5).abs() < 1e-5);
            for ((midpoint, from), to) in
                interpolate_path(&frame.outline_from, &frame.outline_to, alpha)
                    .zip(&frame.outline_from)
                    .zip(&frame.outline_to)
            {
                assert!(
                    (midpoint - (Vec2::from_array(*from) + Vec2::from_array(*to)) * 0.5).length()
                        < 1e-5
                );
            }
        }
        let (first, _, alpha) = clip.frame_at(1.0 / 120.0);
        let (second, _, next_alpha) = clip.frame_at(2.0 / 120.0);
        assert!(std::ptr::eq(first, second));
        assert!(next_alpha > alpha);
    }

    #[test]
    fn palette_baseline_brightens_in_okhsl_on_bass_then_returns_without_changing_hue() {
        let mut flash = BassFlash::default();
        let convert = |color: Color| {
            let rgb = color.to_srgba();
            Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue))
        };
        let base: Okhsl<f32> = convert(flash.color(ScenePalette::Neon));
        flash.hit(127);
        let bright: Okhsl<f32> = convert(flash.color(ScenePalette::Neon));
        assert!(bright.lightness > base.lightness);
        assert!(
            (bright.hue.into_positive_degrees() - base.hue.into_positive_degrees()).abs() < 0.01
        );
        assert!((bright.saturation - base.saturation).abs() < 0.001);
        flash.decay(2.0);
        let faded: Okhsl<f32> = convert(flash.color(ScenePalette::Neon));
        assert!((faded.lightness - base.lightness).abs() < 0.0001);
        assert!(!DancerVisualSettings::default().full_outline);
    }

    #[test]
    fn dancer_uses_each_complete_primary_color_and_bass_flashes_have_headroom() {
        let convert = |color: Color| {
            let rgb = color.to_srgba();
            Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue))
        };
        for palette in ScenePalette::ALL {
            let mut flash = BassFlash::default();
            let reference = palette.primary_srgb();
            let baseline = flash.color(palette).to_srgba();
            assert!((baseline.red - reference.red).abs() < 1e-4);
            assert!((baseline.green - reference.green).abs() < 1e-4);
            assert!((baseline.blue - reference.blue).abs() < 1e-4);
            let reference: Okhsl<f32> = Okhsl::from_color(reference);
            flash.hit(127);
            let bright: Okhsl<f32> = convert(flash.color(palette));
            assert!(bright.lightness > reference.lightness);
            assert!(bright.lightness < 1.0);
            assert!((bright.saturation - reference.saturation).abs() < 0.001);
            assert!(
                (bright.hue.into_positive_degrees() - reference.hue.into_positive_degrees()).abs()
                    < 0.01
            );
        }
    }

    #[test]
    fn animation_clock_advances_each_render_frame_between_audio_buffer_updates() {
        let mut dancer = OutlineDancer::default();
        let song = Some(Entity::PLACEHOLDER);
        dancer.advance(song, Some(0.0), 120.0, 0.0, true);
        let mut previous = 0.0;
        for frame in 1..=120 {
            let now = f64::from(frame) / 120.0;
            let raw = (now / 0.05).floor() * 0.05;
            dancer.advance(song, Some(raw), 120.0, 1.0 / 120.0, true);
            let rendered = dancer.source_seconds(120.0);
            assert!(rendered > previous, "frame {frame} did not animate");
            assert!((rendered - now).abs() < 0.05);
            previous = rendered;
        }
        dancer.advance(song, Some(1.0), 120.0, 1.0 / 120.0, false);
        assert_eq!(dancer.source_seconds(120.0), previous);
    }

    #[test]
    fn dancer_smoothing_predicts_source_time_at_the_playback_speed() {
        for speed in [0.25, 0.5, 1.0, 2.0] {
            let mut dancer = OutlineDancer::default();
            let settings = DancerVisualSettings::default();
            let song = Some(Entity::PLACEHOLDER);
            dancer.advance_with(song, Some(0.0), (120.0, None, speed), 0.0, true, &settings);
            let mut previous = 0.0;
            for frame in 1..=120 {
                let wall_seconds = f64::from(frame) / 120.0;
                let raw_position = (wall_seconds / 0.05).floor() * 0.05 * speed;
                dancer.advance_with(
                    song,
                    Some(raw_position),
                    (120.0, None, speed),
                    1.0 / 120.0,
                    true,
                    &settings,
                );
                let rendered = dancer.source_seconds(120.0);
                assert!(rendered > previous);
                assert!((rendered - wall_seconds * speed).abs() < 0.05 * speed);
                previous = rendered;
            }
            dancer.advance_with(
                song,
                Some(speed),
                (120.0, None, speed),
                1.0,
                false,
                &settings,
            );
            assert_eq!(dancer.source_seconds(120.0), previous);
        }
    }

    #[test]
    fn audio_bpm_scales_dance_speed_without_jumping_when_bpm_changes() {
        for (bpm, expected) in [(60.0, 0.5), (120.0, 1.0), (180.0, 1.5), (240.0, 2.0)] {
            let mut dancer = OutlineDancer::default();
            dancer.advance(Some(Entity::PLACEHOLDER), Some(1.0), bpm, 1.0, true);
            assert_eq!(dancer.source_seconds(120.0), expected);
        }
        let mut dancer = OutlineDancer::default();
        let song = Some(Entity::PLACEHOLDER);
        dancer.advance(song, Some(1.0), 120.0, 1.0, true);
        dancer.advance(song, Some(1.0), 240.0, 0.0, true);
        assert_eq!(dancer.source_seconds(120.0), 1.0);
        dancer.advance(song, Some(1.5), 240.0, 0.5, true);
        assert_eq!(dancer.source_seconds(120.0), 2.0);
    }

    #[test]
    fn dancer_counts_all_tempo_segments_when_a_frame_crosses_multiple_changes() {
        use crate::midi::{MergedTempoMap, MidiSequence, merge_transcriptions};
        let map = MergedTempoMap::from_beats(&[0.0, 0.5, 0.8, 1.3]).unwrap();
        let bytes = merge_transcriptions(&[], &[], &map, &[]).unwrap();
        let playback = MidiPlayback::new(MidiSequence::parse(&bytes).unwrap());
        let mut dancer = OutlineDancer::default();
        let song = Some(Entity::PLACEHOLDER);
        let settings = DancerVisualSettings::default();
        dancer.advance_with(
            song,
            Some(0.4),
            (120.0, Some(&playback), 1.0),
            0.4,
            true,
            &settings,
        );
        dancer.advance_with(
            song,
            Some(1.05),
            (120.0, Some(&playback), 1.0),
            0.65,
            true,
            &settings,
        );
        assert!((dancer.beats - 2.5).abs() < 1e-9);
        dancer.advance_with(
            song,
            Some(1.05),
            (120.0, Some(&playback), 1.0),
            1.0,
            false,
            &settings,
        );
        assert!((dancer.beats - 2.5).abs() < 1e-9);
    }

    #[test]
    fn pre_roll_pauses_hitches_song_replacement_and_completion_follow_the_audio() {
        let song = Some(Entity::PLACEHOLDER);
        let mut dancer = OutlineDancer::default();
        dancer.advance(song, Some(-0.5), 120.0, 0.1, false);
        assert_eq!(dancer.beats, 0.0);
        dancer.advance(song, Some(0.25), 120.0, 0.25, true);
        dancer.advance(song, None, 120.0, 1.0, false);
        assert_eq!(dancer.beats, 0.5);
        dancer.advance(song, Some(2.0), 120.0, 1.75, true); // Catch up after a slow frame.
        assert_eq!(dancer.beats, 4.0);
        dancer.advance(None, None, 120.0, 1.0, false);
        assert_eq!(dancer.beats, 4.0);
        let replacement = Some(World::new().spawn_empty().id());
        dancer.advance(replacement, Some(0.0), 180.0, 0.0, true);
        assert_eq!(dancer.beats, 0.0);
    }
}
