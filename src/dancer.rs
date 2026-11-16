//! Vector poses traced from the source video, played against the song's audio clock.

use bevy::{
    camera::visibility::RenderLayers, gizmos::config::GizmoConfigGroup, prelude::*,
    window::PrimaryWindow,
};
use bevy_seedling::pool::Sampler;
use palette::{FromColor, Okhsl, Srgb};
use serde::Deserialize;

use crate::{
    midi::NoteKind,
    midi_playback::{MidiNoteEvent, MidiPlayback, MidiPlaybackSystems},
    player::MusicPlayer,
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::VisualSettings,
    visualizer::is_bass,
};

/// Minimum dancer height in logical pixels, even when the window is smaller.
const MIN_DANCER_HEIGHT: f32 = 400.0;

pub struct DancerPlugin;

impl Plugin for DancerPlugin {
    fn build(&self, app: &mut App) {
        let clip = OutlineClip::from_json(include_str!("../assets/animations/anime-dancing.json"))
            .expect("embedded dancer keyframes must be valid");
        info!(
            "Loaded {} vector dance poses ({:.2}s at {:.0} BPM)",
            clip.frames.len(),
            clip.duration_seconds,
            clip.source_bpm
        );
        app.insert_resource(clip)
            .init_resource::<ScenePalette>()
            .init_resource::<DancerSettings>()
            .init_resource::<BassFlash>()
            .init_gizmo_group::<DancerGizmos>()
            .add_systems(Startup, spawn_dancer)
            .add_systems(
                Update,
                (
                    apply_stroke_settings,
                    advance_dancer,
                    update_bass_flash,
                    draw_dancer,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}

#[derive(Resource, Default)]
pub struct DancerSettings {
    pub full_outline: bool,
}

#[derive(Default, Reflect, GizmoConfigGroup)]
struct DancerGizmos;

#[derive(Resource, Default)]
struct BassFlash {
    song: Option<Entity>,
    strength: f32,
}

impl BassFlash {
    fn decay(&mut self, seconds: f32) {
        self.strength *= (-seconds / 0.23).exp();
    }

    fn hit(&mut self, velocity: u8) {
        self.strength = self.strength.max(0.3 + 0.7 * f32::from(velocity) / 127.0);
    }

    fn color(&self, palette: ScenePalette) -> Color {
        let mut color: Okhsl<f32> = Okhsl::from_color(palette.primary_srgb());
        // Preserve the palette's complete baseline color. Bright palettes still
        // have headroom to flash without a hard cap dimming their resting pose.
        color.lightness += (1.0 - color.lightness) * self.strength * 0.8;
        let rgb: Srgb<f32> = Srgb::from_color(color);
        Color::srgb(rgb.red, rgb.green, rgb.blue)
    }
}

#[derive(Deserialize, Resource)]
struct OutlineClip {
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
    outline: Vec<[f32; 2]>,
    details: Vec<Vec<[f32; 2]>>,
    outline_from: Vec<[f32; 2]>,
    outline_to: Vec<[f32; 2]>,
    details_forward: Vec<Vec<[f32; 2]>>,
    details_backward: Vec<Vec<[f32; 2]>>,
}

impl OutlineClip {
    fn from_json(json: &str) -> Result<Self, String> {
        let clip: Self = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if clip.version != 2 || clip.interpolation != "motion_guided_linear" {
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
    fn advance(
        &mut self,
        song: Option<Entity>,
        position: Option<f64>,
        bpm: f64,
        delta: f64,
        playing: bool,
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
        if self.clock_started && delta > 0.0 && delta < 0.1 {
            let predicted = self.last_position + delta;
            position = predicted + (position - predicted) * (1.0 - (-delta / 0.08).exp());
        }
        if bpm.is_finite() && bpm > 0.0 {
            self.beats += (position - self.last_position).max(0.0) * bpm / 60.0;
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
    configs.config_mut::<DancerGizmos>().0.line.width = settings.dancer_stroke_width;
}

fn advance_dancer(
    player: Res<MusicPlayer>,
    clocks: Query<(Option<&MidiPlayback>, Option<&Sampler>)>,
    mut dancers: Query<&mut OutlineDancer>,
    time: Res<Time<Real>>,
) {
    let song = player.song_entity();
    let position = song
        .and_then(|entity| clocks.get(entity).ok())
        .and_then(|(midi, sampler)| {
            // MIDI-backed playback includes a pre-roll; otherwise read audio directly.
            midi.and_then(MidiPlayback::position_seconds).or_else(|| {
                sampler
                    .filter(|sampler| sampler.is_playing())
                    .and_then(|sampler| sampler.try_playhead_seconds())
                    .map(|time| time.0)
            })
        });
    let bpm = player.tempo().map_or(120.0, |(bpm, _)| bpm);
    let playing = !player.is_paused()
        && song
            .and_then(|entity| clocks.get(entity).ok())
            .and_then(|(_, sampler)| sampler)
            .is_some_and(Sampler::is_playing);
    for mut dancer in &mut dancers {
        dancer.advance(song, position, bpm, time.delta_secs_f64(), playing);
    }
}

fn update_bass_flash(
    player: Res<MusicPlayer>,
    mut hits: MessageReader<MidiNoteEvent>,
    time: Res<Time<Real>>,
    mut flash: ResMut<BassFlash>,
) {
    let song = player.song_entity();
    if flash.song != song {
        flash.song = song;
        flash.strength = 0.0;
    }
    if !player.is_paused() {
        flash.decay(time.delta_secs());
    }
    for note in hits.read() {
        if Some(note.song) == song && note.kind == NoteKind::On && is_bass(note) {
            flash.hit(note.velocity);
        }
    }
}

fn draw_dancer(
    mut gizmos: Gizmos<DancerGizmos>,
    clip: Res<OutlineClip>,
    windows: Query<&Window, With<PrimaryWindow>>,
    dancers: Query<&OutlineDancer>,
    settings: Res<DancerSettings>,
    flash: Res<BassFlash>,
    palette: Res<ScenePalette>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let height = (window.height() * 0.72)
        .min(window.width() * 0.86 / clip.aspect_ratio)
        .max(MIN_DANCER_HEIGHT);
    for dancer in &dancers {
        let (pose, next, alpha) = clip.frame_at(dancer.source_seconds(clip.source_bpm));
        // Reuse the linear conversion across all of the interior strokes too.
        let color = flash.color(*palette).to_linear();
        gizmos.linestrip_2d(
            interpolate_path(&pose.outline_from, &pose.outline_to, alpha)
                .map(|point| point * height),
            color,
        );
        if settings.full_outline {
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

    fn clip() -> OutlineClip {
        OutlineClip::from_json(include_str!("../assets/animations/anime-dancing.json")).unwrap()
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
        assert!(!DancerSettings::default().full_outline);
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
