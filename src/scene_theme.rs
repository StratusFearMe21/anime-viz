//! SongFormer stage transitions, ten scene palettes, and a filled HDR star wipe.

use std::collections::VecDeque;

use bevy::{
    asset::RenderAssetUsages,
    camera::visibility::RenderLayers,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
    window::PrimaryWindow,
};
use palette::{FromColor, LinSrgb, Mix, Oklab, Srgb};
use rand::{Rng, seq::SliceRandom};

use crate::{
    midi_playback::{MidiPlayback, MidiPlaybackSystems, MidiSeekEvent, MidiSongStageEvent},
    player::{MusicPlayer, PlaybackTime},
    settings::{PaletteSettings, TransitionSettings, VisualSettings},
};

/// Total musical beats for the star's growth/fade-in and covering fade-out.
#[cfg(test)]
const STAR_WIPE_BEATS: f64 = 2.0;
#[cfg(test)]
const STAR_COVER_FRACTION: f64 = 0.55;
#[cfg(test)]
const STAR_INNER_RADIUS: f32 = 0.45;
#[cfg(test)]
const STAR_FADE_BRIGHTNESS: f32 = 0.5;
#[cfg(test)]
const STAR_BRIGHTNESS: f32 = 4.0;
/// Preferred minimum weighted Oklab distance between neighboring scene palettes.
#[cfg(test)]
const MIN_PALETTE_DISTANCE: f32 = 0.22;

pub use crate::settings::ScenePalette;

impl ScenePalette {
    pub const ALL: [Self; 10] = [
        Self::Neon,
        Self::Aurora,
        Self::Electric,
        Self::Sunset,
        Self::Arcade,
        Self::Tropical,
        Self::Jewel,
        Self::Candy,
        Self::Cosmic,
        Self::FlameAndIce,
    ];

    #[cfg(test)]
    fn colors(self) -> [Srgb<f32>; 3] {
        self.colors_with(&PaletteSettings::default())
    }

    fn colors_with(self, settings: &PaletteSettings) -> [Srgb<f32>; 3] {
        settings.colors[self as usize].map(|rgb| {
            Srgb::new(
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
            )
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Neon => "Neon",
            Self::Aurora => "Aurora",
            Self::Electric => "Electric",
            Self::Sunset => "Sunset",
            Self::Arcade => "Arcade",
            Self::Tropical => "Tropical",
            Self::Jewel => "Jewel",
            Self::Candy => "Candy",
            Self::Cosmic => "Cosmic",
            Self::FlameAndIce => "Flame & ice",
        }
    }

    /// Compare matching color roles, prioritizing the background/dancer color.
    #[cfg(test)]
    fn perceptual_distance(self, other: Self) -> f32 {
        self.distance_with(other, &PaletteSettings::default())
    }
    fn distance_with(self, other: Self, settings: &PaletteSettings) -> f32 {
        self.colors_with(settings)
            .into_iter()
            .zip(other.colors_with(settings))
            .zip(settings.distance_weights.map(|weight| {
                weight
                    / settings
                        .distance_weights
                        .iter()
                        .sum::<f32>()
                        .max(f32::EPSILON)
            }))
            .map(|((first, second), weight)| {
                let first: Oklab<f32> = Oklab::from_color(first);
                let second: Oklab<f32> = Oklab::from_color(second);
                weight
                    * ((first.l - second.l).powi(2)
                        + (first.a - second.a).powi(2)
                        + (first.b - second.b).powi(2))
            })
            .sum::<f32>()
            .sqrt()
    }

    #[cfg(test)]
    pub fn primary_srgb(self) -> Srgb<f32> {
        self.primary_with(&PaletteSettings::default())
    }
    pub fn primary_with(self, settings: &PaletteSettings) -> Srgb<f32> {
        self.colors_with(settings)[0]
    }

    #[cfg(test)]
    fn wipe_tint(self) -> LinearRgba {
        self.wipe_tint_with(&PaletteSettings::default())
    }
    pub(crate) fn wipe_tint_with(self, settings: &PaletteSettings) -> LinearRgba {
        let rgb = self.colors_with(settings)[1].into_linear();
        LinearRgba::rgb(rgb.red, rgb.green, rgb.blue)
    }

    /// Song-wide track positions span the Oklab gradient; velocity scales luminance
    /// in linear RGB, preserving the blended chromaticity and opaque stroke.
    #[cfg(test)]
    pub fn note_color(self, track_blend: f32, velocity: u8) -> Color {
        self.note_color_with(track_blend, velocity, &PaletteSettings::default())
    }
    pub fn note_color_with(
        self,
        track_blend: f32,
        velocity: u8,
        settings: &PaletteSettings,
    ) -> Color {
        let [_, low, high] = self.colors_with(settings);
        let low: Oklab<f32> = Oklab::from_color(low);
        let high: Oklab<f32> = Oklab::from_color(high);
        let mixed = low.mix(high, track_blend.clamp(0.0, 1.0));
        let rgb: LinSrgb<f32> = LinSrgb::from_color(mixed);
        let gain = f32::from(velocity.min(127)) / 127.0 * settings.note_brightness_gain;
        Color::linear_rgb(rgb.red * gain, rgb.green * gain, rgb.blue * gain)
    }
}

const PALETTE_COUNT: usize = ScenePalette::ALL.len();

#[cfg(test)]
fn shuffled_palettes(minimum: f32, rng: &mut impl Rng) -> [ScenePalette; PALETTE_COUNT] {
    shuffled_palettes_with(minimum, rng, &PaletteSettings::default())
}
fn shuffled_palettes_with(
    minimum: f32,
    rng: &mut impl Rng,
    settings: &PaletteSettings,
) -> [ScenePalette; PALETTE_COUNT] {
    let distances: [[f32; PALETTE_COUNT]; PALETTE_COUNT] = std::array::from_fn(|first| {
        std::array::from_fn(|second| {
            ScenePalette::ALL[first].distance_with(ScenePalette::ALL[second], settings)
        })
    });
    let mut order: [usize; PALETTE_COUNT] = std::array::from_fn(|index| index);
    order.shuffle(rng);
    let mut minimum = minimum;
    while !arrange_palette_cycle(&mut order, &distances, 1, minimum) {
        // If future palette/threshold edits make the target impossible, use the
        // largest feasible separation below it instead of retrying indefinitely.
        minimum = distances
            .iter()
            .flatten()
            .copied()
            .filter(|&distance| distance < minimum)
            .max_by(f32::total_cmp)
            .unwrap_or(0.0);
    }
    order.map(|index| ScenePalette::ALL[index])
}

fn arrange_palette_cycle(
    order: &mut [usize],
    distances: &[[f32; PALETTE_COUNT]; PALETTE_COUNT],
    slot: usize,
    minimum: f32,
) -> bool {
    // Search in shuffled order, keeping the randomly selected starting palette.
    for next in slot..order.len() {
        let candidate = order[next];
        if distances[order[slot - 1]][candidate] < minimum
            || (slot + 1 == order.len() && distances[candidate][order[0]] < minimum)
        {
            continue;
        }
        order.swap(slot, next);
        if slot + 1 == order.len() || arrange_palette_cycle(order, distances, slot + 1, minimum) {
            return true;
        }
        order.swap(slot, next);
    }
    false
}

pub struct SceneThemePlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct SceneThemeSystems;

impl Plugin for SceneThemePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ScenePalette>()
            .init_resource::<StageTheme>()
            .add_systems(Startup, setup_star)
            .add_systems(
                Update,
                (reset_on_seek, update_theme, draw_star)
                    .chain()
                    .in_set(SceneThemeSystems)
                    .after(MidiPlaybackSystems),
            );
    }
}

struct Wipe {
    start_seconds: f64,
    elapsed_beats: f64,
    #[cfg(test)]
    color: LinearRgba,
    timing: Option<(f64, f64)>,
    source: ScenePalette,
    target: ScenePalette,
    switched: bool,
}

#[derive(Resource)]
pub(crate) struct StageTheme {
    song: Option<Entity>,
    stage: Option<String>,
    clock: f64,
    wipes: VecDeque<Wipe>,
    palette_order: [ScenePalette; ScenePalette::ALL.len()],
    #[cfg(test)]
    preview: bool,
}

impl Default for StageTheme {
    fn default() -> Self {
        Self {
            song: None,
            stage: None,
            clock: 0.0,
            wipes: VecDeque::new(),
            palette_order: ScenePalette::ALL,
            #[cfg(test)]
            preview: false,
        }
    }
}

impl StageTheme {
    pub(crate) fn palette_for_section(&self, section: usize) -> ScenePalette {
        self.palette_order[section % self.palette_order.len()]
    }
    /// Snap to the destination stage without replaying wipes crossed by a seek.
    fn seek_to(
        &mut self,
        seconds: f64,
        stages: &[crate::midi::SongStage],
        palette: &mut ScenePalette,
    ) {
        self.stage = None;
        self.wipes.clear();
        self.clock = seconds;
        *palette = self.palette_order[0];
        let Some(song) = self.song else {
            return;
        };
        for stage in stages {
            self.stage(
                &MidiSongStageEvent {
                    song,
                    seconds: stage.seconds,
                    label: stage.label.clone(),
                },
                *palette,
            );
            if let Some(wipe) = self.wipes.pop_front() {
                *palette = wipe.target;
            }
        }
    }

    #[cfg(test)]
    fn sync_song(&mut self, song: Option<Entity>, palette: &mut ScenePalette, rng: &mut impl Rng) {
        self.sync_song_with(song, palette, rng, &PaletteSettings::default());
    }
    fn sync_song_with(
        &mut self,
        song: Option<Entity>,
        palette: &mut ScenePalette,
        rng: &mut impl Rng,
        settings: &PaletteSettings,
    ) {
        if let Some(song) = song
            && self.song != Some(song)
        {
            *self = Self {
                song: Some(song),
                ..default()
            };
            self.palette_order = shuffled_palettes_with(settings.minimum_distance, rng, settings);
            *palette = self.palette_order[0];
        }
    }

    fn next_palette(&self, current: ScenePalette) -> ScenePalette {
        let index = self
            .palette_order
            .iter()
            .position(|&palette| palette == current)
            .expect("each palette must appear in the song's cycle");
        self.palette_order[(index + 1) % self.palette_order.len()]
    }

    fn stage(&mut self, event: &MidiSongStageEvent, palette: ScenePalette) {
        let label = event.label.trim().to_ascii_lowercase();
        if self.song != Some(event.song)
            || !event.seconds.is_finite()
            || label.is_empty()
            || matches!(label.as_str(), "silent" | "silence")
        {
            return;
        }
        if self.stage.as_ref() == Some(&label) {
            return;
        }
        let previous = self.stage.replace(label);
        if previous.is_none() {
            return;
        }
        // A queued transition starts in the palette revealed by its predecessor.
        // Capture color 2 now so switching palettes cannot recolor the fade-out.
        let source = self.wipes.back().map_or(palette, |wipe| wipe.target);
        self.wipes.push_back(Wipe {
            start_seconds: event.seconds,
            elapsed_beats: 0.0,
            #[cfg(test)]
            color: source.wipe_tint_with(&PaletteSettings::default()),
            timing: None,
            source,
            target: self.next_palette(source),
            switched: false,
        });
    }

    #[cfg(test)]
    fn advance_to(&mut self, clock: f64, bpm: f64, palette: &mut ScenePalette) {
        self.advance_with(clock, bpm, palette, &TransitionSettings::default());
    }
    #[cfg(test)]
    fn advance_with(
        &mut self,
        clock: f64,
        bpm: f64,
        palette: &mut ScenePalette,
        settings: &TransitionSettings,
    ) {
        self.advance_on_clock(clock, bpm, palette, settings, None);
    }
    fn advance_on_clock(
        &mut self,
        clock: f64,
        bpm: f64,
        palette: &mut ScenePalette,
        settings: &TransitionSettings,
        playback: Option<&MidiPlayback>,
    ) {
        if !clock.is_finite() || !bpm.is_finite() || bpm <= 0.0 {
            return;
        }
        let beats_per_second = bpm / 60.0;
        let mut cursor = self.clock;
        self.clock = clock.max(self.clock);
        while let Some(wipe) = self.wipes.front_mut() {
            // Count sampler movement in musical beats instead of capturing a
            // duration in seconds. BPM edits change speed without changing phase.
            // A queued wipe starts after both its own marker and the prior wipe.
            cursor = cursor.max(wipe.start_seconds);
            let available_beats = playback
                .map_or((self.clock - cursor).max(0.0) * beats_per_second, |p| {
                    (p.beats_at_seconds(self.clock) - p.beats_at_seconds(cursor)).max(0.0)
                });
            #[cfg(test)]
            let available_beats = if self.preview { 0.0 } else { available_beats };
            let (duration, cover) = *wipe
                .timing
                .get_or_insert((settings.wipe_beats, settings.cover_fraction));
            let remaining_beats = duration - wipe.elapsed_beats;
            let finished = available_beats >= remaining_beats;
            if finished {
                wipe.elapsed_beats = duration;
            } else {
                wipe.elapsed_beats += available_beats;
            }
            if !wipe.switched && wipe.elapsed_beats >= duration * cover {
                *palette = wipe.target;
                wipe.switched = true;
            }
            if !finished {
                break;
            }
            cursor = playback.map_or(cursor + remaining_beats / beats_per_second, |p| {
                p.seconds_at_beat(p.beats_at_seconds(cursor) + remaining_beats)
            });
            self.wipes.pop_front();
        }
    }

    fn progress(&self) -> Option<f64> {
        let wipe = self.wipes.front()?;
        let progress = wipe.elapsed_beats / wipe.timing.map_or(2.0, |timing| timing.0);
        (progress > 0.0 && progress < 1.0).then_some(progress)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn preview_wipe(&mut self, palette: ScenePalette, progress: f64) {
        // Hold exactly one phase during GPU captures, including uneven frames.
        self.preview = true;
        self.wipes.clear();
        self.wipes.push_back(Wipe {
            start_seconds: self.clock,
            elapsed_beats: progress * STAR_WIPE_BEATS,
            color: palette.wipe_tint_with(&PaletteSettings::default()),
            timing: Some((2.0, 0.55)),
            source: palette,
            target: self.next_palette(palette),
            switched: false,
        });
    }
}

fn reset_on_seek(
    mut seeks: MessageReader<MidiSeekEvent>,
    player: Res<MusicPlayer>,
    playbacks: Query<&MidiPlayback>,
    mut theme: ResMut<StageTheme>,
    mut palette: ResMut<ScenePalette>,
    settings: Res<VisualSettings>,
) {
    for seek in seeks
        .read()
        .filter(|seek| Some(seek.song) == player.song_entity())
    {
        theme.sync_song_with(
            Some(seek.song),
            &mut palette,
            &mut rand::rng(),
            &settings.palettes,
        );
        let stages = playbacks
            .get(seek.song)
            .map_or(&[][..], |playback| playback.stages_through(seek.seconds));
        theme.seek_to(seek.seconds, stages, &mut palette);
    }
}

fn update_theme(
    player: Res<MusicPlayer>,
    playbacks: Query<&MidiPlayback>,
    mut stages: MessageReader<MidiSongStageEvent>,
    time: PlaybackTime,
    mut theme: ResMut<StageTheme>,
    mut palette: ResMut<ScenePalette>,
    configuration: (Option<Res<VisualSettings>>, Local<ScenePalette>),
) {
    let (settings, mut previous_idle) = configuration;
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let mut next_palette = if theme.song.is_none()
        && player.song_entity().is_none()
        && *previous_idle != settings.palettes.idle_palette
    {
        settings.palettes.idle_palette
    } else {
        *palette
    };
    *previous_idle = settings.palettes.idle_palette;
    theme.sync_song_with(
        player.song_entity(),
        &mut next_palette,
        &mut rand::rng(),
        &settings.palettes,
    );
    for stage in stages.read() {
        theme.stage(stage, next_palette);
    }
    let clock = if let Some(playback) = theme.song.and_then(|song| playbacks.get(song).ok()) {
        playback.position_seconds().unwrap_or(theme.clock)
    } else {
        theme.clock + time.delta_seconds()
    };
    let bpm = player.tempo().map_or(120.0, |(bpm, _)| bpm);
    let playback = theme.song.and_then(|song| playbacks.get(song).ok());
    theme.advance_on_clock(
        clock,
        bpm,
        &mut next_palette,
        &settings.transitions,
        playback,
    );
    if next_palette != *palette {
        *palette = next_palette;
    }
}

#[derive(Component)]
struct StarWipe;

#[cfg(test)]
fn star_mesh() -> Mesh {
    star_mesh_with(&TransitionSettings::default())
}

fn star_mesh_with(settings: &TransitionSettings) -> Mesh {
    let mut positions = vec![[0.0, 0.0, 0.0]];
    let vertices = settings.points * 2;
    for index in 0..vertices {
        let angle = settings.rotation_degrees.to_radians()
            + index as f32 * std::f32::consts::TAU / vertices as f32;
        let radius = if index % 2 == 0 {
            1.0
        } else {
            settings.inner_radius
        };
        positions.push([radius * angle.cos(), radius * angle.sin(), 0.0]);
    }
    let indices = (0..vertices)
        .flat_map(|index| [0, index + 1, (index + 1) % vertices + 1])
        .collect();
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_indices(Indices::U32(indices))
}

fn setup_star(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
    settings: Option<Res<VisualSettings>>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    commands.spawn((
        Name::new("Song stage star wipe"),
        StarWipe,
        Mesh2d(meshes.add(star_mesh_with(&settings.transitions))),
        MeshMaterial2d(materials.add(ColorMaterial {
            color: Color::NONE,
            ..default()
        })),
        Transform::from_xyz(0.0, 0.0, 100.0),
        Visibility::Hidden,
        RenderLayers::layer(3),
    ));
}

#[cfg(test)]
fn wipe_style(progress: f64, size: Vec2) -> (f32, f32) {
    wipe_style_with(progress, size, &TransitionSettings::default(), 0.55)
}
pub(crate) fn wipe_style_with(
    progress: f64,
    size: Vec2,
    settings: &TransitionSettings,
    cover: f64,
) -> (f32, f32) {
    // Shallow points can have an edge closer to the center than an inner vertex.
    // Keep the original radius at the default ratio, and cover the edge too.
    let angle = std::f32::consts::PI / settings.points as f32;
    let inner = settings.inner_radius;
    let boundary = if inner > angle.cos() {
        inner * angle.sin() / Vec2::new(1.0 - inner * angle.cos(), inner * angle.sin()).length()
    } else {
        inner
    };
    let maximum = (size.length() * 0.5 + settings.coverage_margin) / boundary;
    let radius = maximum * settings.growth_curve.sample((progress / cover) as f32);
    let fade_in = settings.fade_curve.sample((progress / cover) as f32);
    let fade_out = 1.0
        - settings
            .fade_curve
            .sample(((progress - cover) / (1.0 - cover)) as f32);
    (radius, fade_in * fade_out)
}

#[cfg(test)]
fn wipe_color(color: LinearRgba, opacity: f32) -> Color {
    wipe_color_with(color, opacity, &TransitionSettings::default())
}
pub(crate) fn wipe_color_with(
    color: LinearRgba,
    opacity: f32,
    settings: &TransitionSettings,
) -> Color {
    // Leave headroom for additive bloom during the visible fade, adding HDR
    // glow near full opacity. Scale the captured color in linear RGB.
    let boost = settings
        .brightness_curve
        .sample((opacity - settings.hdr_boost_start) / (1.0 - settings.hdr_boost_start));
    let brightness =
        settings.fade_brightness + (settings.peak_brightness - settings.fade_brightness) * boost;
    Color::linear_rgba(
        color.red * brightness,
        color.green * brightness,
        color.blue * brightness,
        opacity,
    )
}

fn draw_star(
    windows: Query<&Window, With<PrimaryWindow>>,
    theme: Res<StageTheme>,
    mut stars: Query<
        (
            &mut Transform,
            &mut Visibility,
            &MeshMaterial2d<ColorMaterial>,
            &Mesh2d,
        ),
        With<StarWipe>,
    >,
    mut materials: ResMut<Assets<ColorMaterial>>,
    settings: Option<Res<VisualSettings>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut previous_mesh: Local<Option<(u32, f32, f32)>>,
) {
    let settings = settings.as_deref().cloned().unwrap_or_default();
    let Ok(window) = windows.single() else {
        return;
    };
    let mesh_style = (
        settings.transitions.points,
        settings.transitions.inner_radius,
        settings.transitions.rotation_degrees,
    );
    let rebuild = *previous_mesh != Some(mesh_style);
    *previous_mesh = Some(mesh_style);
    for (mut transform, mut visibility, material, mesh) in &mut stars {
        if rebuild && let Some(mut asset) = meshes.get_mut(&mesh.0) {
            *asset = star_mesh_with(&settings.transitions);
        }
        let Some((progress, wipe)) = theme.progress().zip(theme.wipes.front()) else {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        };
        let (radius, opacity) = wipe_style_with(
            progress,
            Vec2::new(window.width(), window.height()),
            &settings.transitions,
            wipe.timing.map_or(0.55, |t| t.1),
        );
        transform.scale = Vec3::new(radius, radius, 1.0);
        *visibility = Visibility::Inherited;
        if let Some(mut material) = materials.get_mut(&material.0) {
            material.color = wipe_color_with(
                wipe.source.wipe_tint_with(&settings.palettes),
                opacity,
                &settings.transitions,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    #[test]
    fn idle_palette_edits_apply_without_overwriting_other_palette_changes() {
        let mut app = App::new();
        app.init_resource::<MusicPlayer>()
            .init_resource::<StageTheme>()
            .init_resource::<VisualSettings>()
            .init_resource::<Time<Real>>()
            .init_resource::<ScenePalette>()
            .add_message::<MidiSongStageEvent>()
            .add_systems(Update, update_theme);
        app.update();
        *app.world_mut().resource_mut::<ScenePalette>() = ScenePalette::Aurora;
        app.update();
        assert_eq!(
            *app.world().resource::<ScenePalette>(),
            ScenePalette::Aurora
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .palettes
            .idle_palette = ScenePalette::Candy;
        app.update();
        assert_eq!(*app.world().resource::<ScenePalette>(), ScenePalette::Candy);
    }

    #[test]
    fn transition_settings_change_star_geometry_but_keep_an_active_wipes_timing() {
        let mut settings = crate::settings::VisualSettings::default();
        let (mut theme, mut palette) = song_theme();
        theme.stage(&event(0.0, "intro"), palette);
        theme.stage(&event(0.0, "verse"), palette);
        theme.advance_with(0.25, 120.0, &mut palette, &settings.transitions);
        let before = theme.progress().unwrap();
        settings.transitions.wipe_beats = 20.0;
        settings.transitions.cover_fraction = 0.9;
        settings.transitions.points = 7;
        assert_eq!(star_mesh_with(&settings.transitions).count_vertices(), 15);
        theme.advance_with(0.25, 120.0, &mut palette, &settings.transitions);
        assert_eq!(theme.progress(), Some(before));
        theme.advance_with(1.01, 120.0, &mut palette, &settings.transitions);
        assert!(theme.wipes.is_empty());
    }

    #[test]
    fn shallow_star_points_still_cover_the_viewport_at_the_palette_switch() {
        let settings = TransitionSettings {
            points: 3,
            inner_radius: 0.99,
            coverage_margin: 0.0,
            ..default()
        };
        let size = Vec2::new(2000.0, 500.0);
        let (radius, _) = wipe_style_with(0.55, size, &settings, 0.55);
        let mesh = star_mesh_with(&settings);
        let bevy::mesh::VertexAttributeValues::Float32x3(vertices) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
        else {
            panic!("expected positions")
        };
        let polygon = &vertices[1..];
        let nearest_boundary = (0..polygon.len())
            .map(|i| {
                let a = Vec2::new(polygon[i][0], polygon[i][1]);
                let b = polygon[(i + 1) % polygon.len()];
                let edge = Vec2::new(b[0], b[1]) - a;
                (a + edge * (-a.dot(edge) / edge.length_squared()).clamp(0.0, 1.0)).length()
            })
            .fold(f32::INFINITY, f32::min);
        assert!(radius * nearest_boundary >= size.length() * 0.5 - 0.001);
    }

    fn song_theme() -> (StageTheme, ScenePalette) {
        let mut theme = StageTheme::default();
        let mut palette = ScenePalette::default();
        theme.sync_song(
            Some(Entity::PLACEHOLDER),
            &mut palette,
            &mut StdRng::seed_from_u64(42),
        );
        (theme, palette)
    }

    #[test]
    fn seeking_restores_stage_colors_in_both_directions_without_replaying_wipes_or_reshuffling() {
        let (mut theme, mut palette) = song_theme();
        let order = theme.palette_order;
        let playback = MidiPlayback::new(crate::midi::MidiSequence {
            stages: [
                (0.0, "silent"),
                (0.5, "intro"),
                (1.0, "verse"),
                (1.25, "verse"),
                (1.5, "silent"),
                (2.0, "chorus"),
            ]
            .into_iter()
            .map(|(seconds, label)| crate::midi::SongStage {
                seconds,
                label: label.into(),
            })
            .collect(),
            ..default()
        });
        theme.seek_to(2.0, playback.stages_through(2.0), &mut palette);
        assert_eq!(palette, order[2]);
        assert_eq!(theme.stage.as_deref(), Some("chorus"));
        assert!(theme.wipes.is_empty());
        theme.stage(&event(2.5, "chorus"), palette);
        assert!(theme.wipes.is_empty());
        theme.stage(&event(3.0, "verse"), palette);
        assert_eq!(theme.wipes.front().unwrap().target, order[3]);
        theme.seek_to(0.75, playback.stages_through(0.75), &mut palette);
        assert_eq!(palette, order[0]);
        assert_eq!(theme.stage.as_deref(), Some("intro"));
        assert!(theme.wipes.is_empty());
        assert_eq!(theme.clock, 0.75);
        theme.seek_to(0.0, playback.stages_through(0.0), &mut palette);
        assert!(theme.stage.is_none());
        assert_eq!(theme.palette_order, order);
    }

    #[test]
    fn song_loading_shuffles_all_palettes_once_and_preserves_the_cycle_until_replacement() {
        let mut rng = StdRng::seed_from_u64(20261116);
        let mut theme = StageTheme::default();
        let mut palette = ScenePalette::default();
        theme.sync_song(None, &mut palette, &mut rng);
        assert_eq!(palette, ScenePalette::Neon); // Idle before the first song.
        theme.sync_song(Some(Entity::PLACEHOLDER), &mut palette, &mut rng);
        let first_order = theme.palette_order;
        assert_ne!(first_order, ScenePalette::ALL);
        for expected in ScenePalette::ALL {
            assert_eq!(
                first_order
                    .iter()
                    .filter(|&&value| value == expected)
                    .count(),
                1
            );
        }
        assert_eq!(palette, first_order[0]);
        theme.stage(&event(0.0, "intro"), palette);
        theme.stage(&event(0.0, "verse"), palette);
        theme.advance_to(STAR_WIPE_BEATS * 0.5 * 0.75, 120.0, &mut palette);
        assert_eq!(palette, first_order[1]);
        let progress = theme.progress();
        // Neither pause/resume nor natural completion creates a new song entity.
        for song in [Some(Entity::PLACEHOLDER), None, Some(Entity::PLACEHOLDER)] {
            theme.sync_song(song, &mut palette, &mut rng);
            assert_eq!(theme.palette_order, first_order);
            assert_eq!(palette, first_order[1]);
            assert_eq!(theme.progress(), progress);
        }
        // Reloading even the same file creates a fresh entity and a fresh shuffle.
        theme.sync_song(
            Some(Entity::from_raw_u32(7).unwrap()),
            &mut palette,
            &mut rng,
        );
        assert_ne!(theme.palette_order, first_order);
        assert_eq!(palette, theme.palette_order[0]);
        assert!(theme.stage.is_none() && theme.wipes.is_empty());
        assert_eq!(theme.clock, 0.0);
        for expected in ScenePalette::ALL {
            assert_eq!(
                theme
                    .palette_order
                    .iter()
                    .filter(|&&value| value == expected)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn perceptual_distance_separates_similar_color_trios_from_distinct_palettes() {
        for (first, second) in [
            (ScenePalette::Aurora, ScenePalette::Jewel),
            (ScenePalette::Aurora, ScenePalette::Tropical),
            (ScenePalette::Tropical, ScenePalette::Jewel),
            (ScenePalette::Candy, ScenePalette::Cosmic),
            (ScenePalette::Arcade, ScenePalette::FlameAndIce),
        ] {
            assert!(
                first.perceptual_distance(second) < MIN_PALETTE_DISTANCE,
                "similar pair should be avoided: {first:?}, {second:?}"
            );
        }
        for (first, second) in [
            (ScenePalette::Neon, ScenePalette::Arcade),
            (ScenePalette::Tropical, ScenePalette::Candy),
            (ScenePalette::Electric, ScenePalette::Sunset),
        ] {
            assert!(
                first.perceptual_distance(second) >= MIN_PALETTE_DISTANCE,
                "distinct pair should be allowed: {first:?}, {second:?}"
            );
        }
        for palette in ScenePalette::ALL {
            assert_eq!(palette.perceptual_distance(palette), 0.0);
        }
    }

    #[test]
    fn shuffled_cycles_avoid_similar_neighbors_including_the_wrap_and_stay_random() {
        let mut distinct_cycles = Vec::new();
        let mut starts = [false; PALETTE_COUNT];
        for seed in 0..128 {
            let order = shuffled_palettes(MIN_PALETTE_DISTANCE, &mut StdRng::seed_from_u64(seed));
            for (index, palette) in ScenePalette::ALL.into_iter().enumerate() {
                assert_eq!(order.iter().filter(|&&entry| entry == palette).count(), 1);
                if order[0] == palette {
                    starts[index] = true;
                }
            }
            for index in 0..order.len() {
                let first = order[index];
                let second = order[(index + 1) % order.len()];
                assert!(
                    first.perceptual_distance(second) >= MIN_PALETTE_DISTANCE,
                    "seed {seed}: {first:?} followed by {second:?}"
                );
            }
            // Normalize rotations to verify that randomness changes the cycle,
            // rather than merely choosing a different start in one fixed order.
            let mut normalized = order;
            let start = normalized
                .iter()
                .position(|&palette| palette == ScenePalette::Neon)
                .unwrap();
            normalized.rotate_left(start);
            if !distinct_cycles.contains(&normalized) {
                distinct_cycles.push(normalized);
            }
        }
        assert!(starts.into_iter().all(|seen| seen));
        assert!(distinct_cycles.len() > 1);
        let first = shuffled_palettes(MIN_PALETTE_DISTANCE, &mut StdRng::seed_from_u64(42));
        let repeated = shuffled_palettes(MIN_PALETTE_DISTANCE, &mut StdRng::seed_from_u64(42));
        assert_eq!(first, repeated);
    }

    #[test]
    fn impossible_palette_threshold_falls_back_to_a_feasible_separated_cycle() {
        let order = shuffled_palettes(1.0, &mut StdRng::seed_from_u64(42));
        for palette in ScenePalette::ALL {
            assert_eq!(order.iter().filter(|&&entry| entry == palette).count(), 1);
        }
        for index in 0..order.len() {
            assert!(
                order[index].perceptual_distance(order[(index + 1) % order.len()])
                    >= MIN_PALETTE_DISTANCE
            );
        }
    }

    fn lab(color: Color) -> Oklab<f32> {
        let rgb = color.to_linear();
        Oklab::from_color(LinSrgb::new(rgb.red, rgb.green, rgb.blue))
    }

    #[test]
    fn track_blend_spans_each_palettes_second_and_third_colors_in_oklab() {
        for palette in ScenePalette::ALL {
            let [_, low, high] = palette.colors();
            for (blend, endpoint) in [(0.0, low), (1.0, high)] {
                let rgb = palette.note_color(blend, 127).to_srgba();
                assert!((rgb.red - endpoint.red).abs() < 1e-5);
                assert!((rgb.green - endpoint.green).abs() < 1e-5);
                assert!((rgb.blue - endpoint.blue).abs() < 1e-5);
            }
            let start = lab(palette.note_color(0.0, 127));
            let end = lab(palette.note_color(1.0, 127));
            let mut previous = start;
            for key in 1..=127 {
                let actual = lab(palette.note_color(key as f32 / 127.0, 127));
                // Successive blend positions take even steps in perceptual space.
                // Allow the small boundary correction when mapping into sRGB.
                let step = [
                    actual.l - previous.l,
                    actual.a - previous.a,
                    actual.b - previous.b,
                ];
                for (actual, full) in
                    step.into_iter()
                        .zip([end.l - start.l, end.a - start.a, end.b - start.b])
                {
                    assert!((actual - full / 127.0).abs() < 0.0002, "{palette:?}, {key}");
                }
                previous = actual;
            }
        }
        // An sRGB component blend would land on a different midpoint.
        let [_, low, high] = ScenePalette::Aurora.colors();
        let rgb_midpoint = Oklab::from_color(low.mix(high, 64.0 / 127.0));
        let midpoint = lab(ScenePalette::Aurora.note_color(64.0 / 127.0, 127));
        assert!((midpoint.l - rgb_midpoint.l).abs() > 0.001);
    }

    #[test]
    fn velocity_scales_linear_luminance_without_changing_track_color_or_alpha() {
        let luminance = |rgb: LinearRgba| 0.2126 * rgb.red + 0.7152 * rgb.green + 0.0722 * rgb.blue;
        for palette in ScenePalette::ALL {
            for key in 0..=127 {
                let blend = key as f32 / 127.0;
                let peak = palette.note_color(blend, 127).to_linear();
                let mut previous = -1.0;
                for velocity in [0, 1, 32, 64, 100, 127] {
                    let actual = palette.note_color(blend, velocity).to_linear();
                    let gain = f32::from(velocity) / 127.0;
                    assert!((luminance(actual) / luminance(peak) - gain).abs() < 1e-6);
                    assert!(luminance(actual) > previous);
                    previous = luminance(actual);
                    assert_eq!(actual.alpha, 1.0);
                    assert!((actual.red - peak.red * gain).abs() < 1e-6);
                    assert!((actual.green - peak.green * gain).abs() < 1e-6);
                    assert!((actual.blue - peak.blue * gain).abs() < 1e-6);
                }
            }
        }
    }

    fn event(seconds: f64, label: &str) -> MidiSongStageEvent {
        MidiSongStageEvent {
            song: Entity::PLACEHOLDER,
            seconds,
            label: label.into(),
        }
    }

    #[test]
    fn stages_skip_initial_silence_and_repeats_and_switch_only_when_covered() {
        let (mut theme, mut palette) = song_theme();
        let order = theme.palette_order;
        for (seconds, label) in [
            (0.0, "silent"),
            (1.0, "Intro"),
            (2.0, "intro"),
            (3.0, " SILENT "),
            (4.0, "intro"),
        ] {
            theme.stage(&event(seconds, label), palette);
        }
        assert!(theme.wipes.is_empty());
        let duration = STAR_WIPE_BEATS * 0.5;
        theme.stage(&event(5.0, "verse"), palette);
        theme.advance_to(5.0 + duration * 0.4, 120.0, &mut palette);
        assert_eq!(palette, order[0]);
        theme.advance_to(5.0 + duration * 0.56, 120.0, &mut palette);
        assert_eq!(palette, order[1]);
        theme.advance_to(5.0 + duration, 120.0, &mut palette);
        assert!(theme.progress().is_none());
        theme.stage(&event(8.0, "chorus"), palette);
        theme.advance_to(8.0 + duration, 120.0, &mut palette);
        assert_eq!(palette, order[2]);
    }

    #[test]
    fn rapid_stages_queue_and_hitches_catch_up_without_replaying_expired_wipes() {
        let (mut theme, mut palette) = song_theme();
        let order = theme.palette_order;
        let duration = STAR_WIPE_BEATS * 0.5;
        for (seconds, label) in [
            (0.0, "intro"),
            (1.0, "verse"),
            (1.0 + duration * 0.1, "chorus"),
            (1.0 + duration * 0.2, "bridge"),
        ] {
            theme.stage(&event(seconds, label), palette);
        }
        assert_eq!(theme.wipes.len(), 3);
        assert_eq!(
            theme
                .wipes
                .iter()
                .map(|wipe| wipe.color)
                .collect::<Vec<_>>(),
            [order[0], order[1], order[2]].map(ScenePalette::wipe_tint)
        );
        theme.advance_to(1.0 + duration * 1.5, 120.0, &mut palette);
        assert_eq!(palette, order[1]);
        assert_eq!(theme.wipes.len(), 2);
        assert!((theme.progress().unwrap() - 0.5).abs() < 1e-12);
        theme.advance_to(1.0 + duration * 2.0, 240.0, &mut palette);
        assert_eq!(palette, order[2]);
        assert_eq!(theme.wipes.len(), 1);
        assert!((theme.progress().unwrap() - 0.5).abs() < 1e-12);
        theme.advance_to(1.0 + duration * 4.0, 120.0, &mut palette);
        assert_eq!(palette, order[3]);
        assert!(theme.wipes.is_empty());
        theme.sync_song(
            Some(Entity::from_raw_u32(7).unwrap()),
            &mut palette,
            &mut StdRng::seed_from_u64(7),
        );
        assert_eq!(palette, theme.palette_order[0]);
        assert!(theme.stage.is_none());
    }

    #[test]
    fn stage_transitions_visit_all_ten_shuffled_palettes_and_wrap() {
        let (mut theme, mut palette) = song_theme();
        let order = theme.palette_order;
        theme.stage(&event(0.0, "intro"), palette);
        assert_eq!(palette, order[0]);
        for (index, expected) in order
            .into_iter()
            .cycle()
            .skip(1)
            .take(order.len())
            .enumerate()
        {
            let duration = STAR_WIPE_BEATS * 0.5;
            let seconds = (duration + 1.0) * (index + 1) as f64;
            let label = if index % 2 == 0 { "verse" } else { "chorus" };
            let source = palette;
            theme.stage(&event(seconds, label), palette);
            theme.advance_to(seconds + duration * 0.75, 120.0, &mut palette);
            assert_eq!(palette, expected);
            assert_eq!(theme.wipes.front().unwrap().color, source.wipe_tint());
            theme.advance_to(seconds + duration, 120.0, &mut palette);
            assert_eq!(palette, expected);
            assert!(theme.wipes.is_empty());
        }
    }

    #[test]
    fn wipes_count_musical_beats_across_tempo_edits_and_pauses_without_jumping() {
        for bpm in [60.0, 120.0, 240.0] {
            let (mut theme, mut palette) = song_theme();
            let order = theme.palette_order;
            theme.stage(&event(0.0, "intro"), palette);
            theme.stage(&event(0.0, "verse"), palette);
            let duration = STAR_WIPE_BEATS * 60.0 / bpm;
            let mut clock = duration * 0.25;
            theme.advance_to(clock, bpm, &mut palette);
            assert!((theme.progress().unwrap() - 0.25).abs() < 1e-12);

            // Pauses freeze sampler movement. Editing BPM must not jump phase.
            theme.advance_to(clock, bpm * 2.0, &mut palette);
            assert!((theme.progress().unwrap() - 0.25).abs() < 1e-12);
            clock += duration * 0.125;
            theme.advance_to(clock, bpm * 2.0, &mut palette);
            assert!((theme.progress().unwrap() - 0.5).abs() < 1e-12);
            assert_eq!(palette, order[0]);

            clock += duration * 0.5;
            theme.advance_to(clock, bpm * 0.5, &mut palette);
            assert!((theme.progress().unwrap() - 0.75).abs() < 1e-12);
            assert_eq!(palette, order[1]);
            clock += duration * 0.5;
            theme.advance_to(clock, bpm * 0.5, &mut palette);
            assert!(theme.wipes.is_empty());
        }
    }

    #[test]
    fn queued_wipes_integrate_the_map_and_catch_up_across_multiple_tempo_changes() {
        use crate::midi::{MergedTempoMap, MidiSequence, merge_transcriptions};
        let map = MergedTempoMap::from_beats(&[0.0, 0.5, 0.8, 1.3]).unwrap();
        let bytes = merge_transcriptions(&[], &[], &map, &[]).unwrap();
        let playback = MidiPlayback::new(MidiSequence::parse(&bytes).unwrap());
        let (mut theme, mut palette) = song_theme();
        theme.stage(&event(0.0, "intro"), palette);
        theme.stage(&event(0.0, "verse"), palette);
        theme.stage(&event(0.4, "chorus"), palette);
        theme.advance_on_clock(
            1.05,
            120.0,
            &mut palette,
            &TransitionSettings::default(),
            Some(&playback),
        );
        // The first wipe consumed two beats by 0.8 s; the queued wipe has
        // consumed half a beat by 1.05 s, even after crossing both tempo changes.
        assert_eq!(theme.wipes.len(), 1);
        assert!((theme.progress().unwrap() - 0.25).abs() < 1e-9);
        theme.advance_on_clock(
            1.05,
            120.0,
            &mut palette,
            &TransitionSettings::default(),
            Some(&playback),
        );
        assert!((theme.progress().unwrap() - 0.25).abs() < 1e-9);
    }

    #[test]
    fn final_wipe_finishes_using_real_time_after_audio_completion() {
        use bevy::ecs::system::RunSystemOnce;
        use std::time::Duration;

        let (mut theme, mut palette) = song_theme();
        let next = theme.palette_order[1];
        theme.stage(&event(0.0, "intro"), palette);
        theme.stage(&event(0.0, "verse"), palette);
        let duration = STAR_WIPE_BEATS * 0.5;
        theme.advance_to(duration * 0.25, 120.0, &mut palette);
        let mut app = App::new();
        app.init_resource::<MusicPlayer>()
            .init_resource::<Time<Real>>()
            .insert_resource(palette)
            .insert_resource(theme)
            .add_message::<MidiSongStageEvent>();
        for delta in [duration * 0.25, duration * 0.5] {
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .advance_by(Duration::from_secs_f64(delta));
            app.world_mut().run_system_once(update_theme).unwrap();
        }
        assert!(app.world().resource::<StageTheme>().wipes.is_empty());
        assert_eq!(*app.world().resource::<ScenePalette>(), next);
    }

    #[test]
    fn star_fades_remain_visible_before_the_hdr_covering_peak() {
        for palette in ScenePalette::ALL {
            let base = palette.wipe_tint();
            for progress in [0.08, 0.25, 0.775, 0.95] {
                let (_, opacity) = wipe_style(progress, Vec2::new(1280.0, 720.0));
                let color = wipe_color(base, opacity).to_linear();
                assert_eq!(color.alpha, opacity);
                for (channel, source) in [color.red, color.green, color.blue]
                    .into_iter()
                    .zip([base.red, base.green, base.blue])
                {
                    assert_eq!(channel, source * STAR_FADE_BRIGHTNESS);
                }
                // Over black, these are the actual blended linear RGB values.
                // They must remain below display white rather than clipping early.
                for channel in [color.red, color.green, color.blue] {
                    assert!((0.0..1.0).contains(&(channel * color.alpha)));
                }
            }
            assert_eq!(wipe_color(base, 0.0).to_linear().alpha, 0.0);
            assert_eq!(
                wipe_color(base, 1.0).to_linear(),
                LinearRgba::new(
                    base.red * STAR_BRIGHTNESS,
                    base.green * STAR_BRIGHTNESS,
                    base.blue * STAR_BRIGHTNESS,
                    1.0
                )
            );
        }
    }

    #[test]
    fn star_fades_in_while_growing_covers_every_corner_then_fades_out() {
        for size in [Vec2::new(1280.0, 720.0), Vec2::new(400.0, 900.0)] {
            assert_eq!(wipe_style(0.0, size), (0.0, 0.0));
            let mut previous_radius = 0.0;
            let mut previous_opacity = 0.0;
            for step in 1..=10 {
                let progress = STAR_COVER_FRACTION * f64::from(step) / 10.0;
                let (radius, opacity) = wipe_style(progress, size);
                assert!(radius > previous_radius);
                assert!(opacity > previous_opacity && opacity <= 1.0);
                previous_radius = radius;
                previous_opacity = opacity;
            }
            let (radius, opacity) = wipe_style(STAR_COVER_FRACTION, size);
            assert!(radius * STAR_INNER_RADIUS > size.length() * 0.5);
            assert_eq!(opacity, 1.0);
            for step in 1..=10 {
                let progress =
                    STAR_COVER_FRACTION + (1.0 - STAR_COVER_FRACTION) * f64::from(step) / 10.0;
                let (fading_radius, opacity) = wipe_style(progress, size);
                assert_eq!(fading_radius, radius);
                assert!(opacity < previous_opacity && opacity >= 0.0);
                previous_opacity = opacity;
            }
            assert_eq!(wipe_style(1.0, size).1, 0.0);
        }
        assert_eq!(star_mesh().count_vertices(), 11);
        assert_eq!(star_mesh().indices().unwrap().len(), 30);
    }
}
