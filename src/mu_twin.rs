//! Cassette Mu twin's mirrored score lights and independently placed percussion.
pub(crate) mod comparison;
pub(crate) mod drops;
mod harmony;
mod percussion;
mod render;
mod score;
pub(crate) mod smart_mix;
mod texture;
pub(crate) mod theme;
use crate::{
    midi_playback::{MidiPlayback, MidiPlaybackSystems},
    player::MusicPlayer,
    scene_theme::{SceneThemeSystems, StageTheme},
    settings::{
        ChordDisplay, DrumTarget, HeldLight, MuPaletteMix, MuTransition, RiffMotion, SceneStyle,
        VisualSettings,
    },
};
use bevy::{
    asset::embedded_asset,
    camera::visibility::{NoFrustumCulling, RenderLayers},
    prelude::*,
    render::storage::ShaderBuffer,
    sprite_render::{Material2dPlugin, MeshMaterial2d},
    window::PrimaryWindow,
};
use comparison::{LANES, Preview, Studio};
use percussion::PercussionFrame;
use render::{CurrentField, LightBatch, MuMaterial, Shape};
pub(crate) use score::MuScore;
use score::{Figure, Tone, Voice};
use std::f32::consts::TAU;
pub(crate) use texture::MuTexture;
pub(crate) const MU_TWIN_LAYER: usize = 4;
pub(crate) struct MuTwinPlugin;
impl Plugin for MuTwinPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "mu_twin/mu_twin.wesl");
        app.add_plugins(Material2dPlugin::<MuMaterial>::default())
            .init_resource::<Studio>()
            .init_resource::<smart_mix::SmartMix>()
            .add_systems(Startup, setup)
            .add_systems(
                Update,
                (smart_mix::prepare, update)
                    .chain()
                    .after(MidiPlaybackSystems)
                    .after(SceneThemeSystems),
            );
    }
}
#[derive(Component)]
struct MuScene(usize);

#[derive(PartialEq)]
struct FrameKey {
    song: Entity,
    seconds: f64,
    viewport: Vec2,
    mix_ready: bool,
    settings_tick: bevy::ecs::change_detection::Tick,
    studio: Studio,
    theme: Option<theme::ThemeFrame>,
}

fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut buffers: ResMut<Assets<ShaderBuffer>>,
    mut materials: ResMut<Assets<MuMaterial>>,
) {
    let mesh = meshes.add(Rectangle::default());
    for lane in 0..=LANES {
        commands.spawn((
            Name::new("Mu twin lights"),
            MuScene(lane),
            Mesh2d(mesh.clone()),
            MeshMaterial2d(materials.add(MuMaterial::new(&mut buffers))),
            NoFrustumCulling,
            RenderLayers::layer(MU_TWIN_LAYER),
            Visibility::Hidden,
        ));
    }
}

fn update(
    config: (
        Res<VisualSettings>,
        Res<Studio>,
        Option<Res<StageTheme>>,
        Res<smart_mix::SmartMix>,
    ),
    player: Res<MusicPlayer>,
    songs: Query<&MidiPlayback>,
    window: Query<&Window, With<PrimaryWindow>>,
    mut scene: Query<(
        &MuScene,
        &mut Transform,
        &MeshMaterial2d<MuMaterial>,
        &mut Visibility,
    )>,
    assets: (ResMut<Assets<ShaderBuffer>>, ResMut<Assets<MuMaterial>>),
    mut last_frame: Local<Option<FrameKey>>,
) {
    let (settings, studio, theme, mix) = config;
    if settings.background.scene != SceneStyle::MuTwin {
        return;
    }
    let viewport = window
        .single()
        .map_or(Vec2::ZERO, |w| Vec2::new(w.width(), w.height()));
    let playback = player.song_entity().and_then(|song| {
        let playback = songs.get(song).ok()?;
        Some((
            song,
            playback,
            playback.position_seconds().filter(|&s| s >= 0.)?,
        ))
    });
    let Some((song, playback, seconds)) = playback.filter(|_| viewport.min_element() > 0.) else {
        for (_, _, _, mut visible) in &mut scene {
            visible.set_if_neq(Visibility::Hidden);
        }
        *last_frame = None;
        return;
    };
    let background = &settings.background;
    let beat = playback.beats_at_seconds(seconds);
    let theme = theme.filter(|_| background.section_themes).map(|theme| {
        theme::ThemeFrame::sample(&theme, playback.mu_change_beats(), beat, &settings)
    });
    let mixed = mix.result.as_ref().and_then(|r| r.as_ref().ok());
    if last_frame.as_ref().is_some_and(|f| {
        f.song == song
            && f.seconds == seconds
            && f.viewport == viewport
            && f.mix_ready == mixed.is_some()
            && f.settings_tick == settings.last_changed()
            && f.theme == theme
            && f.studio == *studio
    }) {
        return;
    }
    let (mut buffers, mut materials) = assets;
    for (lane, mut transform, material, mut visibility) in &mut scene {
        let score = match studio.preview {
            Preview::Companion => Some(playback.mu_score()),
            Preview::Smart => mixed.map(|s| &s.score),
            Preview::Compare if lane.0 == LANES => mixed.map(|s| &s.score),
            Preview::Compare => playback.comparisons().0[lane.0].as_ref().map(|s| &s.score),
            Preview::Solo(i) => playback.comparisons().0[i].as_ref().map(|s| &s.score),
        };
        let Some((score, rect)) = score.zip(studio.panels.get(lane.0)) else {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        };
        let size = rect.size() * viewport;
        if size.min_element() <= 0.0 {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        }
        let (batch, mut field) = draw_score(
            score,
            PercussionFrame {
                settings: &background.mu_percussion,
                viewport: size,
                seconds,
                beat: beat as f32,
                stages: playback.mu_stages_through(seconds),
            },
            background,
            if background.anticipate_drops {
                playback.drop_motion(beat)
            } else {
                Vec2::ZERO
            },
            |t| playback.beats_at_seconds(t) as f32,
        );
        let optics = background.mu_optics;
        field.optics = Vec4::new(
            optics.backdrop,
            optics.accents,
            match optics.palette_mix {
                MuPaletteMix::ClearAccents => 0.34,
                MuPaletteMix::InstrumentColors => 0.,
                MuPaletteMix::FullPalette => 1.,
            },
            if optics.transition == MuTransition::Silk {
                1.
            } else {
                0.
            },
        );
        if let Some(theme) = theme {
            theme.apply(&mut field, size, &settings);
        }
        if batch.is_empty()
            && field.params.x == 0.0
            && field.wipe_color.w == 0.
            && field.params.w == 0.
        {
            visibility.set_if_neq(Visibility::Hidden);
        } else if let Some(mut material) = materials.get_mut(&material.0) {
            transform.scale = size.extend(1.);
            transform.translation =
                ((rect.center() - 0.5) * viewport * Vec2::new(1., -1.)).extend(0.);
            material.upload(field, batch, size, &mut buffers);
            visibility.set_if_neq(Visibility::Inherited);
        }
    }
    *last_frame = Some(FrameKey {
        song,
        seconds,
        viewport,
        settings_tick: settings.last_changed(),
        mix_ready: mixed.is_some(),
        studio: studio.clone(),
        theme,
    });
}

fn tint(hue: f32) -> Vec3 {
    let color = Color::hsl(hue.rem_euclid(360.0), 0.88, 0.57).to_srgba();
    Vec3::new(color.red, color.green, color.blue)
}

struct Stage {
    viewport: Vec2,
    dimensions: Vec2,
    origin: Vec2,
    unit: f32,
}
impl Stage {
    fn new(view: Vec2) -> Self {
        let h = view.y.min(view.x * 1.65);
        let dimensions = Vec2::new(view.x, h);
        // Blend the phone composition in continuously as the window becomes taller.
        let portrait = ((view.y / view.x - 1.0) / 0.65).clamp(0., 1.);
        let portrait = portrait * portrait * (3. - 2. * portrait);
        let offset = ((view.y - h) * 0.5 - h * 0.1114).clamp(-h * 0.12, h * 0.12);
        Self {
            viewport: view,
            dimensions,
            origin: Vec2::new(0., offset * portrait),
            unit: view.min_element(),
        }
    }
    /// Preserve the central flight exactly. A soft shoulder near each edge
    /// leaves space for the whole halo and keeps outward motion distinguishable.
    fn visible_point(&self, p: Vec2, radius: f32) -> Vec2 {
        let limit = (self.viewport * 0.5 - radius - self.unit * 0.015).max(Vec2::splat(0.01));
        let shoulder = limit * 0.28;
        let start = limit - shoulder;
        let excess = (p.abs() - start).max(Vec2::ZERO);
        p.signum() * (p.abs().min(start) + shoulder * (excess / (shoulder + excess)))
    }

    fn project_light(
        &self,
        uv: Vec2,
        signal: Vec4,
        hue: f32,
        punch: f32,
        halo: f32,
    ) -> (Vec2, f32) {
        let (point, scale) = self.project(self.point(uv), signal, hue, punch);
        let scale = scale.min(self.unit * 0.38 / halo.max(0.001));
        (self.visible_point(point, halo * scale), scale)
    }

    fn point(&self, uv: Vec2) -> Vec2 {
        self.origin + (uv - 0.5) * self.dimensions * Vec2::new(1.0, -1.0)
    }
    fn project(&self, point: Vec2, signal: Vec4, hue: f32, punch: f32) -> (Vec2, f32) {
        let a = hue.to_radians();
        let texture = (signal.z - 0.5) * 1.65
            + (signal.x - 0.5) * a.cos() * 0.85
            + (signal.y - 0.5) * a.sin() * 0.65;
        let z = (0.7
            * ((a * 1.7).sin() * 0.26 + texture * 1.6 + punch.clamp(0.0, 1.0) * 0.65 * 0.70))
            .clamp(-1.15, 1.2);
        let scale = 3.0 / (3.0 - z);
        let camera =
            (signal.truncate().truncate() - 0.5) * Vec2::new(1.0, -1.0) * self.unit * (0.45 * 0.14);
        (
            self.origin + (point - self.origin) * scale - camera * z,
            scale,
        )
    }
}

// Eight onset stations trace a triangular sequence from the seam to the edge
// and back. A retrigger advances one station; a chord occupies one station.
fn flight(v: &Voice, time: f64, height: f32) -> (Vec2, f32, f32) {
    let age = (time - v.start) as f32;
    let progress = (age / (v.end - v.start + 0.120) as f32).clamp(0.0, 1.0);
    let t = progress;
    let impulse = (age / 0.055).clamp(0.0, 1.0) * 0.12;
    let reach =
        impulse + (1.0 - impulse) * (t * t * (3.0 - 2.0 * t) + 0.76 * t * (1.0 - t).powi(2));
    let step = v.step.unwrap_or_default();
    let station = |i: u8| 1.0 - (4.0 - f32::from(i % 8)).abs() / 4.0;
    let column = station(step).lerp(station(step + 1), 0.56 * reach);
    let fade = ((progress - 0.74) / 0.26).clamp(0.0, 1.0);
    (
        Vec2::new(0.475 - 0.38 * column, height + 0.04 * reach),
        0.54 + 0.22 * (1.0 - progress).powi(2),
        1.0 - fade * fade * (3.0 - 2.0 * fade),
    )
}

const STREAM_ORIGIN: Vec2 = Vec2::new(0.5, 0.60);

fn phrase_motion(motion: RiffMotion, figure: Figure) -> RiffMotion {
    if motion != RiffMotion::FollowPhrase {
        return motion;
    }
    match figure {
        Figure::Climb | Figure::Fall => RiffMotion::PitchSteps,
        Figure::Arpeggio => RiffMotion::Spiral,
        Figure::Repeat | Figure::Trill | Figure::Phrase => RiffMotion::HorizontalSteps,
    }
}

fn riff_pose(
    v: &Voice,
    time: f64,
    height: f32,
    next: Option<(f64, f32)>,
    motion: RiffMotion,
) -> (Vec2, f32, f32) {
    let (point, size, light) = flight(v, time, height);
    let t = ((time - v.start) / (v.end - v.start + 0.12)).clamp(0., 1.) as f32;
    let phase = f32::from(v.step.unwrap_or_default()) * TAU / 8.;
    match phrase_motion(motion, v.figure) {
        RiffMotion::Steps => (point, size, light),
        RiffMotion::HorizontalSteps => (Vec2::new(point.x, height), size, light),
        RiffMotion::FollowPhrase => unreachable!("phrase motion resolves to a concrete trajectory"),
        RiffMotion::PitchSteps => {
            // Land at the detected pitch on its attack. Accelerate into the next
            // attack; give repeated notes a small bounce in the same register.
            let (arrival, target) = next.unwrap_or((v.end + 0.12, height));
            let travel = ((time - v.start) / (arrival - v.start).max(0.01)).clamp(0., 1.) as f32;
            let bounce = (std::f32::consts::PI * travel).sin()
                * (0.016 + 0.030 * v.strength)
                * (1. - ((target - height).abs() / 0.12).min(1.));
            let position = Vec2::new(
                0.30 + 0.014 * phase.sin(),
                height.lerp(target, travel * travel) - bounce,
            );
            (position, size, light)
        }
        RiffMotion::Spiral => {
            let angle = phase + t * TAU * 0.65;
            let orbit = Vec2::new(angle.cos() * 0.15, angle.sin() * 0.09) * (1. - t);
            (Vec2::new(0.28, height) + orbit, size, light)
        }
        RiffMotion::SpiralJet | RiffMotion::PatternStream => {
            let age = ((time - v.start) / (v.visual_end(true) - v.start)).clamp(0., 1.) as f32;
            let turn = phase + age * TAU * 1.18;
            let reach = age * (2. - age);
            let register = 0.50 - height;
            let hand = if v.step.unwrap_or_default() % 2 == 0 {
                1.
            } else {
                -1.
            };
            let figure = if motion == RiffMotion::PatternStream {
                v.figure
            } else {
                Figure::Phrase
            };
            let offset = match figure {
                Figure::Repeat => {
                    Vec2::new(hand * 0.048 * (turn + age).sin(), -0.28 - register * 0.44)
                }
                Figure::Trill => Vec2::new(
                    hand * (0.14 + 0.055 * (age * TAU).sin()),
                    -0.24 - register * 0.52,
                ),
                Figure::Climb => {
                    Vec2::new(0.11 * turn.cos(), -0.24 - 0.16 * reach - register * 0.22)
                }
                Figure::Fall => Vec2::new(0.13 * turn.cos(), 0.18 + 0.19 * reach - register * 0.22),
                Figure::Arpeggio => Vec2::new(
                    0.29 * turn.cos(),
                    -0.15 - register * 0.79 + 0.085 * turn.sin(),
                ),
                Figure::Phrase => Vec2::new(
                    (0.14 + 0.12 * reach) * turn.cos(),
                    -0.16 - register * 0.75 + 0.12 * turn.sin(),
                ),
            };
            let uv = STREAM_ORIGIN + reach * offset;
            (uv, 0.32 + 0.30 * reach, (1. - age * age).max(0.))
        }
        RiffMotion::FlyThrough => {
            let depth = 1. / (1. - 0.68 * t);
            let origin = Vec2::new(0.43, 0.5);
            let offset = Vec2::new(-0.085 - 0.04 * phase.cos(), (height - 0.5) * 0.55);
            (origin + offset * depth, size * depth, light)
        }
    }
}

fn glow_extent(spread: f32) -> f32 {
    0.15 * (1.0 + spread * 0.72).sqrt()
}

fn orb(
    batch: &mut LightBatch,
    point: Vec2,
    radius: f32,
    color: Vec3,
    level: f32,
    core: f32,
    spread: f32,
) {
    batch.twin(
        point,
        radius * glow_extent(spread),
        color * level * 0.65,
        Shape::Light,
    );
    batch.twin(
        point,
        radius * 0.023,
        color.lerp(Vec3::ONE, 0.48) * core * 0.92,
        Shape::Light,
    );
}

fn random(seed: u32) -> f32 {
    let mut h = (seed ^ (seed >> 16)).wrapping_mul(0x7feb352d);
    h = (h ^ (h >> 15)).wrapping_mul(0x846ca68b);
    ((h ^ (h >> 16)) >> 8) as f32 / 16777216.0
}

fn sparkles(
    batch: &mut LightBatch,
    index: usize,
    now: f64,
    stage: &Stage,
    pose: impl Fn(f64) -> Option<(Vec2, f32, Tone)>,
) {
    let size = stage.unit;
    const RATE: f64 = 90.0;
    const LIFE: f64 = 0.262047;
    for epoch in (((now - LIFE) * RATE).ceil() as i64).max(0)..=(now * RATE).floor() as i64 {
        let born = epoch as f64 / RATE;
        let seed = (epoch as u32)
            .wrapping_mul(747796405)
            .wrapping_add((index as u32).wrapping_mul(2166136261));
        let age = (now - born) as f32;
        let life = LIFE as f32 * (0.7 + 0.3 * random(seed.wrapping_add(3)));
        if age >= life {
            continue;
        }
        let Some((point, _, tone)) = pose(born) else {
            continue;
        };
        let previous = pose(born - 1.0 / 60.0).map_or(point, |s| s.0);
        let direction = Vec2::from_angle(TAU * random(seed.wrapping_add(5)));
        let q = age / life;
        let pop = 1.0 - (-age / 0.014).exp();
        let position = point
            + direction * (0.00875 * size)
            + (point - previous).clamp_length_max(size * 0.1) * (60.0 * age * 0.3);
        let radius = (size
            * 0.0094
            * (0.35 + 0.75 * random(seed.wrapping_add(7)))
            * (0.55 + 0.45 * pop)
            * (1.0 - 0.3 * q))
            .max(1.15);
        batch.twin(
            stage.visible_point(position, radius),
            radius,
            Vec3::new(0.68, 0.89, 1.0) * (tone.energy * 1.65 * pop * (1.0 - q).powf(1.6)),
            Shape::Sparkle,
        );
    }
}

fn draw_score(
    score: &MuScore,
    frame: PercussionFrame<'_>,
    settings: &crate::settings::BackgroundSettings,
    drop_motion: Vec2,
    beats: impl Fn(f64) -> f32,
) -> (LightBatch, CurrentField) {
    let riff_motion = settings.riff_motion;
    let held_light = settings.held_light;
    let stream = matches!(
        riff_motion,
        RiffMotion::SpiralJet | RiffMotion::PatternStream
    );
    let mode = settings.chord_display;
    let tracks = if mode == ChordDisplay::IndividualNotes {
        &score.tracks
    } else {
        score.melodic_tracks.as_ref().unwrap_or(&score.tracks)
    };
    let mut batch = LightBatch::default();
    let mut field = CurrentField::default();
    let stage = Stage::new(frame.viewport);
    let now = frame.seconds;
    let signal_tracks = if mode == ChordDisplay::SingleLight {
        &score.tracks
    } else {
        tracks
    };
    let signal = |t: f64| score.signal(t, &beats, signal_tracks);
    let sig = signal(now);
    // Every trail sample reads the kick envelope. Resolve both GM kick levels
    // once per pane, including any instrument-specific mute.
    let acoustic_kick = frame.settings.routing(35).1.min(1.);
    let bass_drum = frame.settings.routing(36).1.min(1.);
    let kick = |t: f64| {
        score
            .drums_at(t)
            .filter(|d| d.kind == DrumTarget::Kick)
            .map(|d| {
                d.energy
                    * if d.pitch == 35 {
                        acoustic_kick
                    } else {
                        bass_drum
                    }
            })
            .fold(0.0_f32, f32::max)
    };
    let parts = tracks.len().saturating_sub(1) as f32;
    let mut presence = 0.0_f32;
    let mut anchor = Vec2::ZERO;
    let mut weight = 0.;
    let mut follow = |p: Vec2, energy: f32| {
        let w = energy * energy;
        anchor += Vec2::new(-p.x.abs(), p.y) * w;
        weight += w;
    };
    for (index, track) in tracks.iter().enumerate() {
        let fan = (index as f32 - parts * 0.5) * 0.045_f32.min(0.22 / parts.max(1.0)) * 0.85;
        let color = tint(track.hue);
        let radius = stage.unit * 0.85896 * track.size;
        let pose = |t: f64, all| {
            let tone = track.sample(t, all)?;
            let s = signal(t);
            let uv = Vec2::new((0.25 + s.x * 0.50 + fan).clamp(0.1, 0.9), tone.height);
            let halo = radius * glow_extent(tone.chord_width);
            let (p, scale) = stage.project_light(uv, s, track.hue, kick(t), halo);
            Some((p, scale, tone))
        };
        if let Some((p, scale, tone)) = pose(now, false) {
            follow(p, tone.energy);
            let tail = 0.481 * (0.10 + tone.hold * 0.45);
            for j in 1..=8 {
                let f = j as f64 / 9.0;
                if let Some((old, sz, t)) = pose(now - f * tail as f64, false)
                    && old.distance_squared(p) > (stage.unit * 0.004).powi(2)
                {
                    batch.twin(
                        old,
                        radius * sz * 0.032,
                        color * (t.energy * 0.12 * (1.0 - f as f32).powf(1.6)),
                        Shape::Light,
                    );
                }
            }
            let phase = frame.beat * TAU * 0.5;
            match held_light {
                HeldLight::Classic => {}
                HeldLight::Halos => {
                    batch.twin(
                        p,
                        radius * scale * (0.072 + 0.015 * phase.sin()),
                        color * tone.energy * 0.54,
                        Shape::Ring,
                    );
                }
                HeldLight::Satellites => {
                    for n in 0..3 {
                        let a = phase + n as f32 * TAU / 3.;
                        let offset = Vec2::new(a.cos(), a.sin() * 0.48) * radius * scale * 0.095;
                        batch.twin(
                            p + offset,
                            radius * scale * 0.019,
                            color.lerp(Vec3::ONE, 0.36) * tone.energy,
                            Shape::Sparkle,
                        );
                    }
                }
            }
            orb(
                &mut batch,
                p,
                radius * scale,
                color,
                tone.energy,
                tone.energy * tone.core,
                tone.chord_width,
            );
        }
        for v in track.riffs_at(now, stream) {
            let height = track.height(f32::from(v.pitch));
            let motion = phrase_motion(riff_motion, v.figure);
            let next = if motion == RiffMotion::PitchSteps {
                track
                    .next_riff(v)
                    .map(|n| (n.start, track.height(f32::from(n.pitch))))
            } else {
                None
            };
            let pose = |t| {
                let (uv, sz, level) = riff_pose(v, t, height, next, motion);
                let halo = radius * sz * glow_extent(0.);
                let (p, scale) = if stream {
                    // Every instrument shares the same screen-space nozzle even at different depths.
                    let (_, scale) = stage.project(stage.point(uv), sig, track.hue, kick(now));
                    let origin = stage.point(STREAM_ORIGIN);
                    let projected = origin
                        + (stage.point(uv) - origin)
                            * scale
                            * (1. - 0.22 * drop_motion.x + 0.25 * drop_motion.y);
                    (stage.visible_point(projected, halo * scale), scale)
                } else {
                    stage.project_light(uv, sig, track.hue, kick(now), halo)
                };
                (p, sz * scale, level)
            };
            let (point, sz, level) = pose(now);
            follow(point, level * v.strength);
            let level = level * (0.62 + 0.38 * v.strength);
            // In Cassette the wake geometry is built in musical space and then
            // projected with the head's current camera. A camera push must not
            // stretch a stationary note into a long line.
            let window = (now - v.start).min(if stream { 0.23 } else { 0.095 * 0.481 * 2.0 });
            let segments = if stream { 10 } else { 4 };
            let mut newer = point;
            for j in 1..=segments {
                let fraction = j as f32 / segments as f32;
                let when = now - window * f64::from(fraction);
                let older = pose(when).0;
                if older.distance_squared(newer) > 0.25 {
                    if stream {
                        batch.stroke(
                            older,
                            newer,
                            (stage.unit * 0.004 * (1. - 0.75 * fraction)).max(0.5),
                            color * level * 0.68 * (1. - fraction * 0.9),
                        );
                        if j % 3 == 0 {
                            batch.dot(
                                older,
                                stage.unit * 0.009,
                                color * level * (1. - fraction) * 0.55,
                                Shape::Sparkle,
                            );
                        }
                    } else {
                        for sign in [-1.0, 1.0] {
                            let reflect = Vec2::new(sign, 1.0);
                            batch.stroke(
                                older * reflect,
                                newer * reflect,
                                (radius * sz * 0.004 * (1.0 - fraction * 0.55)).max(0.42),
                                color * level * 0.22 * (1.0 - fraction * 0.90),
                            );
                        }
                    }
                }
                newer = older;
            }
            if stream {
                batch.dot(
                    point,
                    radius * sz * 0.095,
                    color * level * 0.85,
                    Shape::Light,
                );
                batch.dot(
                    point,
                    (radius * sz * 0.018).max(1.),
                    color.lerp(Vec3::ONE, 0.5) * level,
                    Shape::Light,
                );
            } else {
                orb(&mut batch, point, radius * sz, color, level, level, 0.0);
            }
        }
        sparkles(&mut batch, index, now, &stage, |t| pose(t, !stream));
        if let Some(tone) = track.sample(now, true) {
            presence = presence.max(tone.energy);
            let uv = Vec2::new((0.25 + sig.x * 0.5 + fan).clamp(0.1, 0.9), tone.height);
            // Reserve the four main lobes. Metal reflects the finished body,
            // while each undistorted source contributes to its density once.
            if (field.params.x as usize) < render::FIELD_CAPACITY - 4 {
                field.cloud(
                    stage.point(uv) / stage.unit,
                    0.13 * 0.85896,
                    tone.energy * 0.55,
                );
            }
        }
    }
    if mode == ChordDisplay::SingleLight
        && let Some(chord) = score.harmony.at(now)
    {
        let p = stage.visible_point(stage.point(chord.uv), stage.unit * 0.17);
        let color = tint(175. + (chord.uv.y - 0.5) * 170.);
        let axis = Vec2::from_angle((chord.uv.x - 0.5) * 5. + chord.impulse);
        let radius = stage.unit * (0.108 + 0.075 * chord.impulse);
        batch.quad(
            p,
            axis * radius * 1.35,
            axis.perp() * radius * 0.77,
            color * chord.light,
            Shape::Wisp,
        );
        batch.dot(
            p,
            stage.unit * (0.025 + 0.027 * chord.impulse),
            color.lerp(Vec3::ONE, 0.55) * chord.light,
            Shape::Light,
        );
        field.cloud(
            p / stage.unit,
            0.105 + 0.055 * chord.impulse,
            0.37 * chord.light,
        );
        presence = presence.max(chord.light);
        follow(p, chord.light);
    }
    if drop_motion.max_element() > 0.001 {
        let center = stage.point(STREAM_ORIGIN);
        let color = tint(205. + 90. * drop_motion.y);
        let radius = stage.unit * (0.20 - 0.12 * drop_motion.x + 0.22 * drop_motion.y);
        batch.quad(
            center,
            Vec2::X * radius,
            Vec2::Y * radius * 0.68,
            color * (0.27 * drop_motion.x + 0.72 * drop_motion.y),
            Shape::Wisp,
        );
    }
    let drum = score
        .drums_at(now)
        .map(|d| d.energy * frame.settings.routing(d.pitch).1.min(1.))
        .fold(0.0_f32, f32::max);
    let (pulse, tint_amount, tint_color) = match mode {
        ChordDisplay::ChangePulse => (score.harmony.backdrop_at(now).pulse, 0., Vec3::ZERO),
        ChordDisplay::BackgroundTint => {
            let cue = score.harmony.backdrop_at(now);
            (0., cue.tint, cue.color)
        }
        _ => (0., 0., Vec3::ZERO),
    };
    let body = score.texture.as_ref().map_or(
        presence.max(drum).max(0.7 * pulse).max(0.66 * tint_amount),
        |tex| tex.body(now),
    );
    let center = stage.point(Vec2::new(0.46 + sig.x * 0.08, 0.52)) / stage.unit;
    if body > 0.003 {
        let swell =
            1.0 + 0.18 * kick(now) - 0.20 * drop_motion.x + 0.35 * drop_motion.y + 0.48 * pulse;
        field.cloud(center, 0.225 * swell, 0.95);
        for j in 0..3 {
            let a = sig.w * (if j == 1 { -0.8 } else { 1.0 }) + j as f32 * 2.1;
            let d = Vec2::new(a.cos() * 0.11, -(a * 1.2).sin() * 0.10) * 4.0;
            let radius = (0.14 + 0.025 * (sig.w + j as f32).sin()) * swell;
            field.cloud(center + d, radius, 0.60);
        }
    }
    let pure_hue = |angle: f32| {
        let c = Color::hsl(angle.rem_euclid(360.0), 1.0, 0.5).to_srgba();
        Vec3::new(c.red, c.green, c.blue)
    };
    field.palette_a = pure_hue(246.0 + (sig.z - 0.5) * 80.5)
        .lerp(tint_color, 0.64 * tint_amount)
        .extend(body);
    field.palette_b = pure_hue(324.0 + (sig.x - 0.5) * 49.0)
        .lerp(tint_color, 0.38 * tint_amount)
        .extend(sig.w);
    let anchor = if weight > 0.001 {
        anchor / weight
    } else {
        center * stage.unit
    };
    frame.draw(&mut batch, score, anchor);
    (batch, field)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::{MidiSequence, NoteKind, TimedNote};

    #[test]
    fn hidden_matches_a_score_without_the_chords_and_backdrop_modes_preserve_the_lead_and_drums() {
        fn score(with_chords: bool) -> MuScore {
            let mut seq = MidiSequence::default();
            let mut ends = Vec::new();
            for (time, pitches) in [(0., [60, 64, 67]), (0.5, [57, 60, 64])] {
                let mut add = |track, channel, key, end| {
                    seq.notes.push(TimedNote {
                        seconds: time,
                        approach_seconds: time - 0.5,
                        track,
                        channel,
                        key,
                        velocity: 100,
                        kind: NoteKind::On,
                    });
                    ends.push(Some(end));
                };
                if with_chords {
                    for p in pitches {
                        add(1, 1, p, time + 0.48);
                    }
                }
                add(2, 2, 74, time + 0.30);
                add(3, 9, 36, time + 0.05);
            }
            MuScore::new(&seq, &ends)
        }
        let full = score(true);
        let stripped = score(false);
        let draw = |score: &MuScore, mode, now| {
            let settings = crate::settings::BackgroundSettings {
                chord_display: mode,
                ..default()
            };
            let frame = PercussionFrame {
                settings: &settings.mu_percussion,
                viewport: Vec2::new(340., 620.),
                seconds: now,
                beat: (now * 2.) as f32,
                stages: &[],
            };
            draw_score(score, frame, &settings, Vec2::ZERO, |t| (2. * t) as f32)
        };
        for now in [0.1, 0.41, 0.56, 0.76] {
            let (hidden, field) = draw(&full, ChordDisplay::Hidden, now);
            let (only_lead, baseline) = draw(&stripped, ChordDisplay::Hidden, now);
            assert_eq!(hidden.records(), only_lead.records());
            assert_eq!(field.lobes, baseline.lobes);
            assert_eq!(field.palette_a, baseline.palette_a);
            let (tinted, tint) = draw(&full, ChordDisplay::BackgroundTint, now);
            assert_eq!(tinted.records(), hidden.records());
            assert_ne!(tint.palette_a.truncate(), field.palette_a.truncate());
            let (pulse, pulsed) = draw(&full, ChordDisplay::ChangePulse, now);
            assert_eq!(pulse.records(), hidden.records());
            if now < 0.5 {
                assert_eq!(pulsed.lobes, field.lobes);
            } else {
                assert_ne!(pulsed.lobes, field.lobes);
            }
            for legacy in [ChordDisplay::SingleLight, ChordDisplay::IndividualNotes] {
                assert_ne!(draw(&full, legacy, now).0.records(), hidden.records());
            }
        }
    }

    #[test]
    fn riff_retriggers_move_between_stations_and_depth_projects_the_whole_orb() {
        let mut v = Voice {
            start: 1.0,
            end: 1.15,
            pitch: 60,
            strength: 1.0,
            figure: Figure::Phrase,
            step: Some(0),
        };
        let first = flight(&v, 1.0, 0.45);
        let later = flight(&v, 1.14, 0.45);
        assert!(later.0.x < first.0.x && later.0.y > first.0.y);
        assert!(flight(&v, 1.20, 0.45).2 > 0.0);
        assert_eq!(flight(&v, 1.28, 0.45).2, 0.0);
        v.step = Some(4);
        assert!(flight(&v, 1.0, 0.45).0.x < first.0.x - 0.35);
        assert!(flight(&v, 1.14, 0.45).0.x > flight(&v, 1.0, 0.45).0.x);
        let stage = Stage::new(Vec2::new(540.0, 1170.0));
        let point = stage.point(Vec2::new(0.23, 0.48));
        let far = stage.project(point, Vec4::new(0.5, 0.5, 0.1, 0.0), 180.0, 0.0);
        let near = stage.project(point, Vec4::new(0.5, 0.5, 0.9, 0.0), 180.0, 1.0);
        assert!(near.1 > far.1 && near.0.x.abs() > far.0.x.abs());
    }

    #[test]
    fn horizontal_steps_sweep_out_and_back_at_the_played_pitch() {
        let mut note = Voice {
            start: 1.,
            end: 1.14,
            pitch: 60,
            strength: 1.,
            step: None,
            figure: Figure::Repeat,
        };
        let mut columns = Vec::new();
        for step in 0..=8 {
            note.step = Some(step);
            let position = |t| riff_pose(&note, t, 0.42, None, RiffMotion::HorizontalSteps).0;
            columns.push(position(1.).x);
            for t in [1., 1.08, 1.16] {
                assert_eq!(position(t), Vec2::new(flight(&note, t, 0.42).0.x, 0.42));
            }
        }
        assert!(columns[..5].windows(2).all(|w| w[1] < w[0]));
        assert!(columns[4..].windows(2).all(|w| w[1] > w[0]));
        assert_eq!(columns[0], columns[8]);
        for (figure, motion) in [
            (Figure::Repeat, RiffMotion::HorizontalSteps),
            (Figure::Trill, RiffMotion::HorizontalSteps),
            (Figure::Phrase, RiffMotion::HorizontalSteps),
            (Figure::Climb, RiffMotion::PitchSteps),
            (Figure::Fall, RiffMotion::PitchSteps),
            (Figure::Arpeggio, RiffMotion::Spiral),
        ] {
            note.figure = figure;
            let pose = |m| riff_pose(&note, 1.09, 0.42, Some((1.18, 0.65)), m);
            assert_eq!(pose(RiffMotion::FollowPhrase), pose(motion));
        }
    }

    #[test]
    fn stream_paths_depart_together_then_express_the_pattern() {
        let mut note = Voice {
            start: 1.,
            end: 1.1,
            pitch: 60,
            strength: 1.,
            step: Some(0),
            figure: Figure::Climb,
        };
        let mut heights = Vec::new();
        for (figure, pitch, step) in [(Figure::Climb, 0.2, 0), (Figure::Fall, 0.75, 5)] {
            note.figure = figure;
            note.step = Some(step);
            for mode in [RiffMotion::PatternStream, RiffMotion::SpiralJet] {
                assert_eq!(riff_pose(&note, 1., pitch, None, mode).0, STREAM_ORIGIN);
                assert_eq!(riff_pose(&note, 1.6, pitch, None, mode).2, 0.);
            }
            heights.push(
                riff_pose(&note, 1.3, pitch, None, RiffMotion::PatternStream)
                    .0
                    .y,
            );
        }
        assert!(heights[0] < STREAM_ORIGIN.y && heights[1] > STREAM_ORIGIN.y);
    }

    #[test]
    fn pitch_steps_land_at_the_next_pitch_on_its_attack() {
        let v = Voice {
            start: 2.,
            end: 2.16,
            pitch: 60,
            strength: 1.,
            figure: Figure::Phrase,
            step: Some(3),
        };
        let pose =
            |t, height| riff_pose(&v, t, 0.55, Some((2.20, height)), RiffMotion::PitchSteps).0;
        for target in [0.24, 0.79] {
            let start = pose(2., target);
            let middle = pose(2.1, target);
            let end = pose(2.2, target);
            assert!((end.y - target).abs() < 0.001 && start.x == end.x);
            assert!((end.y - middle.y).abs() > (middle.y - start.y).abs());
        }
        assert!(pose(2.1, 0.55).y < 0.55);
        assert!((pose(2.2, 0.55).y - 0.55).abs() < 0.001);
    }

    #[test]
    fn foreground_halos_fit_at_extreme_pitch_depth_and_aspect_ratios() {
        for size in [
            Vec2::new(188., 609.),
            Vec2::new(700., 700.),
            Vec2::new(1400., 210.),
        ] {
            let stage = Stage::new(size);
            let halo = stage.unit * 0.24;
            for uv in [Vec2::new(-0.3, 1.2), Vec2::new(1.1, -0.4), Vec2::splat(0.5)] {
                let (center, scale) = stage.project_light(uv, Vec4::ONE, 42., 1., halo);
                assert!((center.abs() + halo * scale).cmple(size * 0.5).all());
            }
            let inner = stage.visible_point(Vec2::ZERO, halo);
            assert_eq!(inner, Vec2::ZERO);
            let outside = stage.visible_point(size, halo);
            assert!(stage.visible_point(size * 1.1, halo).cmpgt(outside).all());
        }
    }

    #[test]
    fn mu_twin_percussion_edits_update_at_a_held_song_position() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<smart_mix::SmartMix>()
            .init_resource::<Studio>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<ShaderBuffer>>()
            .init_resource::<Assets<MuMaterial>>()
            .add_systems(Update, update);
        let world = app.world_mut();
        world.resource_mut::<VisualSettings>().background.scene = SceneStyle::MuTwin;
        world.spawn((Window::default(), PrimaryWindow));
        let mesh = world.resource::<Assets<Mesh>>().reserve_handle();
        let mat = MuMaterial::new(&mut world.resource_mut::<Assets<ShaderBuffer>>());
        let material = world.resource_mut::<Assets<MuMaterial>>().add(mat);
        let scene = world
            .spawn((
                MuScene(0),
                Mesh2d(mesh),
                MeshMaterial2d(material),
                Visibility::Hidden,
            ))
            .id();
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![TimedNote {
                seconds: 1.0,
                approach_seconds: 0.5,
                track: 1,
                channel: 9,
                key: 36,
                velocity: 100,
                kind: NoteKind::On,
            }],
            ..default()
        });
        playback.set_test_position(1.10);
        let song = world.spawn(playback).id();
        app.insert_resource(MusicPlayer::for_export(song));

        app.update();
        assert_eq!(
            app.world().get::<Visibility>(scene),
            Some(&Visibility::Inherited)
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .background
            .mu_percussion
            .kick = 0.0;
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(scene),
            Some(&Visibility::Hidden)
        );
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(song)
                .unwrap()
                .position_seconds(),
            Some(1.10)
        );
    }
}
