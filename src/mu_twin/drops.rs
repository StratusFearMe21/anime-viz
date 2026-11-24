//! Offline look-ahead on the companion's beat grid. All comparison panes share
//! the same cue, even when their transcriptions disagree about individual hits.
use bevy::prelude::Vec2;

use crate::midi::{MidiSequence, NoteKind};

pub(crate) const BUILD_BEATS: f64 = 4.0;

fn count(times: &[f64], start: f64, end: f64) -> usize {
    times.partition_point(|t| *t < end) - times.partition_point(|t| *t < start)
}

fn explicit_drop(label: &str) -> bool {
    let label = label.trim().to_ascii_lowercase();
    let mut words = label.split([' ', '-', '_']).filter(|w| !w.is_empty());
    match words.next() {
        Some("drop") => words.all(|w| w.chars().all(|c| c.is_ascii_digit())),
        Some("bass") => words.next() == Some("drop") && words.next().is_none(),
        _ => false,
    }
}

pub(crate) fn cues(seq: &MidiSequence, ends: &[Option<f64>]) -> Vec<f64> {
    let stages = seq.mu_stages();
    let mut cues: Vec<f64> = stages
        .iter()
        .filter(|s| explicit_drop(&s.label))
        .map(|s| seq.beats_at_seconds(s.seconds))
        .collect();
    let bass_tracks: Vec<_> = seq
        .track_names
        .iter()
        .map(|n| n.to_lowercase().contains("bass"))
        .collect();
    let named_bass = bass_tracks.contains(&true);
    let (mut kick, mut bass, mut snare) = (Vec::new(), Vec::new(), Vec::new());
    let mut bass_sustain = Vec::<(f64, f64)>::new();
    for (index, note) in seq
        .notes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.kind == NoteKind::On && n.velocity > 0)
    {
        let beat = seq.beats_at_seconds(note.seconds);
        let times = match (note.channel, note.key) {
            (9, 35 | 36) => &mut kick,
            (9, 38 | 40) => &mut snare,
            (9, _) => continue,
            (_, key) if bass_tracks.get(note.track) == Some(&true) || !named_bass && key <= 48 => {
                if let Some(end) = ends.get(index).copied().flatten() {
                    let end = seq.beats_at_seconds(end);
                    if let Some(last) = bass_sustain.last_mut()
                        && beat <= last.1
                    {
                        last.1 = last.1.max(end);
                    } else {
                        bass_sustain.push((beat, end));
                    }
                }
                &mut bass
            }
            _ => continue,
        };
        if times.last().is_none_or(|last| beat - last > 0.06) {
            times.push(beat);
        }
    }
    // An uninterrupted bass pedal is distinct from a new bass entrance.
    let bass_at = |time: f64| {
        let i = bass_sustain.partition_point(|s| s.0 <= time);
        i.checked_sub(1)
            .and_then(|n| bass_sustain.get(n))
            .is_some_and(|s| s.1 > time)
    };
    let mut previous = f64::NEG_INFINITY;
    for &beat in &kick {
        if beat < 8.
            || beat - previous < 8.
            || count(&kick, beat - 2.1, beat) > 0
            || count(&bass, beat - 2., beat - 0.25) > 0
            || bass_at(beat - 0.50)
            || count(&bass, beat - 0.25, beat + 0.55) == 0
            || (count(&bass, beat - 0.25, beat + 4.) < 2 && !bass_at(beat + 1.5))
            || count(&kick, beat, beat + 4.) < 2
        {
            continue;
        }
        let late = count(&snare, beat - 2., beat);
        let roll = late >= 4 && late >= count(&snare, beat - 4., beat - 2.) + 2;
        let boundary = stages.iter().any(|s| {
            let at = seq.beats_at_seconds(s.seconds);
            (at - beat).abs() <= 1.
                && ["chorus", "hook", "climax"]
                    .contains(&s.label.trim().to_ascii_lowercase().as_str())
        });
        let energy_jump = seq.mu_texture.as_ref().is_some_and(|tex| {
            let level = |b: f64| tex.body(seq.seconds_at_beat(b));
            let before = (level(beat - 1.5) + level(beat - 0.75)) * 0.5;
            let after = (level(beat + 0.25) + level(beat + 1.25)) * 0.5;
            after > before + 0.22
        });
        if (roll || boundary || energy_jump) && !cues.iter().any(|b| (b - beat).abs() < 8.) {
            cues.push(beat);
            previous = beat;
        }
    }
    cues.sort_by(f64::total_cmp);
    cues.dedup();
    for beat in &cues {
        bevy::log::debug!("Mu twin drop cue at {:.2}s", seq.seconds_at_beat(*beat));
    }
    cues
}

pub(crate) fn motion(cues: &[f64], beat: f64) -> Vec2 {
    let next = cues.partition_point(|b| *b <= beat);
    let charge = cues
        .get(next)
        .map_or(0., |b| (1. - (b - beat) / BUILD_BEATS).clamp(0., 1.) as f32);
    let release = next
        .checked_sub(1)
        .map_or(0., |i| (1. - (beat - cues[i]) / 1.5).clamp(0., 1.) as f32);
    Vec2::new(charge * charge, release * release)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::{SongStage, TimedNote};

    fn fixture(roll: bool, rest: bool) -> MidiSequence {
        let mut seq = MidiSequence::default();
        let mut attacks = Vec::new();
        for b in 0..32 {
            if rest && (12..16).contains(&b) {
                continue;
            }
            attacks.push((f64::from(b), 9, 36));
            attacks.push((f64::from(b), 1, 40));
        }
        if roll {
            for n in 0..8 {
                attacks.push((14. + f64::from(n) * 0.25, 9, 38));
            }
        }
        attacks.sort_by(|a, b| a.0.total_cmp(&b.0));
        seq.notes = attacks
            .into_iter()
            .map(|(beat, channel, key)| TimedNote {
                seconds: seq.seconds_at_beat(beat),
                approach_seconds: 0.,
                track: usize::from(channel),
                channel,
                key,
                velocity: 90,
                kind: NoteKind::On,
            })
            .collect();
        seq
    }

    #[test]
    fn roll_needs_a_sustained_low_end_return() {
        assert_eq!(cues(&fixture(true, true), &[]), vec![16.]);
        assert!(cues(&fixture(true, false), &[]).is_empty());
        assert!(cues(&fixture(false, true), &[]).is_empty());
    }

    #[test]
    fn bass_can_land_on_one_long_note_but_a_pedal_across_the_break_is_not_a_return() {
        let mut seq = fixture(true, true);
        seq.notes
            .retain(|n| n.channel == 9 || seq.tempos.beats_at_seconds(n.seconds) <= 16.);
        let mut ends = vec![None; seq.notes.len()];
        let bass = |beat| {
            seq.notes
                .iter()
                .position(|n| n.channel != 9 && seq.beats_at_seconds(n.seconds) == beat)
                .unwrap()
        };
        ends[bass(16.)] = Some(seq.seconds_at_beat(19.));
        assert_eq!(cues(&seq, &ends), vec![16.]);
        ends[bass(11.)] = Some(seq.seconds_at_beat(16.));
        assert!(cues(&seq, &ends).is_empty());
    }

    #[test]
    fn marked_drops_have_a_seekable_build_and_release() {
        let mut seq = MidiSequence::default();
        for (beat, label) in [(8., "pre-drop"), (16., "drop 1")] {
            seq.stages.push(SongStage {
                seconds: seq.seconds_at_beat(beat),
                label: label.into(),
            });
        }
        let cues = cues(&seq, &[]);
        assert_eq!(cues, vec![16.]);
        assert_eq!(motion(&cues, 16.), Vec2::Y);
        assert_eq!(motion(&cues, 14.), Vec2::new(0.25, 0.));
        assert_eq!(motion(&cues, 19.), Vec2::ZERO);
    }
}
