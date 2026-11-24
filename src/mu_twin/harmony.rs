//! Score-time harmonic gestures. Only co-attacked voices in the same instrument
//! enter the chord bed. A lead in a different track keeps its own attacks.
use super::score::{CHORD_WINDOW, Voice};
use bevy::prelude::*;
use std::{collections::BTreeMap, f32::consts::TAU};

#[derive(Clone, Copy)]
struct Change {
    start: f64,
    end: f64,
    mask: u16,
    from: Vec2,
    to: Vec2,
    strength: f32,
    contrast: f32,
}
impl Change {
    fn position(&self, time: f64) -> Vec2 {
        let t = ((time - self.start) / 0.22).clamp(0., 1.) as f32;
        let ease = t * t * (3. - 2. * t);
        self.from.lerp(self.to, ease)
            + Vec2::Y * (t * std::f32::consts::PI).sin() * 0.038 * self.contrast
    }
}
#[derive(Default)]
pub(super) struct Harmony {
    keys: Vec<Change>,
    spans: Vec<HarmonicSpan>,
}

// The backdrop follows sustained changes in the set of sounding pitch classes.
// Merge repetitions, inversions and a single added/omitted color tone. The
// foreground light still follows every original voicing.
struct HarmonicSpan {
    start: f64,
    end: f64,
    mask: u16,
    from: Vec3,
    entry_tint: f32,
    color: Vec3,
    accent: f32,
}
#[derive(Default)]
pub(super) struct BackdropCue {
    pub color: Vec3,
    pub tint: f32,
    pub pulse: f32,
}

impl HarmonicSpan {
    fn color_at(&self, now: f64) -> Vec3 {
        let t = ((now - self.start) / 0.32).clamp(0., 1.) as f32;
        self.from.lerp(self.color, t * t * (3. - 2. * t))
    }

    fn tint_at(&self, now: f64) -> f32 {
        let attack = ((now - self.start) / 0.18).clamp(0., 1.) as f32;
        let release = (1. - ((now - self.end) / 0.26).clamp(0., 1.)) as f32;
        self.entry_tint.lerp(1., attack) * release
    }

    fn timeline(keys: &[Change]) -> Vec<Self> {
        let mut groups: Vec<(f64, f64, u16)> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let end = keys
                .get(i + 1)
                .map_or(key.end, |next| key.end.min(next.start));
            if let Some((_, until, mask)) = groups.last_mut()
                && key.start - *until <= 0.12
                && (*mask ^ key.mask).count_ones() <= 1
            {
                *until = end;
            } else {
                groups.push((key.start, end, key.mask));
            }
        }
        let mut spans: Vec<Self> = Vec::new();
        for (start, end, mask) in groups
            .into_iter()
            .filter(|(start, end, _)| end - start >= 0.14)
        {
            // Fold a short transcription blip between two matching voicings.
            if let Some(previous) = spans.last_mut()
                && start - previous.end <= 0.18
                && (mask ^ previous.mask).count_ones() <= 1
            {
                previous.end = end;
                continue;
            }
            let direction = fifths_vector(mask);
            let hue = if direction.length_squared() > 0.0001 {
                (175. + direction.to_angle().to_degrees()).rem_euclid(360.)
            } else {
                215.
            };
            let rgb = Color::hsl(hue, 0.83, 0.53).to_srgba();
            let color = Vec3::new(rgb.red, rgb.green, rgb.blue);
            let prior = spans.last().filter(|s| start - s.end <= 0.55);
            let accent = prior
                .filter(|s| (mask ^ s.mask).count_ones() > 1)
                .map_or(0., |s| {
                    let difference =
                        (mask ^ s.mask).count_ones() as f32 / (mask | s.mask).count_ones() as f32;
                    0.45 + 0.55 * difference
                });
            spans.push(Self {
                start,
                end,
                mask,
                from: prior.map_or(color, |s| s.color_at(start)),
                entry_tint: prior.map_or(0., |s| s.tint_at(start)),
                color,
                accent,
            });
        }
        spans
    }
}

pub(super) struct Gesture {
    pub uv: Vec2,
    pub light: f32,
    pub impulse: f32,
}

fn pitch_classes(voices: &[Voice]) -> u16 {
    voices.iter().fold(0u16, |m, v| m | 1 << (v.pitch % 12))
}

fn fifths_vector(mask: u16) -> Vec2 {
    let mut direction = Vec2::ZERO;
    for pc in 0..12 {
        if mask & (1 << pc) != 0 {
            direction += Vec2::from_angle(TAU * ((pc * 7) % 12) as f32 / 12.);
        }
    }
    direction / (mask.count_ones() as f32).sqrt()
}

fn push_change(keys: &mut Vec<Change>, start: f64, held: &[Voice]) {
    let mask = pitch_classes(held);
    // Chroma around the circle of fifths makes nearby harmonies travel
    // shorter distances. Register provides a stable vertical component.
    let direction = fifths_vector(mask);
    let pitch = held.iter().map(|v| f32::from(v.pitch)).sum::<f32>() / held.len() as f32;
    let to = Vec2::new(
        0.5 + 0.15 * direction.x,
        0.54 - 0.17 * direction.y - 0.13 * ((pitch - 60.) / 24.).tanh(),
    )
    .clamp(Vec2::splat(0.18), Vec2::splat(0.82));
    let prior = keys.last().filter(|p| start - p.end < 0.65);
    let contrast = prior.map_or(0.45, |p| {
        (p.mask ^ mask).count_ones() as f32 / (p.mask | mask).count_ones() as f32
    });
    let mut ends: Vec<_> = held.iter().map(|v| v.end).collect();
    ends.sort_by(f64::total_cmp);
    let end = ends[ends.len().saturating_sub(2)];
    let strength = held.iter().map(|v| v.strength).fold(0., f32::max);
    keys.push(Change {
        start,
        end,
        mask,
        to,
        from: prior.map_or(to, |p| p.position(start)),
        contrast,
        strength,
    });
}

impl Harmony {
    pub fn extract<K>(tracks: &mut BTreeMap<K, Vec<Voice>>) -> Self {
        let mut bed = Vec::new();
        for voices in tracks.values_mut() {
            let mut melody = Vec::new();
            let mut held = Vec::<Voice>::new();
            let mut i = 0;
            while i < voices.len() {
                let start = voices[i].start;
                let n = voices[i..].partition_point(|v| v.start <= start + CHORD_WINDOW);
                let chord = &voices[i..i + n];
                let sounding_at = chord.last().unwrap().start + 0.015;
                // A replacement tone on a held chord can arrive on its own.
                let replacing = held.iter().any(|v| (v.end - start).abs() <= 0.075);
                held.retain(|v| v.end > sounding_at);
                let mut pitches = 0u128;
                for v in chord.iter().filter(|v| v.end >= sounding_at) {
                    pitches |= 1u128 << v.pitch;
                }
                let held_pitches = held.iter().fold(0u128, |m, v| m | (1u128 << v.pitch));
                let replacement = replacing && held_pitches.count_ones() >= 2;
                for &v in chord {
                    if v.end >= sounding_at
                        && (pitches.count_ones() >= 2 || replacement && v.end - v.start >= 0.18)
                    {
                        bed.push(v);
                        held.push(v);
                    } else {
                        melody.push(v);
                    }
                }
                i += n;
            }
            *voices = melody;
        }
        bed.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut keys = Vec::<Change>::new();
        let mut held = Vec::<Voice>::new();
        let mut i = 0;
        while i < bed.len() {
            let start = bed[i].start;
            let n = bed[i..].partition_point(|v| v.start <= start + CHORD_WINDOW);
            held.retain(|v| v.end > start + CHORD_WINDOW);
            held.extend_from_slice(&bed[i..i + n]);
            push_change(&mut keys, start, &held);
            i += n;

            // A suspension can resolve by release alone. Ignore a slight release
            // stagger at the end of a stab; give a lasting new voicing its own move.
            let next_attack = bed.get(i).map_or(f64::INFINITY, |v| v.start);
            let chord_end = keys.last().unwrap().end.min(next_attack);
            let mut releases: Vec<_> = held
                .iter()
                .map(|v| v.end)
                .filter(|t| *t >= start + 0.10 && *t + 0.12 < chord_end)
                .collect();
            releases.sort_by(f64::total_cmp);
            for at in releases {
                if held.iter().all(|v| v.end > at + CHORD_WINDOW) {
                    continue;
                }
                held.retain(|v| v.end > at + CHORD_WINDOW);
                let mask = pitch_classes(&held);
                if mask.count_ones() >= 2 && mask != keys.last().unwrap().mask {
                    push_change(&mut keys, at, &held);
                }
            }
        }
        Self {
            spans: HarmonicSpan::timeline(&keys),
            keys,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    pub fn backdrop_at(&self, now: f64) -> BackdropCue {
        let i = self.spans.partition_point(|s| s.start <= now);
        let Some(span) = i.checked_sub(1).and_then(|i| self.spans.get(i)) else {
            return BackdropCue::default();
        };
        let age = (now - span.start) as f32;
        let envelope = (age / 0.055).min(1.) * (1. - age / 0.50).max(0.).powi(2);
        BackdropCue {
            color: span.color_at(now),
            tint: span.tint_at(now),
            pulse: envelope * span.accent,
        }
    }
    pub fn at(&self, now: f64) -> Option<Gesture> {
        let k = self.keys.get(
            self.keys
                .partition_point(|k| k.start <= now)
                .checked_sub(1)?,
        )?;
        let age = (now - k.start) as f32;
        let release = 1. - ((now - k.end).max(0.) / 0.24).min(1.) as f32;
        if release <= 0. {
            return None;
        }
        let impulse = k.contrast * (age / 0.035).min(1.) * (-age / 0.22).exp();
        Some(Gesture {
            uv: k.position(now),
            light: (0.42 + 0.45 * k.strength) * release * release,
            impulse,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mu_twin::score::Figure;

    fn note(start: f64, end: f64, pitch: u8) -> Voice {
        Voice {
            start,
            end,
            pitch,
            strength: 0.8,
            step: None,
            figure: Figure::Phrase,
        }
    }

    #[test]
    fn backdrop_ignores_revoicing_and_brief_chatter_then_marks_a_sustained_change() {
        let mut voices = Vec::new();
        for (start, end, pitches) in [
            (0., 0.48, &[60, 64, 67][..]),
            (0.5, 0.88, &[64, 67, 72]),
            (0.9, 0.99, &[61, 65, 68]),
            (1., 1.48, &[60, 64, 67, 71]),
            (1.5, 2.5, &[57, 60, 64]),
            (3.4, 3.9, &[60, 64, 67]),
        ] {
            voices.extend(pitches.iter().map(|p| note(start, end, *p)));
        }
        let harmony = Harmony::extract(&mut BTreeMap::from([(0, voices)]));
        let first = harmony.backdrop_at(0.36);
        for t in [0.54, 0.96, 1.12] {
            let repeat = harmony.backdrop_at(t);
            assert_eq!(repeat.pulse, 0.);
            assert_eq!(repeat.color, first.color);
        }
        let change = harmony.backdrop_at(1.57);
        assert!(change.pulse > 0.3);
        assert!(harmony.backdrop_at(1.88).color.distance(first.color) > 0.1);
        assert_eq!(harmony.backdrop_at(2.24).pulse, 0.);
        assert_eq!(harmony.backdrop_at(2.86).tint, 0.);
        assert_eq!(harmony.backdrop_at(3.48).pulse, 0.);
        assert_eq!(harmony.backdrop_at(1.57).pulse, change.pulse);
    }

    #[test]
    fn simultaneous_voicings_make_one_gesture_while_a_separate_lead_keeps_every_onset() {
        let mut chord = Vec::new();
        for (time, pitches) in [(0., [60, 64, 67]), (0.4, [60, 64, 67]), (0.8, [57, 60, 64])] {
            chord.extend(pitches.map(|p| note(time, time + 0.35, p)));
        }
        let lead = vec![
            note(0., 0.1, 76),
            note(0.2, 0.3, 78),
            note(0.4, 0.5, 79),
            note(0.8, 1., 77),
        ];
        let mut tracks = BTreeMap::from([(1, chord), (2, lead)]);
        let harmony = Harmony::extract(&mut tracks);
        assert!(tracks[&1].is_empty());
        assert_eq!(tracks[&2].len(), 4);
        assert_eq!(harmony.keys.len(), 3);
        let repeat = harmony.at(0.44).unwrap();
        assert_eq!(repeat.impulse, 0.);
        let change = harmony.at(0.84).unwrap();
        assert!(change.impulse > 0.);
        assert!(harmony.at(1.07).unwrap().uv.distance(repeat.uv) > 0.03);
        assert!(harmony.at(1.5).is_none());
        assert_eq!(harmony.at(0.84).unwrap().uv, change.uv);
    }

    #[test]
    fn releasing_a_suspension_moves_the_sounding_chord() {
        let mut tracks = BTreeMap::from([(
            1,
            vec![
                note(0., 1., 60),
                note(0., 1., 67),
                note(0., 0.5, 65),
                note(0., 1., 64),
            ],
        )]);
        let harmony = Harmony::extract(&mut tracks);
        assert_eq!(harmony.keys.len(), 2);
        assert!(harmony.at(0.54).unwrap().impulse > 0.);
    }

    #[test]
    fn broken_chord_stays_melodic_and_a_replaced_held_tone_changes_harmony() {
        let mut tracks = BTreeMap::from([
            (
                1,
                vec![
                    note(0., 1., 60),
                    note(0., 0.5, 63),
                    note(0.01, 1., 67),
                    note(0.5, 1., 64),
                ],
            ),
            (
                2,
                vec![note(0., 0.3, 60), note(0.08, 0.4, 64), note(0.16, 0.5, 67)],
            ),
        ]);
        let harmony = Harmony::extract(&mut tracks);
        assert_eq!(tracks[&2].len(), 3);
        assert_eq!(tracks[&1].len(), 0);
        assert_eq!(harmony.keys.len(), 2);
        assert!(harmony.at(0.54).unwrap().impulse > 0.);
    }
}
