//! Perimeter placement and drum accents from Cassette's React Visual Lab.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use bevy::prelude::*;

use crate::{
    midi::SongStage,
    settings::{DrumSurface, DrumTarget, MuPercussionLayout, MuPercussionSettings},
};

use super::{LightBatch, MuScore, Shape, score::Drum, tint};

#[derive(Clone, Copy)]
enum Accent {
    Wave,
    Slash,
    Clap,
    Point,
    Spray,
    Ring,
    Diamond,
}

struct Profile {
    hue: f32,
    lane: f32,
    angle: f32,
    size: f32,
    accent: Accent,
}

impl Profile {
    fn for_pitch(pitch: u8) -> Self {
        use Accent::*;
        let (hue, lane, angle, size, accent) = match pitch {
            35 | 36 => (16.0, 0.80, 0.0, 0.025, Wave),
            38 | 40 => (183.0, 0.88, 0.84, 0.019, Slash),
            39 => (345.0, 0.956, 1.17, 0.023, Clap),
            42 | 44 => (163.0, 0.96, 1.60, 0.004, Point),
            46 => (184.0, 0.93, 1.60, 0.006, Spray),
            37 => (258.0, 0.92, 0.52, 0.007, Diamond),
            41 | 43 | 45 | 47 | 48 | 50 => (224.0, 0.76, 2.33, 0.014, Ring),
            49 | 52 | 55 | 57 => (56.0, 0.91, 2.79, 0.011, Spray),
            51 | 53 | 59 => (282.0, 0.93, 2.57, 0.007, Diamond),
            54 => (76.0, 0.94, 2.20, 0.005, Spray),
            62..=64 => (210.0, 0.80, 0.19, 0.010, Ring),
            69 | 70 | 82 => (111.0, 0.96, 2.04, 0.004, Point),
            _ => (250.0, 0.85, 0.42, 0.008, Diamond),
        };
        Self {
            hue,
            lane,
            angle,
            size,
            accent,
        }
    }
}

struct Layout {
    pairs: u8,
    spread: f32,
    travel: f32,
    brightness: f32,
    density: f32,
    stagger: f32,
}

impl Layout {
    fn for_setting(setting: MuPercussionLayout) -> Option<Self> {
        use MuPercussionLayout::*;
        let (pairs, spread, travel, brightness, density, stagger) = match setting {
            Orbit => (1, 1.0, 0.095, 1.0, 0.20, 0.04),
            Bands => (1, 1.7, 0.115, 1.4, 0.14, 0.0),
            Lantern => (2, 0.7, 0.075, 0.83, 0.28, 0.04),
            Sparks => (2, 1.1, 0.090, 0.92, 0.38, 0.12),
            Compass => (2, 1.4, 0.125, 1.3, 0.20, 0.08),
            Off | FollowLights | EdgePulse | Corners | OrbitNotes => return None,
        };
        Some(Self {
            pairs,
            spread,
            travel,
            brightness,
            density,
            stagger,
        })
    }
}

// Spread, outward travel and gain. Ease changes over the React lab's section
// transition window, using the same source time that animates each hit.
fn section_motion(stages: &[SongStage], seconds: f64, amount: f32) -> Vec3 {
    fn dynamics(stage: Option<&SongStage>) -> Vec3 {
        let Some(stage) = stage else { return Vec3::ONE };
        let label = stage.label.to_ascii_lowercase();
        if ["build", "pre-chorus", "prechorus", "riser", "transition"]
            .iter()
            .any(|s| label.contains(s))
        {
            Vec3::new(0.70, 1.4, 0.92)
        } else if ["drop", "chorus", "hook", "climax"]
            .iter()
            .any(|s| label.contains(s))
        {
            Vec3::new(1.48, 1.15, 1.4)
        } else if ["break", "verse", "intro", "outro", "bridge"]
            .iter()
            .any(|s| label.contains(s))
        {
            Vec3::new(0.68, 0.63, 0.78)
        } else {
            Vec3::ONE
        }
    }
    let Some((stage, earlier)) = stages.split_last() else {
        return Vec3::ONE;
    };
    let elapsed = ((seconds - stage.seconds) / 1.15).clamp(0.0, 1.0) as f32;
    let ease = elapsed * elapsed * (3.0 - 2.0 * elapsed);
    let style = dynamics(earlier.last()).lerp(dynamics(Some(stage)), ease);
    Vec3::ONE.lerp(style, amount)
}

pub(super) struct PercussionFrame<'a> {
    pub settings: &'a MuPercussionSettings,
    pub viewport: Vec2,
    pub seconds: f64,
    pub beat: f32,
    pub stages: &'a [SongStage],
}

impl PercussionFrame<'_> {
    pub fn draw(&self, batch: &mut LightBatch, score: &MuScore, anchor: Vec2) {
        let rhythm = section_motion(self.stages, self.seconds, self.settings.section_response);
        for drum in score.drums_at(self.seconds).filter(|d| d.energy > 0.001) {
            let (placement, gain, surface) = self.settings.routing(drum.pitch);
            if gain <= 0. {
                continue;
            }
            if placement == MuPercussionLayout::EdgePulse
                && matches!(drum.kind, DrumTarget::Kick | DrumTarget::Snare)
            {
                // Only supersede a stroke when the newer hit actually draws on this rim.
                if score.drums_at(self.seconds).any(|next| {
                    if next.kind != drum.kind || next.ordinal <= drum.ordinal {
                        return false;
                    }
                    let (route, level, _) = self.settings.routing(next.pitch);
                    route == placement && level > 0.
                }) {
                    continue;
                }
                self.rim_pulse(batch, &drum, gain, surface);
            } else if let Some(layout) = Layout::for_setting(placement) {
                self.draw_edge(batch, &drum, &layout, rhythm, gain, surface);
            } else {
                self.draw_voice(batch, &drum, anchor, placement, gain, surface);
            }
        }
    }

    fn rim_pulse(&self, batch: &mut LightBatch, drum: &Drum, gain: f32, surface: DrumSurface) {
        let unit = self.viewport.min_element();
        let half = self.viewport * 0.5 - Vec2::splat(unit * 0.06);
        let r = (unit * 0.045).min(half.min_element() * 0.5);
        let h = 2.0 * (half.y - r);
        let w = 2.0 * (half.x - r);
        let turn = r * FRAC_PI_2;
        let half_lap = h + w + 2.0 * turn;
        let rim = |distance: f32| {
            let d = distance.rem_euclid(2.0 * half_lap);
            let s = d % half_lap;
            let tangent = half - Vec2::splat(r);
            let p = if s < h {
                Vec2::new(-half.x, -tangent.y + s)
            } else if s < h + turn {
                let a = (s - h) / r;
                Vec2::new(-tangent.x - r * a.cos(), tangent.y + r * a.sin())
            } else if s < h + turn + w {
                Vec2::new(-tangent.x + s - h - turn, half.y)
            } else {
                let a = (s - h - turn - w) / r;
                Vec2::new(tangent.x + r * a.sin(), tangent.y + r * a.cos())
            };
            if d >= half_lap { -p } else { p }
        };
        let (distance, span, width, color) = if drum.kind == DrumTarget::Snare {
            // Center the stroke on the bend, then slide through it during the decay.
            let corner = match drum.ordinal % 4 {
                0 => h,
                1 => h + turn + w,
                2 => half_lap + h,
                _ => half_lap + h + turn + w,
            };
            (
                corner + turn * (0.35 + 0.55 * drum.age),
                0.09 + 0.11 * drum.age,
                0.009,
                Vec3::new(0.42, 0.95, 1.0),
            )
        } else {
            (
                [
                    h * 0.5,
                    h + turn + w * 0.5,
                    half_lap + h * 0.5,
                    half_lap + h + turn + w * 0.5,
                ][drum.ordinal % 4],
                0.15 + 0.16 * drum.age,
                0.020,
                Vec3::new(1., 0.34, 0.16),
            )
        };
        let distance = distance.rem_euclid(2.0 * half_lap);
        let span = (unit * span * self.settings.size).min(0.46 * half_lap);
        let width = (unit * width * self.settings.size).max(1.0);
        let energy = gain * drum.energy;
        if surface != DrumSurface::Graphic {
            let travel = if drum.kind == DrumTarget::Kick {
                0.21
            } else {
                0.37
            };
            let at = distance + travel * span * drum.age;
            let center = rim(at);
            let tangent = (rim(at + width) - rim(at - width)).normalize_or_zero();
            let r = (unit
                * self.settings.size
                * if drum.kind == DrumTarget::Kick {
                    0.10
                } else {
                    0.066
                })
            .max(2.);
            HitMark {
                center,
                axis: tangent,
                radius: r,
            }
            .draw(batch, drum, surface, color * energy, self.viewport);
            return;
        }
        let stroke = |batch: &mut LightBatch, mid: f32, length: f32| {
            let mid = mid.rem_euclid(half_lap * 2.);
            let start = mid - length;
            let ends = [rim(start), rim(mid + length)];
            let mut bounds = Rect::from_corners(ends[0], ends[1]);
            for offset in [0.0, half_lap] {
                for tangent in [0.0, h, h + turn, h + turn + w] {
                    if (tangent + offset - start).rem_euclid(half_lap * 2.0) <= 2.0 * length {
                        bounds = bounds.union_point(rim(tangent + offset));
                    }
                }
            }
            batch.rim(
                ends,
                Vec3::new(mid, length, width),
                bounds.inflate(width * 5.0 + 1.0),
                color * gain * (drum.energy * 2.1).min(1.0),
            );
        };
        if drum.kind == DrumTarget::Snare {
            // The shell cracks into two cool whiskers around the same bend.
            for sign in [-1., 1.] {
                stroke(batch, distance + sign * span * 0.62, span * 0.38);
            }
            batch.dot(
                rim(distance),
                (unit * 0.023 * self.settings.size).max(1.8),
                color.lerp(Vec3::ONE, 0.48) * energy,
                Shape::Sparkle,
            );
        } else {
            stroke(batch, distance, span);
            let head = rim(distance);
            let inward = -head.normalize_or_zero();
            let radius = (unit * (0.037 + 0.065 * drum.age) * self.settings.size).min(unit * 0.16);
            batch.dot(
                head + inward * radius * 0.65,
                radius,
                color * energy,
                Shape::Light,
            );
        }
    }

    fn draw_voice(
        &self,
        batch: &mut LightBatch,
        drum: &Drum,
        anchor: Vec2,
        placement: MuPercussionLayout,
        gain: f32,
        surface: DrumSurface,
    ) {
        use MuPercussionLayout::*;
        let stage = super::Stage::new(self.viewport);
        let profile = Profile::for_pitch(drum.pitch);
        let unit = stage.unit;
        let age = drum.age;
        let reach = match drum.kind {
            DrumTarget::Kick => 0.078 + age * 0.12,
            DrumTarget::Snare => 0.046 + age * 0.045,
            DrumTarget::Clap | DrumTarget::Tom | DrumTarget::Crash => 0.043 + age * 0.052,
            DrumTarget::ClosedHat | DrumTarget::Stick => 0.019,
            DrumTarget::OpenHat | DrumTarget::Ride => 0.031 + age * 0.032,
            _ => 0.025 + age * 0.015,
        };
        let radius = (unit * reach * self.settings.size)
            .max(1.8)
            .min(unit * 0.32);
        let phase = profile.angle + f32::from(drum.pitch) * 0.077;
        let mirrored = matches!(placement, FollowLights | OrbitNotes);
        let point = match placement {
            FollowLights => anchor + Vec2::from_angle(phase) * unit * (0.046 + age * 0.030),
            OrbitNotes => {
                let axis = Vec2::from_angle(phase + self.beat * 0.64 + age * 0.34);
                anchor + axis * Vec2::new(0.135, 0.095) * unit
            }
            Corners => {
                let corner = (drum.ordinal + usize::from(drum.pitch)) % 4;
                let signs = [
                    Vec2::new(-1., 1.),
                    Vec2::ONE,
                    Vec2::new(1., -1.),
                    -Vec2::ONE,
                ];
                signs[corner] * (self.viewport * 0.5 - radius - unit * (0.055 + age * 0.06))
            }
            EdgePulse => edge_point(
                self.viewport,
                0.99,
                phase + (drum.ordinal % 16) as f32 * 0.39,
                radius * 1.12,
            ),
            _ => return,
        };
        let p = if mirrored {
            stage.visible_point(point, radius * 1.12)
        } else {
            point
        };
        let energy = gain * drum.energy;
        let color = tint(profile.hue) * energy;
        let draw = |batch: &mut LightBatch, pos: Vec2, sign: f32| {
            if surface != DrumSurface::Graphic {
                let axis = Vec2::from_angle(phase + 0.40 * age) * Vec2::new(sign, 1.);
                HitMark {
                    center: pos,
                    axis,
                    radius,
                }
                .draw(batch, drum, surface, color, self.viewport);
            } else {
                voice_mark(batch, drum, pos, radius, color, sign);
            }
        };
        draw(batch, p, 1.);
        if mirrored {
            draw(batch, Vec2::new(-p.x, p.y), -1.);
        }
    }

    fn draw_edge(
        &self,
        batch: &mut LightBatch,
        drum: &Drum,
        layout: &Layout,
        rhythm: Vec3,
        gain: f32,
        surface: DrumSurface,
    ) {
        let profile = Profile::for_pitch(drum.pitch);
        let unit = self.viewport.min_element();
        let travel = (drum.age * FRAC_PI_2).sin();
        let spread = layout.spread * rhythm.x;
        let base = profile.lane + layout.travel * rhythm.y * travel;
        let size = (unit * profile.size * (1.0 - drum.age * 0.36) * self.settings.size).max(0.7);
        let weight = drum.energy.sqrt() * gain * layout.brightness * rhythm.z * 0.75;
        let color = tint(profile.hue) * weight;
        let pairs = if matches!(profile.accent, Accent::Clap) {
            1
        } else {
            layout.pairs
        };
        for pair in 0..pairs {
            let radius = (base - f32::from(pair) * 0.025).min(0.988);
            let azimuth = -profile.angle - f32::from(pair) * FRAC_PI_2 - drum.age * layout.stagger
                + (self.beat * TAU / 48.0).sin() * 0.54
                + travel * 0.25;
            for angle in [azimuth, azimuth + PI] {
                let point = |r, a| edge_point(self.viewport, r, a, size * 2.7);
                let head = point(radius, angle);
                if surface != DrumSurface::Graphic {
                    let axis = Vec2::from_angle(angle).perp();
                    HitMark {
                        center: head,
                        axis,
                        radius: (size * (2.5 + layout.spread)).max(2.),
                    }
                    .draw(batch, drum, surface, color, self.viewport);
                    continue;
                }
                voice_mark(
                    batch,
                    drum,
                    head,
                    (size * 2.1).max(2.0),
                    color * 0.85,
                    if head.x < 0. { -1. } else { 1. },
                );
                match profile.accent {
                    Accent::Wave | Accent::Clap => {
                        let clap = matches!(profile.accent, Accent::Clap);
                        let width = if clap {
                            0.20 + 0.21 * travel
                        } else {
                            0.26 + 0.49 * travel
                        } * spread;
                        let stroke = if clap { size * 0.30 } else { size * 0.25 };
                        let color = if clap { color * 1.5 } else { color };
                        let echo =
                            tint(profile.hue + if clap { 22.0 } else { 335.0 }) * weight * 0.52;
                        arc(batch, point, (radius, angle), width, stroke, color);
                        arc(
                            batch,
                            point,
                            (radius - 0.049, angle + 0.025),
                            width * 0.83,
                            stroke * 0.65,
                            echo,
                        );
                        let lead = point(radius, angle - width * 0.5);
                        batch.dot(lead, size * 1.75, color * 0.40, Shape::Light);
                    }
                    Accent::Slash => {
                        for direction in [-1.0, 1.0] {
                            let fan = direction * spread * 0.10;
                            let from = point(radius - 0.075, angle + fan - 0.08);
                            let to = point(radius, angle + fan + 0.04);
                            batch.stroke(from, to, size * 0.37, color);
                            batch.dot(to, size * 0.55, color, Shape::Light);
                        }
                    }
                    Accent::Spray => {
                        let count = (4.0 + 18.0 * layout.density).round() as u8;
                        for i in 0..count {
                            let offset = f32::from(i) / f32::from(count - 1);
                            let p = point(
                                radius - 0.08 * offset * travel,
                                angle - (0.15 + 0.30 * travel) * spread * offset,
                            );
                            batch.dot(
                                p,
                                size * (1.1 - 0.6 * offset),
                                color * (1.0 - 0.66 * offset),
                                Shape::Sparkle,
                            );
                        }
                    }
                    Accent::Ring => {
                        batch.dot(head, size * (1.0 + travel * 1.7), color * 0.75, Shape::Ring);
                        batch.dot(head, size * 0.67, color, Shape::Light);
                    }
                    Accent::Diamond => {
                        let axis = Vec2::from_angle(angle);
                        batch.quad(
                            head,
                            axis * size * 1.8,
                            axis.perp() * size,
                            color,
                            Shape::Diamond,
                        );
                    }
                    Accent::Point => {
                        batch.dot(head, size, color, Shape::Light);
                        batch.dot(
                            point(radius - 0.014, angle - 0.045 * spread),
                            size * 0.59,
                            color * 0.59,
                            Shape::Light,
                        );
                    }
                }
            }
        }
    }
}

struct HitMark {
    center: Vec2,
    axis: Vec2,
    radius: f32,
}

impl HitMark {
    fn draw(
        self,
        batch: &mut LightBatch,
        drum: &Drum,
        surface: DrumSurface,
        color: Vec3,
        viewport: Vec2,
    ) {
        use DrumTarget::*;
        let Self {
            center,
            axis,
            radius,
        } = self;
        if surface == DrumSurface::Liquid {
            liquid_hit(batch, drum, center, axis, radius, color);
            return;
        }
        // Reserve room for the widest mark before placing it on a rim/corner.
        let r = radius.min(viewport.min_element() * 0.16);
        let extent = Vec2::splat(r * 1.25 + 1.);
        let limit = (viewport * 0.5 - extent).max(Vec2::ZERO);
        let p = center.clamp(-limit, limit);
        let age = drum.age;
        // Copies, spread and aspect follow the articulation. A closed hat has one
        // tight edge, a clap splits into three layers, and a crash opens into a fan.
        let (count, fan, aspect) = match drum.kind {
            Kick => (2, 0., 0.86),
            Snare => (2, 0.95, 0.46),
            Clap => (3, 0.55, 0.48),
            ClosedHat => (1, 0., 0.34),
            OpenHat => (2, 0.58, 0.48),
            Tom => (2, 0.28, 0.95),
            Crash => (3, 0.90, 0.73),
            Ride => (2, 0.34, 0.60),
            Stick => (1, 0., 0.64),
            Shaker => (3, 0.30, 0.32),
            Hand => (2, 0.70, 0.68),
            Other | Midi(_) => (1, 0., 0.78),
        };
        for i in 0..count {
            let index = i as f32;
            let centered = index - (count - 1) as f32 * 0.5;
            let direction = axis.rotate(Vec2::from_angle(centered * fan * (0.65 + 0.35 * age)));
            let (point, length, shape) = if surface == DrumSurface::EchoContours {
                let spread = 0.44 + 0.54 * (age * (2. - age));
                (p, r * spread * (1. - index * 0.24), Shape::Arc)
            } else {
                let reach = 0.13 + 0.28 * age;
                (
                    p + direction * centered * reach * r,
                    r * (0.56 + 0.16 * age),
                    Shape::Chevron,
                )
            };
            batch.quad(
                point,
                direction * length,
                direction.perp() * length * aspect,
                color * (1.2 - index * 0.25),
                shape,
            );
        }
    }
}

// Use the same soft filament and round light cores as the melodic wake.
fn liquid_hit(batch: &mut LightBatch, drum: &Drum, p: Vec2, axis: Vec2, r: f32, color: Vec3) {
    use DrumTarget::*;
    let age = drum.age;
    let side = axis.perp();
    let mut silk = |offset: Vec2, angle: f32, long: f32, wide: f32, level: f32| {
        let direction = Vec2::from_angle(angle).rotate(axis);
        batch.quad(
            p + offset * r,
            direction * r * long,
            direction.perp() * r * wide,
            color * level,
            Shape::Wisp,
        );
    };
    match drum.kind {
        Kick => {
            silk(Vec2::ZERO, 0., 1.45 + 0.72 * age, 0.49 + 0.36 * age, 1.15);
            silk(-axis * 0.37, 0.14, 0.63, 0.33, 0.78);
        }
        Snare | Clap => {
            let count = if drum.kind == Clap { 3 } else { 2 };
            for i in 0..count {
                let k = i as f32 - (count - 1) as f32 * 0.5;
                silk(
                    axis * k * (0.50 + age * 0.64) + side * k * 0.18,
                    k * 0.43 + 0.16,
                    0.79,
                    0.27,
                    1.,
                );
            }
            batch.dot(
                p,
                (r * 0.16).max(1.),
                color.lerp(Vec3::splat(color.max_element()), 0.6),
                Shape::Sparkle,
            );
        }
        ClosedHat => silk(Vec2::ZERO, 0.2, 1.23, 0.28, 1.25),
        Stick => {
            silk(Vec2::ZERO, -0.34, 0.63, 0.30, 1.05);
            batch.dot(p + axis * r * 0.60, (r * 0.20).max(1.), color, Shape::Light);
        }
        Crash => {
            for i in -2..=2 {
                let k = i as f32;
                silk(
                    side * k * age * 0.25,
                    k * 0.43,
                    1.15 + age * 0.65,
                    0.30,
                    0.68,
                );
            }
        }
        OpenHat => {
            for i in -1..=1 {
                let k = i as f32;
                silk(
                    axis * (age * 0.36) + side * k * (0.13 + age * 0.36),
                    k * 0.36,
                    1.0 + 0.38 * age,
                    0.22,
                    0.78,
                );
            }
        }
        Hand => {
            silk(-axis * 0.31, -0.25, 0.78, 0.51, 0.96);
            silk(axis * (0.41 + age * 0.62), 0.32, 0.49, 0.37, 0.85);
            silk(side * (0.27 + age * 0.38), 0., 0.33, 0.30, 0.72);
        }
        Tom => {
            silk(Vec2::ZERO, 0.03, 0.82 + 0.40 * age, 0.82, 1.);
            silk(axis * (0.43 + age * 0.35), -0.3, 0.61, 0.48, 0.76);
        }
        Ride => {
            silk(Vec2::ZERO, 0.44, 1.32, 0.48, 0.85);
            silk(-axis * 0.23, -0.18, 0.49, 0.22, 0.93);
        }
        Shaker => {
            for i in 0..4 {
                let f = i as f32 / 3.;
                let phase = (drum.ordinal % 17) as f32 + i as f32 * 2.4;
                let point =
                    p + (axis * (f - 0.5) * 1.45 + side * phase.sin() * (0.13 + age * 0.28)) * r;
                batch.dot(
                    point,
                    (r * (0.33 - 0.13 * f)).max(1.),
                    color * (1. - 0.44 * f),
                    Shape::Light,
                );
            }
        }
        _ => {
            silk(Vec2::ZERO, 0.25, 0.88, 0.63, 1.);
        }
    }
}

// Use different silhouettes and decay motion even when two instruments share a hue.
fn voice_mark(batch: &mut LightBatch, drum: &Drum, p: Vec2, r: f32, color: Vec3, sign: f32) {
    use DrumTarget::*;
    let age = drum.age;
    let at = |x: f32, y: f32| p + Vec2::new(x * sign, y) * r;
    let line = |b: &mut LightBatch, a: Vec2, z: Vec2, width: f32, light: f32| {
        b.stroke(a, z, (r * width).max(0.42), color * light)
    };
    match drum.kind {
        Kick => {
            batch.dot(p, r, color * 1.20, Shape::Light);
            batch.dot(p, r * (0.64 + 0.34 * age), color * 0.80, Shape::Ring);
        }
        Snare => {
            for side in [-1., 1.] {
                line(
                    batch,
                    at(0.14 * side, 0.12),
                    at(side * (0.70 + 0.25 * age), -0.38),
                    0.07,
                    1.35,
                );
            }
            batch.dot(p, r * 0.42, color, Shape::Sparkle);
        }
        Clap => {
            for i in -1..=1 {
                let x = i as f32 * (0.34 + 0.08 * age);
                line(batch, at(x - 0.19, -0.40), at(x + 0.19, 0.42), 0.067, 1.25);
            }
        }
        ClosedHat => {
            line(batch, at(-0.66, -0.32), at(0.63, 0.43), 0.10, 1.50);
            batch.dot(at(0.42, 0.33), (r * 0.4).max(1.), color, Shape::Sparkle);
        }
        OpenHat | Crash => {
            let count = if drum.kind == Crash { 7 } else { 3 };
            for i in 0..count {
                let t = i as f32 / (count - 1) as f32;
                let angle = 0.30 + t * (1.2 + age * 0.28);
                let axis = Vec2::from_angle(angle);
                let len = 0.70 + 0.27 * (t * PI).sin();
                line(
                    batch,
                    at(axis.x * 0.19 - 0.45, axis.y * 0.19 - 0.45),
                    at(axis.x * len - 0.45, axis.y * len - 0.45),
                    0.043,
                    0.95 + 0.18 * t,
                );
            }
            if drum.kind == Crash {
                batch.dot(at(-0.32, -0.32), r * 0.40, color, Shape::Sparkle);
            }
        }
        Tom => {
            batch.dot(p, r, color, Shape::Ring);
            batch.dot(p, r * (0.45 + age * 0.16), color * 0.8, Shape::Ring);
        }
        Ride => {
            batch.quad(
                p,
                Vec2::X * r,
                Vec2::Y * r * 0.36,
                color * 1.08,
                Shape::Ring,
            );
            batch.dot(at(0.38, 0.10), r * 0.35, color, Shape::Light);
        }
        Stick => {
            line(batch, at(-0.68, -0.26), at(0.59, 0.36), 0.15, 1.3);
            batch.dot(at(-0.42, 0.42), r * 0.22, color, Shape::Diamond);
        }
        Shaker => {
            for i in 0..5 {
                let seed = (drum.ordinal as u32).wrapping_mul(41).wrapping_add(i * 3);
                let a = TAU * super::random(seed);
                let d = (0.2 + super::random(seed + 1) * 0.5) * (0.65 + 0.35 * age);
                batch.dot(
                    at(a.cos() * d, a.sin() * d),
                    (r * 0.19).max(1.),
                    color * 1.15,
                    Shape::Light,
                );
            }
        }
        Hand => {
            batch.dot(at(-0.26, 0.14), r * 0.63, color, Shape::Light);
            batch.dot(at(0.43, -0.19), r * 0.37, color * 1.20, Shape::Light);
        }
        _ => batch.dot(p, r * 0.65, color, Shape::Diamond),
    }
}

fn edge_point(viewport: Vec2, radius: f32, angle: f32, extent: f32) -> Vec2 {
    let inset = (viewport.min_element() * 0.02).max(extent);
    let half = (viewport * 0.5 - Vec2::splat(inset)).max(Vec2::ONE);
    let direction = Vec2::from_angle(angle);
    let axes = direction.abs() / half;
    let box_distance = axes.max_element();
    // A high-order superellipse rounds the corners without pulling hits off
    // the long edges. Normalize first so the powers stay stable at 4K.
    let corner = axes / box_distance;
    let rounded = (corner.x.powi(10) + corner.y.powi(10)).powf(0.1);
    let edge = direction / (box_distance * rounded);
    edge * (1.0 - (1.0 - radius) * 0.78)
}

fn arc(
    batch: &mut LightBatch,
    point: impl Fn(f32, f32) -> Vec2,
    (radius, angle): (f32, f32),
    width: f32,
    stroke: f32,
    color: Vec3,
) {
    let mut start = point(radius, angle + width * 0.5);
    for step in 1..=8 {
        let t = step as f32 / 8.0;
        let end = point(radius, angle + width * (0.5 - t));
        let taper = t * t * (3.0 - 2.0 * t);
        batch.stroke(start, end, stroke * (0.42 + 0.58 * taper), color * taper);
        start = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_hits_give_kick_snare_and_hats_different_silhouettes() {
        let shapes = |kind| {
            let hit = Drum {
                kind,
                ordinal: 1,
                pitch: 36,
                age: 0.18,
                energy: 1.,
            };
            let mut batch = LightBatch::default();
            liquid_hit(&mut batch, &hit, Vec2::ZERO, Vec2::X, 32., Vec3::ONE);
            batch
                .records()
                .iter()
                .map(|r| r[6] as u8)
                .collect::<Vec<_>>()
        };
        let w = Shape::Wisp as u8;
        assert_eq!(shapes(DrumTarget::Kick), [w, w]);
        assert_eq!(shapes(DrumTarget::Snare), [w, w, Shape::Sparkle as u8]);
        assert_eq!(shapes(DrumTarget::ClosedHat), [w]);
        assert_eq!(shapes(DrumTarget::OpenHat), [w, w, w]);
    }

    #[test]
    fn shape_overrides_reach_every_placement_and_replay_the_same_hit() {
        use crate::{
            midi::{MidiSequence, NoteKind, TimedNote},
            settings::DrumRule,
        };
        let seq = MidiSequence {
            notes: [36, 38]
                .map(|key| TimedNote {
                    seconds: 1.,
                    approach_seconds: 1.,
                    track: 0,
                    channel: 9,
                    key,
                    velocity: 108,
                    kind: NoteKind::On,
                })
                .to_vec(),
            ..default()
        };
        let score = MuScore::new(&seq, &[None, None]);
        for layout in [
            MuPercussionLayout::EdgePulse,
            MuPercussionLayout::FollowLights,
            MuPercussionLayout::Bands,
        ] {
            let mut settings = MuPercussionSettings {
                layout,
                surface: DrumSurface::EchoContours,
                ..default()
            };
            settings.set_rule(DrumRule {
                target: DrumTarget::Snare,
                surface: Some(DrumSurface::StrikeMarks),
                ..default()
            });
            let draw = |seconds| {
                let mut batch = LightBatch::default();
                PercussionFrame {
                    settings: &settings,
                    viewport: Vec2::new(225., 600.),
                    seconds,
                    beat: 2.,
                    stages: &[],
                }
                .draw(&mut batch, &score, Vec2::new(105., 274.));
                batch
            };
            let early = draw(1.03);
            for kind in [Shape::Arc, Shape::Chevron] {
                assert!(early.records().iter().any(|r| r[6] == kind as u8 as f32));
            }
            assert_ne!(early.records(), draw(1.12).records());
            assert_eq!(early.records(), draw(1.03).records());
        }
    }

    #[test]
    fn moving_the_notes_moves_only_the_following_instrument() {
        use crate::{
            midi::{MidiSequence, NoteKind, TimedNote},
            settings::DrumRule,
        };
        let sequence = MidiSequence {
            notes: [36, 38]
                .map(|key| TimedNote {
                    seconds: 1.,
                    approach_seconds: 0.,
                    track: 1,
                    channel: 9,
                    key,
                    velocity: 110,
                    kind: NoteKind::On,
                })
                .to_vec(),
            ..default()
        };
        let score = MuScore::new(&sequence, &[None, None]);
        let mut settings = MuPercussionSettings {
            surface: DrumSurface::Graphic,
            ..Default::default()
        };
        settings.set_rule(DrumRule {
            target: DrumTarget::Kick,
            placement: Some(MuPercussionLayout::FollowLights),
            surface: None,
            level: 1.,
        });
        let draw = |anchor| {
            let mut batch = LightBatch::default();
            PercussionFrame {
                settings: &settings,
                viewport: Vec2::new(400., 700.),
                seconds: 1.045,
                beat: 3.,
                stages: &[],
            }
            .draw(&mut batch, &score, anchor);
            batch
        };
        let a = draw(Vec2::new(-30., -65.));
        let b = draw(Vec2::new(-80., 55.));
        let rims = |batch: &LightBatch| {
            batch
                .records()
                .iter()
                .copied()
                .filter(|r| r[6] == Shape::Rim as u8 as f32)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rims(&a).len(),
            2,
            "snare straddles the corner with two strokes"
        );
        assert_eq!(rims(&a), rims(&b));
        assert_ne!(a.records()[0][1], b.records()[0][1]);
    }

    #[test]
    fn mu_twin_percussion_reaches_borders_in_portrait_and_landscape() {
        for viewport in [Vec2::new(1200.0, 360.0), Vec2::new(360.0, 1200.0)] {
            let right = edge_point(viewport, 1.0, 0.0, 1.0);
            let top = edge_point(viewport, 1.0, FRAC_PI_2, 1.0);
            assert!(right.x > viewport.x * 0.47);
            assert!(top.y > viewport.y * 0.47);
            assert!(
                edge_point(viewport, 0.9, PI, 1.0)
                    .abs_diff_eq(-edge_point(viewport, 0.9, 0.0, 1.0), 0.001)
            );
        }
    }
}
