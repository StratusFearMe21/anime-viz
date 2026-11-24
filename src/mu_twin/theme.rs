//! Cue each palette change from the score so the wipe covers the pane on the downbeat.
use bevy::prelude::*;

use super::render::CurrentField;
use crate::{
    midi::{BeatTimeline, SongStage},
    scene_theme::{StageTheme, wipe_color_with, wipe_style_with},
    settings::{MuTransition, ScenePalette, TransitionSettings, VisualSettings},
};

pub(crate) fn change_beats(stages: &[SongStage], timeline: &BeatTimeline) -> Vec<f64> {
    let mut previous = String::new();
    let mut beats = Vec::new();
    for stage in stages {
        let label = stage.label.trim().to_ascii_lowercase();
        if label.is_empty() || matches!(label.as_str(), "silence" | "silent") || label == previous {
            continue;
        }
        if !previous.is_empty() {
            let beat = timeline.beats_at_seconds(stage.seconds);
            if beats.last() != Some(&beat) {
                beats.push(beat);
            }
        }
        previous = label;
    }
    beats
}

// Short adjacent sections meet at the midpoint between their boundaries.
// Looking up the two neighbors directly also reconstructs a partially open wipe on seek.
fn cue(beats: &[f64], now: f64, settings: &TransitionSettings) -> (usize, Option<(usize, f64)>) {
    let section = beats.partition_point(|&b| b <= now);
    let cover = settings.cover_fraction;
    let lead = settings.wipe_beats * cover;
    let tail = settings.wipe_beats * (1. - cover);
    for boundary in [section.checked_sub(1), Some(section)]
        .into_iter()
        .flatten()
    {
        let Some(&beat) = beats.get(boundary) else {
            continue;
        };
        let before = boundary
            .checked_sub(1)
            .map_or(lead, |i| lead.min((beat - beats[i]) * 0.5));
        let after = beats
            .get(boundary + 1)
            .map_or(tail, |next| tail.min((next - beat) * 0.5));
        let distance = now - beat;
        if distance > -before && distance < after {
            let progress = if distance < 0. {
                cover * (1. + distance / before)
            } else {
                cover + (1. - cover) * distance / after
            };
            return (section, Some((boundary, progress)));
        }
    }
    (section, None)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ThemeFrame {
    colors: [[u8; 3]; 3],
    wipe: Option<(ScenePalette, ScenePalette, f64)>,
}

impl ThemeFrame {
    pub fn sample(theme: &StageTheme, beats: &[f64], now: f64, settings: &VisualSettings) -> Self {
        let (section, wipe) = cue(beats, now, &settings.transitions);
        Self {
            colors: settings.palettes.colors[theme.palette_for_section(section) as usize],
            wipe: wipe.map(|(source, progress)| {
                (
                    theme.palette_for_section(source),
                    theme.palette_for_section(source + 1),
                    progress,
                )
            }),
        }
    }

    pub fn apply(self, field: &mut CurrentField, view: Vec2, settings: &VisualSettings) {
        let stops = |colors: [[u8; 3]; 3]| {
            colors.map(|c| Vec3::from_array(c.map(|v| f32::from(v) / 255.)).extend(1.))
        };
        field.theme = stops(self.colors);
        field.next_theme = field.theme;
        if let Some((source, target, progress)) = self.wipe {
            let t = &settings.transitions;
            match settings.background.mu_optics.transition {
                MuTransition::ColorsOnly => return,
                MuTransition::LiquidBloom | MuTransition::Silk => {
                    field.theme = stops(settings.palettes.colors[source as usize]);
                    field.next_theme = stops(settings.palettes.colors[target as usize]);
                    // The wave crosses the center at the section marker. Reconstruct it
                    // directly on the song clock, including inside a paused seek.
                    let cover = t.cover_fraction;
                    field.params.z = if progress <= cover {
                        0.5 * progress / cover
                    } else {
                        0.5 + 0.5 * (progress - cover) / (1. - cover)
                    } as f32;
                    field.params.w = 1.;
                    return;
                }
                MuTransition::Star => {}
            }
            let (radius, opacity) = wipe_style_with(progress, view, t, t.cover_fraction);
            let color =
                wipe_color_with(source.wipe_tint_with(&settings.palettes), opacity, t).to_linear();
            field.wipe_color = Vec4::new(color.red, color.green, color.blue, color.alpha);
            field.star = Vec4::new(
                radius,
                t.inner_radius,
                t.points as f32,
                t.rotation_degrees.to_radians(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approaching_a_boundary_covers_on_the_marker_and_reveals_the_next_theme() {
        let settings = TransitionSettings::default();
        let beats = [8., 8.4, 20.];
        assert_eq!(cue(&beats, 2., &settings), (0, None));
        assert!(cue(&beats, 7.9, &settings).1.unwrap().1 < settings.cover_fraction);
        assert_eq!(
            cue(&beats, 8., &settings),
            (1, Some((0, settings.cover_fraction)))
        );
        assert!(cue(&beats, 8.1, &settings).1.unwrap().1 > settings.cover_fraction);
        assert_eq!(cue(&beats, 8.35, &settings).1.unwrap().0, 1);
        assert_eq!(cue(&beats, 12., &settings), (2, None));
    }
}
