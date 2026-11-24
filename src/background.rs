//! Moving pitch-class regions reacting to the marked loudest stems, before scene bloom.

use bevy::{camera::visibility::RenderLayers, prelude::*, window::PrimaryWindow};
use palette::{FromColor, LinSrgb, Okhsl, Oklab, Srgb};
use std::collections::BTreeMap;

use crate::{
    midi::{DRUM_CHANNEL, NoteKind},
    midi_playback::{
        MidiNoteEvent, MidiPlayback, MidiPlaybackSystems, MidiSeekEvent, VisualBeatClock,
    },
    player::{MusicPlayer, PlaybackTime},
    scene_theme::{ScenePalette, SceneThemeSystems},
    settings::{BackgroundSettings, LayoutMode, VisualSettings},
};

mod render;

use render::{BackgroundFrame, BackgroundRenderPlugin, RegionUniforms};

pub struct PitchBackgroundPlugin;

#[cfg(all(test, target_os = "linux"))]
#[path = "visual_regression.rs"]
mod visual_regression;

impl Plugin for PitchBackgroundPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(BackgroundRenderPlugin)
            .init_resource::<VisualSettings>()
            .init_resource::<BackgroundSong>()
            .init_resource::<ScenePalette>()
            .add_systems(
                Update,
                (
                    reset_on_seek,
                    sync_background_song,
                    spawn_moving_notes,
                    animate_moving_notes,
                    composite_moving_notes,
                )
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}

const PITCH_CLASSES: usize = 12;
#[cfg(test)]
const TEST_NOTE_LIGHTNESS: f32 = 0.2;
/// Notes start fully opaque before their musical fade.
const BACKGROUND_NOTE_OPACITY: f32 = 1.0;
const EDGE_STEPS: usize = 64;

#[derive(Resource, Default)]
struct BackgroundSong(Option<Entity>);

fn sync_background_song(player: Res<MusicPlayer>, mut background: ResMut<BackgroundSong>) {
    // Retain the last song after completion so its notes can finish traveling.
    if let Some(song) = player.song_entity()
        && background.0 != Some(song)
    {
        background.0 = Some(song);
    }
}

fn reset_on_seek(
    mut seeks: MessageReader<MidiSeekEvent>,
    player: Res<MusicPlayer>,
    moving_notes: Query<Entity, With<MovingPitchNote>>,
    mut commands: Commands,
) {
    let mut sought = false;
    for seek in seeks.read() {
        sought |= Some(seek.song) == player.song_entity();
    }
    if sought {
        for entity in &moving_notes {
            commands.entity(entity).try_despawn();
        }
    }
}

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

/// Qualify against the original MIDI duration, then scale travel once at onset.
fn travel_duration(note: &MidiNoteEvent, settings: &BackgroundSettings) -> Option<f64> {
    let end = note.end_seconds?;
    let duration = end - note.seconds;
    let travel = duration * settings.duration_scale;
    (note.seconds.is_finite()
        && end.is_finite()
        && duration > 0.0
        && duration >= settings.min_note_seconds
        && travel.is_finite()
        && travel > 0.0)
        .then_some(travel)
}

#[derive(Component)]
struct MovingPitchNote {
    pitch: usize,
    song: Entity,
    onset: f64,
    clock: f64,
    duration_seconds: f64,
    fade_beats: f64,
    beat_clock: VisualBeatClock,
}

impl MovingPitchNote {
    #[cfg(test)]
    fn new(note: &MidiNoteEvent, playback: &MidiPlayback) -> Option<Self> {
        Self::with_settings(note, playback, &BackgroundSettings::default())
    }

    fn with_settings(
        note: &MidiNoteEvent,
        playback: &MidiPlayback,
        settings: &BackgroundSettings,
    ) -> Option<Self> {
        let duration_seconds = travel_duration(note, settings)?;
        let clock = playback.position_seconds().unwrap_or(note.seconds);
        if clock < note.seconds || clock >= note.seconds + duration_seconds {
            return None;
        }
        let moving = Self {
            pitch: usize::from(note.key % PITCH_CLASSES as u8),
            song: note.song,
            onset: note.seconds,
            clock,
            duration_seconds,
            fade_beats: settings.fade_beats.max(0.0),
            beat_clock: playback.visual_beat_clock(),
        };
        (moving.opacity() > 0.0).then_some(moving)
    }

    fn progress(&self) -> f32 {
        ((self.clock - self.onset) / self.duration_seconds) as f32
    }

    fn opacity(&self) -> f32 {
        if self.fade_beats == 0.0 {
            return BACKGROUND_NOTE_OPACITY;
        }
        (1.0 - self.beat_clock.elapsed_beats(self.onset, self.clock) / self.fade_beats)
            .clamp(0.0, 1.0) as f32
    }

    fn advance(&mut self, playback: Option<&MidiPlayback>, delta: f64) {
        advance_clock(&mut self.clock, playback, delta);
    }

    fn center(&self, size: Vec2, settings: &BackgroundSettings) -> Vec2 {
        let layout = PitchLayout::with_settings(size, settings);
        let origin = layout.strip_center(self.pitch);
        let direction = if self.pitch < usize::from(settings.direction_split) {
            1.0
        } else {
            -1.0
        };
        // Move the entire pitch region offscreen by the captured note deadline.
        let destination = layout.point(
            direction * (layout.along + layout.along / PITCH_CLASSES as f32) * 0.5,
            0.0,
        );
        origin.lerp(destination, settings.movement_curve.sample(self.progress()))
    }
}

fn advance_clock(clock: &mut f64, playback: Option<&MidiPlayback>, delta: f64) {
    if let Some(playback) = playback {
        if let Some(position) = playback.position_seconds() {
            *clock = position;
        }
    } else {
        // Let the final moving note finish after the audio entity is removed.
        *clock += delta;
    }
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

fn note_color(palette: ScenePalette, settings: &VisualSettings) -> Color {
    segment_color_with(settings.background.lightness, palette, settings)
        .with_alpha(BACKGROUND_NOTE_OPACITY)
}

fn spawn_moving_notes(
    mut commands: Commands,
    mut notes: MessageReader<MidiNoteEvent>,
    playbacks: Query<&MidiPlayback>,
    background_song: Res<BackgroundSong>,
    settings: Option<Res<VisualSettings>>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    if !settings.background.enabled {
        notes.clear();
        return;
    }
    for note in notes.read() {
        let Ok(playback) = playbacks.get(note.song) else {
            continue;
        };
        if background_song.0 != Some(note.song)
            || note.kind != NoteKind::On
            || note.channel == DRUM_CHANNEL
            || !playback.is_loudest_at(note.track, note.seconds)
        {
            continue;
        }
        let Some(moving_note) =
            MovingPitchNote::with_settings(note, playback, &settings.background)
        else {
            continue;
        };
        // Each onset owns its region and clock, including repeated/unison notes.
        commands.spawn((
            Name::new(format!(
                "Moving background note: MIDI {} at {:.3}s",
                note.key, note.seconds
            )),
            moving_note,
            Sprite::from_color(Color::BLACK, Vec2::ONE),
            // Source state bypasses ordinary sprite blending. The compositor
            // below draws the resulting overlap colors on layer 2.
            RenderLayers::none(),
        ));
    }
}

fn animate_moving_notes(
    mut commands: Commands,
    windows: Query<&Window, With<PrimaryWindow>>,
    playbacks: Query<&MidiPlayback>,
    time: PlaybackTime,
    scene: (
        Res<BackgroundSong>,
        Res<ScenePalette>,
        Option<Res<VisualSettings>>,
    ),
    mut moving_notes: Query<(Entity, &mut MovingPitchNote, &mut Sprite, &mut Transform)>,
) {
    let (background_song, palette, settings) = scene;
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let size = windows
        .single()
        .ok()
        .map(|window| Vec2::new(window.width(), window.height()));
    let color = note_color(*palette, &settings);
    for (entity, mut note, mut sprite, mut transform) in &mut moving_notes {
        if background_song.0 != Some(note.song) {
            commands.entity(entity).try_despawn();
            continue;
        }
        let playback = playbacks.get(note.song).ok();
        note.advance(playback, time.delta_seconds());
        let opacity = note.opacity();
        if note.progress() >= 1.0 || opacity <= 0.0 {
            commands.entity(entity).try_despawn();
            continue;
        }
        let Some(size) = size else {
            continue;
        };
        let layout = PitchLayout::with_settings(size, &settings.background);
        let dimensions = Some(layout.strip_size());
        let color = color.with_alpha(opacity);
        if sprite.color != color || sprite.custom_size != dimensions {
            sprite.color = color;
            sprite.custom_size = dimensions;
        }
        transform.translation = note.center(size, &settings.background).extend(1.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CoverageSpan {
    start: f32,
    end: f32,
    /// One base layer plus the summed alpha of the other notes.
    layers: f32,
    opacity: f32,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct CrossBand {
    start: f32,
    end: f32,
    edge: f32,
}

/// Only the short ends brighten: top/bottom in landscape, left/right in portrait.
#[cfg(test)]
fn edge_bands(across: f32, coverage: f32) -> Vec<CrossBand> {
    let mut bands = Vec::new();
    edge_bands_into(across, coverage, &mut bands);
    bands
}

#[cfg(test)]
fn edge_bands_into(across: f32, coverage: f32, bands: &mut Vec<CrossBand>) {
    bands.clear();
    if !across.is_finite() || across <= 0.0 {
        return;
    }
    let half = across * 0.5;
    if !coverage.is_finite() || coverage <= 0.0 {
        bands.push(CrossBand {
            start: -half,
            end: half,
            edge: 0.0,
        });
        return;
    }
    let width = half * coverage.min(1.0);
    let steps = (width.ceil() as usize).clamp(1, EDGE_STEPS);
    bands.reserve(steps * 2 + 1);
    for step in 0..steps {
        bands.push(CrossBand {
            start: -half + width * step as f32 / steps as f32,
            end: -half + width * (step + 1) as f32 / steps as f32,
            edge: 1.0 - step as f32 / steps as f32,
        });
    }
    if width < half {
        bands.push(CrossBand {
            start: -half + width,
            end: half - width,
            edge: 0.0,
        });
    }
    for step in (0..steps).rev() {
        bands.push(CrossBand {
            start: half - width * (step + 1) as f32 / steps as f32,
            end: half - width * step as f32 / steps as f32,
            edge: 1.0 - step as f32 / steps as f32,
        });
    }
}

/// All notes share a color and fill the cross axis, so only overlap coverage
/// along the pitch axis is needed. This avoids per-pixel scene sampling and
/// preserves the HDR/MSAA scene camera and foreground rendering.
#[cfg(test)]
fn coverage_spans(notes: impl Iterator<Item = (f32, f32)>, along: f32) -> Vec<CoverageSpan> {
    let mut edges = Vec::new();
    let mut spans = Vec::new();
    coverage_spans_into(notes, along, &mut edges, &mut spans);
    spans
}

fn coverage_spans_into(
    notes: impl Iterator<Item = (f32, f32)>,
    along: f32,
    edges: &mut Vec<(f32, f32, i32)>,
    spans: &mut Vec<CoverageSpan>,
) {
    edges.clear();
    spans.clear();
    if !along.is_finite() || along <= 0.0 {
        return;
    }
    let half_strip = along / (2 * PITCH_CLASSES) as f32;
    let half_view = along * 0.5;
    for (center, opacity) in notes {
        if !center.is_finite() || !opacity.is_finite() || opacity <= 0.0 {
            continue;
        }
        let opacity = opacity.min(1.0);
        let start = (center - half_strip).max(-half_view);
        let end = (center + half_strip).min(half_view);
        if start < end {
            edges.push((start, opacity, 1_i32));
            edges.push((end, opacity, -1_i32));
        }
    }
    edges.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut previous = 0.0;
    // Positive finite f32 alphas have the same ordering as their u32 bits.
    let mut alphas: BTreeMap<u32, u32> = BTreeMap::new();
    let mut alpha_sum = 0.0_f64;
    let mut opaque = 0_i32;
    // Sum logs so many almost-opaque notes cannot underflow a running product.
    let mut log_transmission = 0.0_f64;
    let mut index = 0;
    while index < edges.len() {
        let position = edges[index].0;
        if let Some((&maximum, _)) = alphas.last_key_value()
            && previous < position
        {
            let layers = 1.0 + (alpha_sum - f64::from(f32::from_bits(maximum))).max(0.0) as f32;
            let opacity = if opaque > 0 {
                1.0
            } else {
                (-log_transmission.exp_m1()).clamp(0.0, 1.0) as f32
            };
            if let Some(last) = spans.last_mut()
                && last.end == previous
                && last.layers == layers
                && last.opacity == opacity
            {
                last.end = position;
            } else {
                spans.push(CoverageSpan {
                    start: previous,
                    end: position,
                    layers,
                    opacity,
                });
            }
        }
        while index < edges.len() && edges[index].0 == position {
            let (_, alpha, delta) = edges[index];
            let key = alpha.to_bits();
            if delta > 0 {
                *alphas.entry(key).or_default() += 1;
            } else {
                let count = alphas
                    .get_mut(&key)
                    .expect("every end has a matching start");
                *count -= 1;
                if *count == 0 {
                    alphas.remove(&key);
                }
            }
            alpha_sum += f64::from(delta) * f64::from(alpha);
            if alpha == 1.0 {
                opaque += delta;
            } else {
                log_transmission += f64::from(delta) * (-f64::from(alpha)).ln_1p();
            }
            index += 1;
        }
        if alphas.is_empty() {
            alpha_sum = 0.0;
            log_transmission = 0.0;
        }
        previous = position;
    }
}

/// A single note retains its source color. Each additional note adds a fixed
/// Oklab L increment (percentage points), preserving a/b until RGB gamut clipping.
#[cfg(test)]
fn overlap_color(source: Color, layers: f32, boost: f32) -> Color {
    BackgroundColor::new(source).boosted((layers - 1.0).max(0.0) * boost)
}

/// Convert the shared source once, then change only Oklab lightness per band.
struct BackgroundColor {
    source: Color,
    lab: Oklab<f32>,
}

impl BackgroundColor {
    fn new(source: Color) -> Self {
        let rgb = source.to_linear();
        Self {
            source,
            lab: Oklab::from_color(LinSrgb::new(rgb.red, rgb.green, rgb.blue)),
        }
    }

    #[cfg(test)]
    fn boosted(&self, boost: f32) -> Color {
        if !boost.is_finite() || boost <= 0.0 {
            return self.source.with_alpha(1.0);
        }
        let mut lab = self.lab;
        lab.l = (lab.l + boost / 100.0).min(1.0);
        if lab.l >= 1.0 {
            return Color::WHITE;
        }
        let rgb: LinSrgb<f32> = LinSrgb::from_color(lab);
        Color::linear_rgb(rgb.red, rgb.green, rgb.blue)
    }
}

#[cfg(test)]
fn region_color(
    source: &BackgroundColor,
    span: &CoverageSpan,
    edge: f32,
    settings: &BackgroundSettings,
) -> Color {
    let amount = |value: f32| {
        if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            0.0
        }
    };
    let boost = (span.layers - 1.0) * amount(settings.overlap_lightness)
        + edge * amount(settings.edge_lightness);
    source.boosted(boost).with_alpha(span.opacity)
}

#[derive(Default)]
struct CompositorBuffers {
    edges: Vec<(f32, f32, i32)>,
    spans: Vec<CoverageSpan>,
    source: Option<BackgroundColor>,
}

fn composite_moving_notes(
    windows: Query<&Window, With<PrimaryWindow>>,
    notes: Query<(&Transform, &Visibility, &Sprite), With<MovingPitchNote>>,
    scene: (Res<ScenePalette>, Option<Res<VisualSettings>>),
    mut frame: ResMut<BackgroundFrame>,
    mut buffers: Local<CompositorBuffers>,
) {
    let (palette, settings) = scene;
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let layout = windows.single().ok().map(|window| {
        PitchLayout::with_settings(
            Vec2::new(window.width(), window.height()),
            &settings.background,
        )
    });
    let CompositorBuffers {
        edges,
        spans,
        source,
    } = &mut *buffers;
    spans.clear();
    if let Some(layout) = layout {
        coverage_spans_into(
            notes
                .iter()
                .filter(|(_, visibility, _)| **visibility != Visibility::Hidden)
                .map(|(transform, _, sprite)| {
                    let center = if layout.portrait {
                        transform.translation.y
                    } else {
                        transform.translation.x
                    };
                    (center, sprite.color.alpha())
                }),
            layout.along,
            edges,
            spans,
        );
    }
    let color = note_color(*palette, &settings);
    let source = source.get_or_insert_with(|| BackgroundColor::new(color));
    if source.source != color {
        *source = BackgroundColor::new(color);
    }
    let amount = |value: f32| {
        if value.is_finite() {
            value.clamp(0.0, 100.0) / 100.0
        } else {
            0.0
        }
    };
    let edge_boost = amount(settings.background.edge_lightness);
    let coverage = if edge_boost > 0.0 {
        amount(settings.background.edge_coverage)
    } else {
        0.0
    };
    let uniform_layout = layout.map_or(Vec4::ZERO, |layout| {
        let width = layout.across * 0.5 * coverage;
        Vec4::new(
            layout.across,
            if layout.portrait { 1.0 } else { 0.0 },
            coverage,
            (width.ceil() as usize).clamp(1, EDGE_STEPS) as f32,
        )
    });
    let rgb = color.to_linear();
    let uniforms = RegionUniforms {
        source: Vec4::new(rgb.red, rgb.green, rgb.blue, 1.0),
        lab: Vec4::new(source.lab.l, source.lab.a, source.lab.b, 0.0),
        layout: uniform_layout,
        boosts: Vec4::new(
            amount(settings.background.overlap_lightness),
            edge_boost,
            0.0,
            0.0,
        ),
    };
    let instance = |span: &CoverageSpan| Vec4::new(span.start, span.end, span.layers, span.opacity);
    if frame.uniforms != uniforms
        || frame.instances.len() != spans.len()
        || spans
            .iter()
            .zip(&frame.instances)
            .any(|(span, previous)| instance(span) != *previous)
    {
        frame.update(uniforms, spans.iter().map(instance));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::{LoudestTracks, MidiSequence};
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn overlap_boost_adds_fixed_oklab_steps_and_preserves_color_axes() {
        let base = Oklab::new(0.3, 0.025, -0.03);
        let rgb: LinSrgb<f32> = LinSrgb::from_color(base);
        let source = Color::linear_rgb(rgb.red, rgb.green, rgb.blue);
        for (boost, layers, expected_l) in [
            (10.0, 1.0, 0.3),
            (10.0, 2.0, 0.4),
            (10.0, 3.0, 0.5),
            (5.0, 4.0, 0.45),
        ] {
            let color = overlap_color(source, layers, boost).to_linear();
            let actual: Oklab<f32> =
                Oklab::from_color(LinSrgb::new(color.red, color.green, color.blue));
            assert!((actual.l - expected_l).abs() < 1e-6);
            assert!((actual.a - base.a).abs() < 1e-6);
            assert!((actual.b - base.b).abs() < 1e-6);
            assert_eq!(color.alpha, 1.0);
        }
    }

    #[test]
    fn overlap_boost_keeps_single_notes_and_zero_boost_unchanged_and_caps_at_white() {
        let source = Color::srgb(0.3, 0.4, 0.5);
        for layers in [0.0, 1.0] {
            assert_eq!(overlap_color(source, layers, 100.0), source);
        }
        for boost in [0.0, -10.0, f32::NAN, f32::INFINITY] {
            assert_eq!(overlap_color(source, 10.0, boost), source);
        }
        assert_eq!(overlap_color(source, 2.0, 100.0), Color::WHITE);
        assert_eq!(overlap_color(source, u32::MAX as f32, 10.0), Color::WHITE);
        for palette in ScenePalette::ALL {
            for layers in [2.0, 4.0, 100.0] {
                let color = overlap_color(segment_color(0.5, palette), layers, 10.0).to_linear();
                assert!(
                    [color.red, color.green, color.blue]
                        .into_iter()
                        .all(|channel| (0.0..=1.0).contains(&channel))
                );
                assert_eq!(color.alpha, 1.0);
            }
        }
    }

    #[test]
    fn coverage_tracks_overlapping_unison_touching_and_clipped_notes() {
        assert_eq!(
            coverage_spans(
                [40.0, -40.0, 0.0].into_iter().map(|center| (center, 1.0)),
                1200.0
            ),
            vec![
                CoverageSpan {
                    start: -90.0,
                    end: -50.0,
                    layers: 1.0,
                    opacity: 1.0,
                },
                CoverageSpan {
                    start: -50.0,
                    end: -10.0,
                    layers: 2.0,
                    opacity: 1.0,
                },
                CoverageSpan {
                    start: -10.0,
                    end: 10.0,
                    layers: 3.0,
                    opacity: 1.0,
                },
                CoverageSpan {
                    start: 10.0,
                    end: 50.0,
                    layers: 2.0,
                    opacity: 1.0,
                },
                CoverageSpan {
                    start: 50.0,
                    end: 90.0,
                    layers: 1.0,
                    opacity: 1.0,
                },
            ]
        );
        assert_eq!(
            coverage_spans([0.0, 0.0].into_iter().map(|center| (center, 1.0)), 1200.0),
            vec![CoverageSpan {
                start: -50.0,
                end: 50.0,
                layers: 2.0,
                opacity: 1.0,
            },]
        );
        assert_eq!(
            coverage_spans(
                [-50.0, 50.0].into_iter().map(|center| (center, 1.0)),
                1200.0
            ),
            vec![CoverageSpan {
                start: -100.0,
                end: 100.0,
                layers: 1.0,
                opacity: 1.0,
            },]
        );
        assert_eq!(
            coverage_spans(
                [-620.0, 620.0, 700.0, f32::NAN]
                    .into_iter()
                    .map(|center| (center, 1.0)),
                1200.0
            ),
            vec![
                CoverageSpan {
                    start: -600.0,
                    end: -570.0,
                    layers: 1.0,
                    opacity: 1.0,
                },
                CoverageSpan {
                    start: 570.0,
                    end: 600.0,
                    layers: 1.0,
                    opacity: 1.0,
                },
            ]
        );
    }

    #[test]
    fn short_edge_bands_are_symmetric_and_change_axis_with_the_layout() {
        let bands = edge_bands(600.0, 0.5);
        assert_eq!(
            (bands[0].start, bands[0].end, bands[0].edge),
            (-300.0, -297.65625, 1.0)
        );
        assert_eq!(
            (bands.last().unwrap().end, bands.last().unwrap().edge),
            (300.0, 1.0)
        );
        assert!(bands.windows(2).all(|pair| pair[0].end == pair[1].start));
        let body = bands.iter().find(|band| band.edge == 0.0).unwrap();
        assert_eq!((body.start, body.end), (-150.0, 150.0));
        for (size, edge_size) in [
            (Vec2::new(1200.0, 600.0), Vec2::new(100.0, 2.34375)),
            (Vec2::new(600.0, 1200.0), Vec2::new(2.34375, 100.0)),
        ] {
            let layout = PitchLayout::with_settings(size, &BackgroundSettings::default());
            assert_eq!(
                layout.point(layout.along / 12.0, bands[0].end - bands[0].start),
                edge_size
            );
        }
        let disabled = edge_bands(600.0, 0.0);
        assert_eq!(disabled.len(), 1);
        assert_eq!(
            (disabled[0].start, disabled[0].end, disabled[0].edge),
            (-300.0, 300.0, 0.0)
        );
        let narrow = edge_bands(10.0, 0.5);
        assert!(narrow.windows(2).all(|pair| pair[0].end == pair[1].start));
    }

    #[test]
    fn edge_coverage_controls_the_total_covered_area() {
        for coverage in [0.1, 0.5, 0.8, 1.0, 2.0] {
            let bands = edge_bands(600.0, coverage);
            let covered: f32 = bands
                .iter()
                .filter(|band| band.edge > 0.0)
                .map(|band| band.end - band.start)
                .sum();
            assert!((covered - 600.0 * coverage.min(1.0)).abs() < 0.001);
            assert!(bands.windows(2).all(|pair| pair[0].end == pair[1].start));
            assert_eq!(bands.first().unwrap().start, -300.0);
            assert_eq!(bands.last().unwrap().end, 300.0);
        }
    }

    #[test]
    fn short_edge_boost_adds_to_overlap_lightness_and_uses_the_same_fade_opacity() {
        let rgb: LinSrgb<f32> = LinSrgb::from_color(Oklab::new(0.3, 0.01, -0.01));
        let source = Color::linear_rgb(rgb.red, rgb.green, rgb.blue);
        let span = CoverageSpan {
            start: -50.0,
            end: 50.0,
            layers: 1.5,
            opacity: 0.25,
        };
        let settings = BackgroundSettings {
            overlap_lightness: 10.0,
            edge_lightness: 10.0,
            ..default()
        };
        for (edge, expected) in [(0.0, 0.35), (0.5, 0.4), (1.0, 0.45)] {
            let color =
                region_color(&BackgroundColor::new(source), &span, edge, &settings).to_linear();
            let actual: Oklab<f32> =
                Oklab::from_color(LinSrgb::new(color.red, color.green, color.blue));
            assert!((actual.l - expected).abs() < 1e-6);
            assert!((actual.a - 0.01).abs() < 1e-6 && (actual.b + 0.01).abs() < 1e-6);
            assert_eq!(color.alpha, 0.25);
        }
    }

    #[test]
    fn short_edge_brightness_and_coverage_update_live_through_resizing() {
        let (mut app, song, window) = moving_app();
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        });
        app.update();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        let lab = |color: Color| {
            let c = color.to_linear();
            Oklab::from_color(LinSrgb::new(c.red, c.green, c.blue))
        };
        let source = note_color(ScenePalette::Neon, app.world().resource::<VisualSettings>());
        for (boost, coverage, portrait) in [(10.0, 50.0, false), (20.0, 80.0, true)] {
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .background
                .edge_lightness = boost;
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .background
                .edge_coverage = coverage;
            if portrait {
                app.world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .resolution
                    .set(600.0, 1200.0);
            }
            app.update();
            let world = app.world_mut();
            let regions = reference_band_tiles(world);
            let edge = regions
                .iter()
                .min_by(|a, b| {
                    let cross = |t: &Transform| {
                        if portrait {
                            t.translation.x
                        } else {
                            t.translation.y
                        }
                    };
                    cross(&a.1).total_cmp(&cross(&b.1))
                })
                .unwrap();
            let edge = &edge.0;
            assert_eq!(
                edge.custom_size,
                Some(if portrait {
                    Vec2::new(3.75, 100.0)
                } else {
                    Vec2::new(100.0, 2.34375)
                })
            );
            assert!((lab(edge.color).l - lab(source).l - boost / 100.0).abs() < 1e-6);
            assert!(regions.iter().any(|(sprite, _)| sprite.color == source));
            assert!(
                world
                    .query::<&MovingPitchNote>()
                    .iter(world)
                    .all(|note| note.clock == 0.25)
            );
        }
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .edge_coverage = 0.0;
        app.update();
        let world = app.world_mut();
        assert_eq!(reference_band_sprites(world)[0].color, source);
    }

    #[test]
    fn fading_coverage_preserves_opacity_and_smoothly_reduces_overlap_brightness() {
        for alpha in [1.0, 0.75, 0.5, 0.25, 0.000001] {
            let spans = coverage_spans([(0.0, 1.0), (0.0, alpha)].into_iter(), 1200.0);
            assert_eq!(spans.len(), 1);
            assert!((spans[0].layers - (1.0 + alpha)).abs() < 1e-6);
            assert_eq!(spans[0].opacity, 1.0);
        }
        let spans = coverage_spans([(0.0, 0.25), (0.0, 0.5), (0.0, 0.0)].into_iter(), 1200.0);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].layers, 1.25);
        assert_eq!(spans[0].opacity, 0.625);

        // Recover the remaining note after enough overlapping alphas to make
        // a naive running transmission product underflow to zero.
        let spans = coverage_spans(
            std::iter::repeat_n((-25.0, 0.999), 1000).chain([(25.0, 0.25)]),
            1200.0,
        );
        let tail = spans.last().unwrap();
        assert_eq!((tail.start, tail.end, tail.layers), (25.0, 75.0, 1.0));
        assert!((tail.opacity - 0.25).abs() < 1e-6);
    }

    #[test]
    fn fades_follow_the_retained_tempo_map_and_skip_expired_catch_up_notes() {
        let mut playback = MidiPlayback::new(MidiSequence::with_test_tempos(&[
            (0.0, 120.0),
            (0.5, 240.0),
            (1.0, 60.0),
        ]));
        let hit = MidiNoteEvent {
            end_seconds: Some(10.25),
            ..note(0.25, 60, 2)
        };
        let settings = BackgroundSettings {
            fade_beats: 4.0,
            ..default()
        };
        let mut moving = MovingPitchNote::with_settings(&hit, &playback, &settings).unwrap();
        assert_eq!(moving.fade_beats, 4.0);
        for (clock, opacity) in [
            (0.25, 1.0),
            (0.5, 0.875),
            (0.75, 0.625),
            (1.0, 0.375),
            (2.0, 0.125),
        ] {
            moving.clock = clock;
            assert_eq!(moving.opacity(), opacity);
        }
        playback.set_test_position(3.0);
        assert!(MovingPitchNote::with_settings(&hit, &playback, &settings).is_none());
        drop(playback);
        moving.clock = 2.5;
        assert_eq!(moving.opacity(), 0.0);
        assert!(moving.progress() < 1.0);
    }

    #[test]
    fn fading_notes_capture_duration_freeze_while_paused_and_finish_after_completion() {
        use std::time::Duration;
        let (mut app, song, _) = moving_app();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .fade_beats = 4.0;
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(10.0),
            ..note(0.0, 60, 2)
        });
        app.update();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.5);
        app.update();
        let original = app
            .world_mut()
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            app.world().get::<Sprite>(original).unwrap().color.alpha(),
            0.75
        );

        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(true, Some(0.5));
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(1.0));
        app.update();
        assert_eq!(
            app.world().get::<Sprite>(original).unwrap().color.alpha(),
            0.75
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .fade_beats = 8.0;
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(10.5),
            ..note(0.5, 84, 4)
        });
        app.update();
        assert_eq!(
            app.world()
                .get::<MovingPitchNote>(original)
                .unwrap()
                .fade_beats,
            4.0
        );
        assert!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .any(|note| note.fade_beats == 8.0)
        );
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(false, Some(0.5));
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.0);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = false;
        app.update();
        assert!(!reference_band_sprites(app.world_mut()).is_empty());
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = true;
        app.update();
        assert_eq!(
            app.world().get::<Sprite>(original).unwrap().color.alpha(),
            0.5
        );

        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.5));
        app.update();
        assert_eq!(
            app.world().get::<Sprite>(original).unwrap().color.alpha(),
            0.25
        );
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.5));
        app.update();
        assert!(app.world().get_entity(original).is_err());
        let remaining = reference_band_sprites(app.world_mut());
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].color.alpha(), 0.625);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(2.5));
        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(reference_band_sprites(app.world_mut()).len(), 0);
    }

    #[test]
    fn opaque_regions_finish_after_spawning_is_disabled() {
        let (mut app, song, _) = moving_app();
        // This assertion exercises a fixed 10-point boost, independent of the
        // editable repository defaults baked from oscili.toml.
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .overlap_lightness = 10.0;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .rendering
            .background_color = [51, 102, 153];
        for key in [60, 84] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                end_seconds: Some(1.0),
                ..note(0.0, key, 2)
            });
        }
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 1);
        let color = reference_band_sprites(app.world_mut())[0].color.to_linear();
        let source =
            note_color(ScenePalette::Neon, app.world().resource::<VisualSettings>()).to_linear();
        let base: Oklab<f32> =
            Oklab::from_color(LinSrgb::new(source.red, source.green, source.blue));
        let displayed: Oklab<f32> =
            Oklab::from_color(LinSrgb::new(color.red, color.green, color.blue));
        assert!((displayed.l - base.l - 0.1).abs() < 1e-6);
        assert!((displayed.a - base.a).abs() < 1e-6);
        assert!((displayed.b - base.b).abs() < 1e-6);
        assert_eq!(color.alpha, 1.0);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.75);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = false;
        app.update();
        assert!(!reference_band_sprites(app.world_mut()).is_empty());
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = true;
        app.update();
        let world = app.world_mut();
        assert_eq!(reference_band_sprites(world)[0].color.to_linear(), color);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .overlap_lightness = 20.0;
        app.update();
        let world = app.world_mut();
        let boosted_color = reference_band_sprites(world)[0].color.to_linear();
        let boosted: Oklab<f32> = Oklab::from_color(LinSrgb::new(
            boosted_color.red,
            boosted_color.green,
            boosted_color.blue,
        ));
        assert!((boosted.l - base.l - 0.2).abs() < 1e-6);
        assert!(
            world
                .query::<&MovingPitchNote>()
                .iter(world)
                .all(|note| note.clock == 0.75)
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .rendering
            .background_color = [0, 0, 0];
        app.update();
        let world = app.world_mut();
        assert_eq!(
            reference_band_sprites(world)[0].color.to_linear(),
            boosted_color
        );
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(2.0);
        app.update();
        assert_eq!(reference_band_sprites(app.world_mut()).len(), 0);
    }

    // The legacy band renderer is a CPU color/geometry reference only. No band
    // sprites are created in the app; native captures validate the actual shader.
    fn reference_band_tiles(world: &World) -> Vec<(Sprite, Transform)> {
        let frame = world.resource::<BackgroundFrame>();
        let uniform = frame.uniforms;
        let layout = PitchLayout {
            portrait: uniform.layout.y > 0.5,
            along: 0.0,
            across: uniform.layout.x,
        };
        let settings = world.resource::<VisualSettings>();
        let color = note_color(*world.resource::<ScenePalette>(), settings);
        assert_eq!(color.to_linear().to_f32_array(), uniform.source.to_array());
        let source = BackgroundColor {
            source: color,
            lab: Oklab::new(uniform.lab.x, uniform.lab.y, uniform.lab.z),
        };
        let style = BackgroundSettings {
            overlap_lightness: uniform.boosts.x * 100.0,
            edge_lightness: uniform.boosts.y * 100.0,
            ..settings.background.clone()
        };
        let bands = edge_bands(layout.across, uniform.layout.z);
        let mut tiles = Vec::new();
        for instance in &frame.instances {
            let span = CoverageSpan {
                start: instance.x,
                end: instance.y,
                layers: instance.z,
                opacity: instance.w,
            };
            for band in &bands {
                let size = layout.point(span.end - span.start, band.end - band.start);
                let center =
                    layout.point((span.start + span.end) * 0.5, (band.start + band.end) * 0.5);
                tiles.push((
                    Sprite::from_color(region_color(&source, &span, band.edge, &style), size),
                    Transform::from_translation(center.extend(1.0)),
                ));
            }
        }
        tiles
    }

    fn reference_band_sprites(world: &mut World) -> Vec<Sprite> {
        reference_band_tiles(world)
            .into_iter()
            .map(|(sprite, _)| sprite)
            .collect()
    }

    fn assert_compositor_matches_fresh(app: &mut App, phase: usize) {
        let world = app.world_mut();
        let settings = world.resource::<VisualSettings>().clone();
        let palette = *world.resource::<ScenePalette>();
        let window = world
            .query_filtered::<&Window, With<PrimaryWindow>>()
            .single(world)
            .unwrap()
            .clone();
        let sources: Vec<_> = world
            .query_filtered::<(&Sprite, &Transform, &Visibility), With<MovingPitchNote>>()
            .iter(world)
            .map(|(sprite, transform, visibility)| (sprite.clone(), *transform, *visibility))
            .collect();
        let frame = world.resource::<BackgroundFrame>();
        let actual = (frame.uniforms, frame.instances.clone());
        // A new compositor has no previous spans or cached source color.
        // Give it the same visible source state to detect history-dependent output.
        let mut fresh = App::new();
        fresh
            .add_plugins(BackgroundRenderPlugin)
            .insert_resource(settings)
            .insert_resource(palette)
            .add_systems(Update, composite_moving_notes);
        fresh.world_mut().spawn((window, PrimaryWindow));
        for (sprite, transform, visibility) in sources {
            fresh.world_mut().spawn((
                MovingPitchNote {
                    pitch: 0,
                    song: Entity::PLACEHOLDER,
                    onset: 0.0,
                    clock: 0.0,
                    duration_seconds: 1.0,
                    fade_beats: 0.0,
                    beat_clock: default(),
                },
                sprite,
                transform,
                visibility,
                RenderLayers::none(),
            ));
        }
        fresh.update();
        let fresh = fresh.world().resource::<BackgroundFrame>();
        assert_eq!(
            actual,
            (fresh.uniforms, fresh.instances.clone()),
            "phase {phase}"
        );
    }

    #[test]
    fn span_compositor_matches_a_fresh_scene_through_live_edits_and_note_lifecycles() {
        let (mut app, song, window) = moving_app();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .edge_lightness = 10.0;
        for phase in 0..18 {
            match phase {
                0 => {
                    for key in 60..72 {
                        app.world_mut().write_message(MidiNoteEvent {
                            song,
                            ..note(0.0, key, 2)
                        });
                    }
                }
                1 | 10 => {
                    let sources: Vec<_> = app
                        .world_mut()
                        .query_filtered::<Entity, With<MovingPitchNote>>()
                        .iter(app.world())
                        .collect();
                    for source in sources {
                        app.world_mut().despawn(source);
                    }
                    if phase == 1 {
                        app.world_mut().write_message(MidiNoteEvent {
                            song,
                            ..note(0.0, 60, 2)
                        });
                    }
                }
                2 => *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Sunset,
                3 => app
                    .world_mut()
                    .get_mut::<Window>(window)
                    .unwrap()
                    .resolution
                    .set(600.0, 1200.0),
                4 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .edge_coverage = 0.0
                }
                5 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .edge_coverage = 100.0
                }
                6 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .edge_lightness = 0.0
                }
                7 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .enabled = false
                }
                8 => {
                    app.world_mut()
                        .get_mut::<Window>(window)
                        .unwrap()
                        .resolution
                        .set(1400.0, 700.0);
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.background.edge_lightness = 25.0;
                    settings.background.edge_coverage = 35.0;
                    settings.background.lightness = 0.31;
                    settings.palettes.colors[ScenePalette::Sunset as usize][0] = [25, 220, 130];
                }
                9 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .enabled = true
                }
                11 | 14 => {
                    app.world_mut()
                        .get_mut::<MidiPlayback>(song)
                        .unwrap()
                        .set_test_position(0.25);
                    for key in [60, 60, 62] {
                        app.world_mut().write_message(MidiNoteEvent {
                            song,
                            ..note(0.0, key, 4)
                        });
                    }
                }
                12 => {
                    app.world_mut()
                        .resource_mut::<VisualSettings>()
                        .background
                        .overlap_lightness = 30.0
                }
                13 => app
                    .world_mut()
                    .get_mut::<MidiPlayback>(song)
                    .unwrap()
                    .set_test_position(10.0),
                15 => *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora,
                16 => {
                    let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                    settings.background.lightness = 0.13;
                    settings.palettes.colors[ScenePalette::Aurora as usize][0] = [240, 60, 120];
                }
                17 => {
                    app.world_mut().despawn(song);
                    app.world_mut()
                        .resource_mut::<Time<Real>>()
                        .advance_by(std::time::Duration::from_secs_f64(0.0625));
                }
                _ => unreachable!(),
            }
            app.update();
            assert_compositor_matches_fresh(&mut app, phase);
        }
    }

    #[test]
    fn span_buffer_reuses_capacity_through_edge_edits_resizing_and_clearing() {
        let (mut app, song, window) = moving_app();
        let hit = MidiNoteEvent {
            song,
            end_seconds: Some(2.0),
            ..note(0.0, 60, 2)
        };
        app.world_mut().write_message(hit);
        app.update();
        let moving_note = app
            .world_mut()
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .single(app.world())
            .unwrap();
        let capacity = app
            .world()
            .resource::<BackgroundFrame>()
            .instances
            .capacity();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 1);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .edge_coverage = 0.0;
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 1);
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.background.enabled = false;
            settings.background.edge_lightness = 10.0;
            settings.background.edge_coverage = 50.0;
        }
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(600.0, 1200.0);
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 1);
        assert_eq!(
            app.world()
                .resource::<BackgroundFrame>()
                .instances
                .capacity(),
            capacity
        );
        app.world_mut().despawn(moving_note);
        app.update();
        assert!(
            app.world()
                .resource::<BackgroundFrame>()
                .instances
                .is_empty()
        );
        assert_eq!(
            app.world()
                .resource::<BackgroundFrame>()
                .instances
                .capacity(),
            capacity
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = true;
        app.world_mut().write_message(hit);
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 1);
        assert_eq!(
            app.world()
                .resource::<BackgroundFrame>()
                .instances
                .capacity(),
            capacity
        );
        // The only sprite entity is the logical source note; there are no band entities.
        assert_eq!(
            app.world_mut().query::<&Sprite>().iter(app.world()).count(),
            1
        );
    }

    #[test]
    fn overlapping_notes_publish_one_instance_per_span_and_unchanged_frames_stay_clean() {
        let mut app = App::new();
        app.add_plugins(BackgroundRenderPlugin)
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .add_systems(Update, composite_moving_notes);
        app.world_mut().spawn((
            Window {
                resolution: (1200, 600).into(),
                ..default()
            },
            PrimaryWindow,
        ));
        for index in 0..5 {
            app.world_mut().spawn((
                MovingPitchNote {
                    pitch: 0,
                    song: Entity::PLACEHOLDER,
                    onset: 0.0,
                    clock: 0.0,
                    duration_seconds: 1.0,
                    fade_beats: 0.0,
                    beat_clock: default(),
                },
                Sprite::from_color(
                    Color::BLACK.with_alpha(0.6 + index as f32 * 0.05),
                    Vec2::ONE,
                ),
                Transform::from_xyz(index as f32 * 10.0, 0.0, 1.0),
                RenderLayers::none(),
            ));
        }
        app.update();
        let frame = app.world().resource::<BackgroundFrame>();
        assert_eq!(frame.instances.len(), 9);
        assert_eq!(size_of::<Vec4>(), 16);
        let revision = frame.revision;
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().revision, revision);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .edge_lightness = 0.0;
        app.update();
        assert_eq!(app.world().resource::<BackgroundFrame>().instances.len(), 9);
        assert_eq!(
            app.world().resource::<BackgroundFrame>().uniforms.boosts.y,
            0.0
        );
        assert_eq!(
            app.world_mut().query::<&Sprite>().iter(app.world()).count(),
            5
        );
    }

    fn moving_app() -> (App, Entity, Entity) {
        let mut app = App::new();
        app.add_plugins(BackgroundRenderPlugin)
            .init_resource::<VisualSettings>()
            .init_resource::<ScenePalette>()
            .init_resource::<MusicPlayer>()
            .init_resource::<Time<Real>>()
            .add_message::<MidiNoteEvent>()
            .add_systems(
                Update,
                (
                    sync_background_song,
                    spawn_moving_notes,
                    animate_moving_notes,
                    composite_moving_notes,
                )
                    .chain(),
            );
        let song = app.world_mut().spawn(playback()).id();
        app.insert_resource(BackgroundSong(Some(song)));
        // Keep these timing scenarios independent of the tuned session defaults.
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.background.lightness = 0.2;
            settings.background.edge_lightness = 0.0;
            settings.background.edge_coverage = 50.0;
            settings.background.min_note_seconds = 0.1;
            settings.background.fade_beats = 0.0;
            settings.background.duration_scale = 2.0;
        }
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
        (app, song, window)
    }

    #[test]
    fn disabled_background_skips_new_notes_and_existing_regions_finish() {
        let (mut app, song, _) = moving_app();
        let hit = MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        };
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = false;
        app.world_mut().write_message(hit);
        app.update();
        assert!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .next()
                .is_none()
        );
        assert!(reference_band_sprites(app.world_mut()).is_empty());
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = true;
        app.update();
        assert!(reference_band_sprites(app.world_mut()).is_empty());
        app.world_mut().write_message(hit);
        app.update();
        let original = app
            .world_mut()
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = false;
        app.world_mut().write_message(hit);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MovingPitchNote>>()
                .single(app.world())
                .unwrap(),
            original
        );
        assert!(!reference_band_sprites(app.world_mut()).is_empty());
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.0);
        app.update();
        assert!(app.world().get_entity(original).is_err());
        assert!(reference_band_sprites(app.world_mut()).is_empty());
    }

    #[test]
    fn only_notes_meeting_the_minimum_duration_and_track_selection_move() {
        let (mut app, song, _) = moving_app();
        for (key, end) in [
            (60, Some(0.01)),
            (61, Some(0.05)),
            (62, Some(0.1)),
            (63, Some(0.5)),
            (64, None),
            (65, Some(f64::NAN)),
            (66, Some(0.0)),
            (73, Some(0.099999)),
        ] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                end_seconds: end,
                ..note(0.0, key, 2)
            });
        }
        for rejected in [
            MidiNoteEvent {
                kind: NoteKind::Off,
                ..note(0.0, 67, 2)
            },
            MidiNoteEvent {
                channel: DRUM_CHANNEL,
                ..note(0.0, 68, 2)
            },
            note(0.0, 69, 3),
        ] {
            app.world_mut()
                .write_message(MidiNoteEvent { song, ..rejected });
        }
        app.update();
        let mut pitches: Vec<_> = app
            .world_mut()
            .query::<&MovingPitchNote>()
            .iter(app.world())
            .map(|n| n.pitch)
            .collect();
        pitches.sort_unstable();
        assert_eq!(pitches, [2, 3]);
        // There are no persistent stationary sprites.
        assert_eq!(
            app.world_mut()
                .query_filtered::<&Sprite, With<MovingPitchNote>>()
                .iter(app.world())
                .count(),
            2
        );
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.75);
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(0.01),
            ..note(0.0, 70, 2)
        });
        // Use historical selection at onset: track 2 was selected at zero,
        // but is no longer selected at the current 0.75-second position.
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(1.0),
            ..note(0.0, 71, 2)
        });
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(0.5, 72, 2)
        });
        app.update();
        let mut pitches: Vec<_> = app
            .world_mut()
            .query::<&MovingPitchNote>()
            .iter(app.world())
            .map(|note| note.pitch)
            .collect();
        pitches.sort_unstable();
        assert_eq!(pitches, [3, 11]);
        assert!(
            app.world_mut()
                .query_filtered::<&Sprite, With<MovingPitchNote>>()
                .iter(app.world())
                .all(|sprite| sprite.color.alpha() == 1.0)
        );
    }

    #[test]
    fn all_pitches_keep_20_percent_lightness_and_full_opacity_when_fading_is_disabled() {
        let (mut app, song, _) = moving_app();
        for key in 0..=127 {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                end_seconds: Some(2.0),
                ..note(0.0, key, 2)
            });
        }
        for clock in [0.0, 0.02, 0.5, 1.5, 3.9] {
            app.world_mut()
                .get_mut::<MidiPlayback>(song)
                .unwrap()
                .set_test_position(clock);
            app.update();
            let world = app.world_mut();
            let mut notes = world.query::<(&MovingPitchNote, &Sprite)>();
            assert_eq!(notes.iter(world).count(), 128);
            for (note, sprite) in notes.iter(world) {
                assert_eq!(note.duration_seconds, 4.0);
                let rgb = sprite.color.to_srgba();
                let color: Okhsl<f32> = Okhsl::from_color(Srgb::new(rgb.red, rgb.green, rgb.blue));
                assert!((color.lightness - 0.2).abs() < 0.001);
                assert_eq!(rgb.alpha, 1.0);
            }
        }
    }

    #[test]
    fn travel_accepts_short_notes_and_uses_the_configured_duration_multiplier() {
        for onset in [0.0, 1.0, 1000.0] {
            for duration in [0.000001, 0.01, 0.05, 0.1, 0.5] {
                for multiplier in [0.25, 2.0, 4.0] {
                    let settings = BackgroundSettings {
                        min_note_seconds: 0.0,
                        duration_scale: multiplier,
                        ..default()
                    };
                    let hit = MidiNoteEvent {
                        end_seconds: Some(onset + duration),
                        ..note(onset, 60, 2)
                    };
                    assert!(
                        (travel_duration(&hit, &settings).unwrap() - duration * multiplier).abs()
                            < 1e-10
                    );
                }
            }
        }
        for end in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            assert!(
                travel_duration(
                    &MidiNoteEvent {
                        end_seconds: end,
                        ..note(0.0, 60, 2)
                    },
                    &BackgroundSettings::default()
                )
                .is_none()
            );
        }
    }

    #[test]
    fn minimum_duration_uses_unscaled_source_time_and_includes_the_boundary() {
        for onset in [0.0, 1.0, 1000.0] {
            for minimum in [0.0, 0.125, 0.5] {
                for duration in [0.0625, 0.125, 0.25, 0.5, 1.0] {
                    for multiplier in [0.001, 2.0, 64.0] {
                        let settings = BackgroundSettings {
                            min_note_seconds: minimum,
                            duration_scale: multiplier,
                            ..default()
                        };
                        let hit = MidiNoteEvent {
                            end_seconds: Some(onset + duration),
                            ..note(onset, 60, 2)
                        };
                        assert_eq!(
                            travel_duration(&hit, &settings),
                            (duration >= minimum).then_some(duration * multiplier),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn minimum_duration_edits_only_affect_new_notes() {
        let (mut app, song, _) = moving_app();
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        });
        app.update();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .min_note_seconds = 0.75;
        for (key, end) in [(61, 0.75), (62, 1.0)] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                end_seconds: Some(end),
                ..note(0.25, key, 2)
            });
        }
        app.update();
        let mut active: Vec<_> = app
            .world_mut()
            .query::<&MovingPitchNote>()
            .iter(app.world())
            .map(|n| (n.pitch, n.onset, n.duration_seconds))
            .collect();
        active.sort_unstable_by_key(|note| note.0);
        assert_eq!(active, [(0, 0.0, 1.0), (2, 0.25, 1.5)]);

        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .min_note_seconds = 0.0;
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(0.250001),
            ..note(0.25, 63, 2)
        });
        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .count(),
            3
        );
    }

    #[test]
    fn moving_regions_resize_and_restyle_after_spawning_is_disabled() {
        let (mut app, song, window) = moving_app();
        app.world_mut().write_message(MidiNoteEvent {
            song,
            ..note(0.0, 60, 2)
        });
        app.update();
        let entity = app
            .world_mut()
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.25);
        app.update();
        assert_eq!(
            app.world().get::<Sprite>(entity).unwrap().custom_size,
            Some(Vec2::new(100.0, 600.0))
        );
        let before = app.world().get::<Sprite>(entity).unwrap().color;
        assert_eq!(before.alpha(), 1.0);
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.background.duration_scale = 9.0;
            settings.background.enabled = false;
            settings.background.lightness = 0.8;
        }
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(600.0, 1200.0);
        app.update();
        let note = app.world().get::<MovingPitchNote>(entity).unwrap();
        assert_eq!(note.duration_seconds, 1.0);
        assert_eq!(note.clock, 0.25);
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Inherited)
        );
        assert_ne!(app.world().get::<Sprite>(entity).unwrap().color, before);
        assert_eq!(
            app.world().get::<Sprite>(entity).unwrap().custom_size,
            Some(Vec2::new(600.0, 100.0))
        );
        assert_eq!(
            app.world().get::<Transform>(entity).unwrap().translation,
            Vec3::new(0.0, -25.0, 1.0)
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .movement_curve = crate::settings::MotionCurve::Linear;
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .enabled = true;
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(entity),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            app.world().get::<MovingPitchNote>(entity).unwrap().clock,
            0.25
        );
        assert_eq!(
            app.world().get::<Transform>(entity).unwrap().translation,
            Vec3::new(0.0, -250.0, 1.0)
        );
        assert_eq!(
            app.world()
                .get::<MovingPitchNote>(entity)
                .unwrap()
                .duration_seconds,
            1.0
        );
    }

    fn playback() -> MidiPlayback {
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
            ..default()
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

    #[test]
    fn segment_color_changes_okhsl_lightness_while_preserving_palette_hue_and_saturation() {
        for palette in ScenePalette::ALL {
            let reference: Okhsl<f32> = Okhsl::from_color(palette.primary_srgb());
            for lightness in [0.1, 0.3, TEST_NOTE_LIGHTNESS, 0.7, 0.9] {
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
    fn moving_regions_cross_the_screen_and_exit_fully_at_the_note_deadline() {
        use crate::settings::MotionCurve;

        for key in 0..=127 {
            let mut moving = MovingPitchNote::new(&note(0.0, key, 2), &playback()).unwrap();
            for size in [
                Vec2::new(1200.0, 600.0),
                Vec2::new(2400.0, 900.0),
                Vec2::new(600.0, 1200.0),
                Vec2::splat(900.0),
            ] {
                let portrait = size.y > size.x;
                let span = if portrait { size.y } else { size.x };
                let axis = if portrait { Vec2::Y } else { Vec2::X };
                let origin = -span * 0.5 + (f32::from(key % 12) + 0.5) * span / 12.0;
                let sign = if key % 12 < 6 { 1.0 } else { -1.0 };
                let destination = sign * (span * 0.5 + span / 24.0);
                for (curve, distances) in [
                    (MotionCurve::Linear, [0.0, 0.25, 0.5, 1.0]),
                    (MotionCurve::QuadraticIn, [0.0, 0.0625, 0.25, 1.0]),
                    (MotionCurve::QuadraticOut, [0.0, 0.4375, 0.75, 1.0]),
                ] {
                    let settings = BackgroundSettings {
                        movement_curve: curve,
                        ..default()
                    };
                    for (progress, distance) in [0.0, 0.25, 0.5, 1.0].into_iter().zip(distances) {
                        moving.clock = moving.duration_seconds * progress;
                        let expected = axis * (origin + (destination - origin) * distance);
                        assert!(
                            (moving.center(size, &settings) - expected)
                                .abs()
                                .max_element()
                                < 0.001
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_moving_regions_share_lightness_but_keep_independent_clocks_through_pause_and_completion()
     {
        use std::time::Duration;
        let (mut app, song, _) = moving_app();
        for key in [60, 84] {
            app.world_mut().write_message(MidiNoteEvent {
                song,
                ..note(0.0, key, 2)
            });
        }
        app.update();
        let first: Vec<_> = app
            .world_mut()
            .query_filtered::<Entity, With<MovingPitchNote>>()
            .iter(app.world())
            .collect();
        assert_eq!(first.len(), 2);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.2);
        app.update();
        let colors: Vec<_> = first
            .iter()
            .map(|&entity| app.world().get::<Sprite>(entity).unwrap().color)
            .collect();
        assert_eq!(colors[0], colors[1]);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(0.2);
        app.world_mut().write_message(MidiNoteEvent {
            song,
            end_seconds: Some(0.95),
            ..note(0.2, 36, 2)
        });
        app.update();
        assert_eq!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .count(),
            3
        );
        for (&entity, color) in first.iter().zip(colors) {
            assert_eq!(app.world().get::<Sprite>(entity).unwrap().color, color);
            assert_eq!(
                *app.world().get::<RenderLayers>(entity).unwrap(),
                RenderLayers::none()
            );
        }
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(true, Some(0.2));
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.1));
        app.world_mut()
            .run_system_once(animate_moving_notes)
            .unwrap();
        for &entity in &first {
            assert_eq!(
                app.world().get::<MovingPitchNote>(entity).unwrap().clock,
                0.2
            );
        }
        app.world_mut().despawn(song);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.2));
        app.world_mut()
            .run_system_once(animate_moving_notes)
            .unwrap();
        assert_eq!(
            app.world().get::<MovingPitchNote>(first[0]).unwrap().clock,
            0.4
        );
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.1));
        app.world_mut()
            .run_system_once(animate_moving_notes)
            .unwrap();
        // Notes remain fully visible until their travel deadline.
        for &entity in &first {
            assert_eq!(
                app.world().get::<Sprite>(entity).unwrap().color.alpha(),
                1.0
            );
        }
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.5));
        app.world_mut()
            .run_system_once(animate_moving_notes)
            .unwrap();
        for &entity in &first {
            assert!(app.world().get_entity(entity).is_err());
        }
        assert_eq!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .count(),
            1
        );
        app.world_mut().resource_mut::<BackgroundSong>().0 = Some(Entity::PLACEHOLDER);
        app.world_mut()
            .run_system_once(animate_moving_notes)
            .unwrap();
        assert_eq!(
            app.world_mut()
                .query::<&MovingPitchNote>()
                .iter(app.world())
                .count(),
            0
        );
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
            edge_glow: f32,
            toolbar: Srgba,
            center: Srgba,
            corner: Srgba,
            primary: Srgba,
            last_pitch: Srgba,
            artwork_magenta_minimum: f32,
            moving_pixels: [[Srgba; 2]; 2],
            moving_glow: f32,
            moving_width: u32,
            fading: Srgba,
            note_edge: Srgba,
            inner_edge: Srgba,
        }

        #[derive(Component)]
        struct FadingProbe;

        #[derive(Resource)]
        struct Smoke {
            samples: Arc<Mutex<Vec<Sample>>>,
            directory: PathBuf,
            phase: usize,
            frames: u32,
            pending: bool,
            last_resize_phase: usize,
            moving_notes_spawned: bool,
            started: Instant,
            changed: Instant,
        }

        const PREVIEW_BACKGROUND: [u8; 3] = [0, 0, 0];

        fn displayed_segment_color(lightness: f32, palette: ScenePalette, layers: u32) -> Srgba {
            overlap_color(
                segment_color(lightness, palette),
                layers as f32,
                BackgroundSettings::default().overlap_lightness,
            )
            .to_srgba()
        }

        fn moving_probe(size: UVec2, key: u8, cross_fraction: f32) -> UVec2 {
            let portrait = size.y > size.x;
            let span = if portrait { size.y } else { size.x } as f32;
            let across = if portrait { size.x } else { size.y } as f32;
            let origin = ((f32::from(key % 12) + 0.5) / 12.0 - 0.5) * span;
            let sign = if key % 12 < 6 { 1.0 } else { -1.0 };
            let destination = sign * (span * 0.5 + span / 24.0);
            // Quadratic Out covers 64% of the distance at 40% of the duration.
            let along = origin + (destination - origin) * 0.64;
            let cross = (cross_fraction - 0.5) * across;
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

        fn moving_width(image: &Image, size: UVec2) -> u32 {
            let probe = moving_probe(size, 41, 0.75);
            let bright = |x, y| {
                let rgb = image.get_color_at(x, y).unwrap().to_srgba();
                rgb.green > rgb.red + 0.006
            };
            let portrait = size.y > size.x;
            let (mut start, limit) = if portrait {
                (probe.y, size.y)
            } else {
                (probe.x, size.x)
            };
            let mut end = start;
            let along_is_bright = |along| {
                if portrait {
                    bright(probe.x, along)
                } else {
                    bright(along, probe.y)
                }
            };
            // Measure only the region containing the probe; other independent
            // notes can be visible elsewhere along this same scan line.
            while start > 0 && along_is_bright(start - 1) {
                start -= 1;
            }
            while end + 1 < limit && along_is_bright(end + 1) {
                end += 1;
            }
            end - start + 1
        }

        fn capture(event: On<ScreenshotCaptured>, mut smoke: ResMut<Smoke>) {
            let size = event.image.size();
            if smoke.phase == 0 {
                // Both rectangles overlap an opaque moving pitch region. The
                // opaque note tests depth; the translucent note tests phase order.
                let opaque = event
                    .image
                    .get_color_at(size.x / 24, size.y * 19 / 30)
                    .unwrap()
                    .to_srgba();
                assert!(
                    opaque.red > 0.95 && opaque.green < 0.02 && opaque.blue < 0.02,
                    "background must stay behind opaque foreground meshes: {opaque:?}"
                );
                let translucent = event
                    .image
                    .get_color_at(size.x / 24, size.y * 7 / 10)
                    .unwrap()
                    .to_srgba();
                assert!(
                    translucent.blue > 0.7,
                    "background must draw before translucent note meshes: {translucent:?}"
                );
            }
            // Probe just OUTSIDE the first region, far from any artwork.
            // Bloom must spread its color into this otherwise black pixel.
            let (edge_probe, primary_probe, last_probe) = if size.y > size.x {
                (
                    UVec2::new(
                        size.x / 8,
                        size.y - (size.y as f32 / 12.0).ceil() as u32 - 4,
                    ),
                    UVec2::new(size.x / 2, size.y - size.y / 24),
                    UVec2::new(size.x / 8, size.y / 24),
                )
            } else {
                (
                    UVec2::new((size.x as f32 / 12.0).ceil() as u32 + 4, size.y / 8),
                    UVec2::new(size.x / 24, size.y / 2),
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
            // hide the dancer strokes as well as the background meshes.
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
                edge_glow,
                toolbar,
                artwork_magenta_minimum,
                inner_edge: {
                    let probe = if size.y > size.x {
                        UVec2::new(size.x / 8, size.y - size.y / 24)
                    } else {
                        UVec2::new(size.x / 24, size.y / 8)
                    };
                    event
                        .image
                        .get_color_at(probe.x, probe.y)
                        .unwrap()
                        .to_srgba()
                },
                note_edge: {
                    let probe = if size.y > size.x {
                        UVec2::new(0, size.y - size.y / 24)
                    } else {
                        UVec2::new(size.x / 24, size.y - 1)
                    };
                    event
                        .image
                        .get_color_at(probe.x, probe.y)
                        .unwrap()
                        .to_srgba()
                },
                fading: {
                    let probe = if size.y > size.x {
                        UVec2::new(size.x / 2, size.y * 7 / 24)
                    } else {
                        UVec2::new(size.x * 17 / 24, size.y / 2)
                    };
                    event
                        .image
                        .get_color_at(probe.x, probe.y)
                        .unwrap()
                        .to_srgba()
                },
                moving_pixels: [66, 41].map(|key| {
                    [0.25, 0.75].map(|cross| {
                        let probe = moving_probe(size, key, cross);
                        event
                            .image
                            .get_color_at(probe.x, probe.y)
                            .unwrap()
                            .to_srgba()
                    })
                }),
                moving_glow: {
                    let mut probe = moving_probe(size, 66, 0.25);
                    if size.y > size.x {
                        probe.y -= (size.y as f32 / 24.0).ceil() as u32 + 4;
                    } else {
                        probe.x += (size.x as f32 / 24.0).ceil() as u32 + 4;
                    }
                    let rgb = event
                        .image
                        .get_color_at(probe.x, probe.y)
                        .unwrap()
                        .to_srgba();
                    rgb.red.max(rgb.green).max(rgb.blue)
                },
                moving_width: if smoke.phase >= 9 {
                    moving_width(&event.image, size)
                } else {
                    0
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
            fading: (
                Res<Time<Real>>,
                Query<&mut MovingPitchNote, With<FadingProbe>>,
            ),
        ) {
            let (time, mut fading) = fading;
            // Hold this probe at two elapsed beats (50% opacity) for captures.
            // animate_moving_notes adds this frame's real delta afterward.
            for mut note in &mut fading {
                note.clock = 1.0 - time.delta_secs_f64();
            }
            assert!(
                smoke.started.elapsed() < Duration::from_secs(60),
                "GPU capture timed out"
            );
            if smoke.phase == 26 {
                exit.write(AppExit::Success);
                return;
            }
            if smoke.phase == 0 && smoke.frames == 0 {
                // Warm up from the first frame, after app/plugin initialization.
                smoke.changed = Instant::now();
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
                    bevy::render::view::Tonemapping::Reinhard
                } else {
                    bevy::render::view::Tonemapping::None
                };
            } else if smoke.phase == 18 {
                settings.rendering.msaa = Msaa::Sample4;
                settings.rendering.background_color = [24, 8, 16];
                settings.rendering.tonemapping = bevy::render::view::Tonemapping::None;
            } else if smoke.phase >= 19 {
                settings.rendering = crate::settings::RenderingSettings::default();
            }
            settings.rendering.background_color = match smoke.phase {
                16 | 17 => [64, 64, 64],
                18 => [24, 8, 16],
                _ => PREVIEW_BACKGROUND,
            };
            settings.background.lightness = if (16..=17).contains(&smoke.phase) {
                0.8
            } else {
                TEST_NOTE_LIGHTNESS
            };
            settings.background.edge_lightness = if smoke.phase == 19 { 0.0 } else { 10.0 };
            settings.background.edge_coverage = if smoke.phase == 25 { 0.0 } else { 50.0 };
            if (20..=22).contains(&smoke.phase) {
                let category = match smoke.phase {
                    20 => crate::settings::SettingsCategory::Background,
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
                10 | 15 | 19 | 23 => Some(Vec2::new(960.0, 600.0)),
                12 | 18 | 24 => Some(Vec2::new(480.0, 720.0)),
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
            if smoke.phase == 9 && !smoke.moving_notes_spawned {
                for key in [66, 41] {
                    commands.spawn((
                        MovingPitchNote {
                            pitch: usize::from(key % PITCH_CLASSES as u8),
                            song: Entity::PLACEHOLDER,
                            onset: 0.0,
                            // Hold the motion at 40% for GPU captures.
                            clock: f64::MAX * 0.4,
                            duration_seconds: f64::MAX,
                            fade_beats: 0.0,
                            beat_clock: VisualBeatClock::default(),
                        },
                        Sprite::from_color(Color::BLACK, Vec2::ONE),
                        RenderLayers::none(),
                    ));
                }
                smoke.moving_notes_spawned = true;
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
            let now = Instant::now();
            let mut app = App::new();
            app.insert_resource(ClearColor(Color::BLACK))
                .insert_resource(BackgroundSong(Some(Entity::PLACEHOLDER)))
                .insert_resource(Smoke {
                    samples: samples.clone(),
                    directory: directory.clone(),
                    phase: 0,
                    frames: 0,
                    pending: false,
                    last_resize_phase: 0,
                    moving_notes_spawned: false,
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
                .init_asset::<AudioSource>()
                .add_systems(
                    Startup,
                    |mut commands: Commands,
                     mut meshes: ResMut<Assets<Mesh>>,
                     mut materials: ResMut<Assets<ColorMaterial>>| {
                        for (y, color) in [
                            (-80.0, Color::srgb(1.0, 0.0, 0.0)),
                            (-120.0, Color::srgba(0.0, 0.0, 1.0, 0.5)),
                        ] {
                            commands.spawn((
                                Mesh2d(meshes.add(Rectangle::new(16.0, 16.0))),
                                MeshMaterial2d(materials.add(color)),
                                Transform::from_xyz(-440.0, y, 0.0),
                                RenderLayers::layer(0),
                            ));
                        }
                        // Unison notes verify the Oklab lightness boost in the C-region probe.
                        for _ in 0..2 {
                            commands.spawn((
                                MovingPitchNote {
                                    pitch: 0,
                                    song: Entity::PLACEHOLDER,
                                    onset: 0.0,
                                    clock: 0.0,
                                    duration_seconds: f64::MAX,
                                    fade_beats: 0.0,
                                    beat_clock: VisualBeatClock::default(),
                                },
                                Sprite::from_color(Color::BLACK, Vec2::ONE),
                                RenderLayers::none(),
                            ));
                        }
                        commands.spawn((
                            FadingProbe,
                            MovingPitchNote {
                                pitch: 8,
                                song: Entity::PLACEHOLDER,
                                onset: 0.0,
                                clock: 1.0,
                                duration_seconds: f64::MAX,
                                fade_beats: 4.0,
                                beat_clock: VisualBeatClock::default(),
                            },
                            Sprite::from_color(Color::BLACK, Vec2::ONE),
                            RenderLayers::none(),
                        ));
                    },
                )
                .add_systems(PreUpdate, drive)
                .init_resource::<crate::studio_ui::Sidebar>()
                .init_resource::<crate::mu_twin::comparison::Studio>()
                .add_systems(
                    bevy_egui::EguiPrimaryContextPass,
                    crate::toolbar
                        .run_if(crate::toolbars_visible)
                        .run_if(|smoke: Res<Smoke>| smoke.phase < 23),
                );
            crate::configure_frame_schedules(&mut app);
            app.world_mut()
                .resource_mut::<crate::settings::VisualSettings>()
                .bloom_amount = 0.0;
            assert!(app.run().is_success());
            let samples = samples.lock().unwrap();
            assert_eq!(samples.len(), 26);
            assert!(
                samples[17].primary.green < samples[16].primary.green,
                "tone mapping should change the displayed scene"
            );
            let expected_background = Color::srgb_u8(24, 8, 16).to_srgba();
            assert!((samples[18].last_pitch.red - expected_background.red).abs() < 0.005);
            assert!((samples[18].last_pitch.green - expected_background.green).abs() < 0.005);
            assert!((samples[19].primary.green - samples[15].primary.green).abs() < 0.005);
            for index in [12, 13, 23, 24] {
                let lab = |color: Srgba| {
                    let c = Color::from(color).to_linear();
                    Oklab::from_color(LinSrgb::new(c.red, c.green, c.blue))
                };
                let lift = lab(samples[index].note_edge).l - lab(samples[index].primary).l;
                assert!(
                    (0.05..0.12).contains(&lift),
                    "note edges must be brighter than the body with bloom off in either layout: {index}, lift={lift}"
                );
            }
            for index in [0, 8, 12, 13, 23, 24] {
                let lab = |color: Srgba| {
                    let c = Color::from(color).to_linear();
                    Oklab::from_color(LinSrgb::new(c.red, c.green, c.blue))
                };
                let lift = lab(samples[index].inner_edge).l - lab(samples[index].primary).l;
                assert!(
                    (0.025..0.075).contains(&lift),
                    "50% coverage must reach an eighth of the way inward from either end: {index}, lift={lift}"
                );
            }
            let disabled = &samples[25];
            for (edge, body) in [
                (disabled.note_edge.red, disabled.primary.red),
                (disabled.note_edge.green, disabled.primary.green),
                (disabled.note_edge.blue, disabled.primary.blue),
            ] {
                assert!(
                    (edge - body).abs() < 0.005,
                    "zero edge boost must restore the uniform fill"
                );
            }

            for index in [9, 10, 12, 13, 15] {
                let sample = &samples[index];
                assert_eq!(
                    sample.edge_glow, 0.0,
                    "unexpected glow far from the moving regions: {sample:?}"
                );
                assert_eq!(
                    sample.moving_glow, 0.0,
                    "moving regions should have sharp edges without bloom: {sample:?}"
                );
                for pixels in &sample.moving_pixels {
                    let expected =
                        displayed_segment_color(TEST_NOTE_LIGHTNESS, ScenePalette::Aurora, 1);
                    for pixel in pixels {
                        assert!(
                            (pixel.red - expected.red).abs() < 0.02
                                && (pixel.green - expected.green).abs() < 0.02
                                && (pixel.blue - expected.blue).abs() < 0.02,
                            "moving regions must span the viewport with the same note lightness: {sample:?}, expected {expected:?}"
                        );
                    }
                }
                let expected_width = sample.size.max_element() as f32 / 12.0;
                assert!(
                    (sample.moving_width as f32 - expected_width).abs() <= 2.0,
                    "moving regions must retain pitch-region width through resizing: {sample:?}"
                );
            }
            for index in [12, 13] {
                let sample = &samples[index];
                assert!(
                    sample.size.y > sample.size.x,
                    "expected portrait: {sample:?}"
                );
                let expected =
                    displayed_segment_color(TEST_NOTE_LIGHTNESS, ScenePalette::Aurora, 2);
                assert!(
                    (sample.primary.red - expected.red).abs() < 0.005
                        && (sample.primary.green - expected.green).abs() < 0.005
                        && (sample.primary.blue - expected.blue).abs() < 0.005,
                    "C must start at the bottom in portrait: {sample:?}"
                );
                assert_eq!(
                    sample.last_pitch,
                    Color::BLACK.to_srgba(),
                    "B must retain the idle background at the top: {sample:?}"
                );
            }
            assert!(samples[15].size.x > samples[15].size.y);
            assert!(
                samples[11].moving_glow > 0.0 && samples[14].moving_glow > 0.0,
                "moving regions must feed bloom in both orientations"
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
                let expected = displayed_segment_color(TEST_NOTE_LIGHTNESS, palette, 2);
                let actual = samples[sample].primary;
                assert!((actual.red - expected.red).abs() < 0.005);
                assert!((actual.green - expected.green).abs() < 0.005);
                assert!((actual.blue - expected.blue).abs() < 0.005);
                let base = segment_color(TEST_NOTE_LIGHTNESS, palette).to_linear();
                let expected =
                    Color::linear_rgb(base.red * 0.5, base.green * 0.5, base.blue * 0.5).to_srgba();
                let actual = samples[sample].fading;
                assert!(
                    (actual.red - expected.red).abs() < 0.005
                        && (actual.green - expected.green).abs() < 0.005
                        && (actual.blue - expected.blue).abs() < 0.005,
                    "a note halfway through the four-beat fade must render at 50% opacity: {actual:?} vs {expected:?}"
                );
            }
            assert!(
                samples
                    .iter()
                    .take(23)
                    .all(|sample| sample.toolbar == samples[0].toolbar)
            );
            println!(
                "Native scene bloom verified: {samples:?}; screenshots: {}",
                directory.display()
            );
        }
    }
}
