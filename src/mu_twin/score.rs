use std::collections::BTreeMap;

use bevy::prelude::*;

use super::{MuTexture, harmony::Harmony};
use crate::midi::{MidiSequence, NoteKind};
use crate::settings::DrumTarget;

const RELEASE_SECONDS: f64 = 0.12;
const LONGEST_DRUM_SECONDS: f64 = 0.80;

#[derive(Clone, Copy, Debug)]
pub(super) struct Voice {
    pub start: f64,
    pub end: f64,
    pub pitch: u8,
    pub strength: f32,
    pub step: Option<u8>,
    pub figure: Figure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Figure {
    #[default]
    Phrase,
    Repeat,
    Trill,
    Climb,
    Fall,
    Arpeggio,
}

fn figure(notes: &[u8]) -> Figure {
    use Figure::*;
    if notes.len() < 3 {
        return Phrase;
    }
    if notes.iter().all(|p| *p == notes[0]) {
        return Repeat;
    }
    if notes.len() >= 4
        && notes[0] != notes[1]
        && notes.iter().enumerate().all(|(i, p)| *p == notes[i % 2])
    {
        return Trill;
    }
    let pcs = notes.iter().fold(0u16, |m, p| m | 1 << (p % 12));
    if pcs.count_ones() == 3
        && notes
            .windows(2)
            .filter(|w| w[1].abs_diff(w[0]) >= 3)
            .count()
            >= 2
        && (0..12).any(|root| {
            [[0, 4, 7], [0, 3, 7], [0, 3, 6], [0, 4, 8]]
                .iter()
                .any(|chord| {
                    chord
                        .iter()
                        .all(|offset| pcs & (1 << ((root + offset) % 12)) != 0)
                })
        })
    {
        return Arpeggio;
    }
    if notes.windows(2).all(|w| w[0] <= w[1]) {
        return Climb;
    }
    if notes.windows(2).all(|w| w[0] >= w[1]) {
        return Fall;
    }
    Phrase
}

pub(super) const CHORD_WINDOW: f64 = 0.036;
impl Voice {
    pub fn visual_end(&self, stream: bool) -> f64 {
        let end = self.end + RELEASE_SECONDS;
        if stream {
            end.max(self.start + 0.48)
        } else {
            end
        }
    }
}
const REPEAT_GAP: f64 = 0.450;

fn mark_runs(
    voices: &[Voice],
    indices: &[usize],
    max_gap: f64,
    max_duration: f64,
    riffs: &mut [bool],
) {
    let mut groups = Vec::<std::ops::Range<usize>>::new();
    for (i, &index) in indices.iter().enumerate() {
        if let Some(last) = groups.last_mut()
            && voices[index].start - voices[indices[last.start]].start <= CHORD_WINDOW
        {
            last.end = i + 1;
        } else {
            groups.push(i..i + 1);
        }
    }
    for triple in groups.windows(3) {
        let starts = |i: usize| voices[indices[triple[i].start]].start;
        let gap = (starts(2) - starts(1)).max(starts(1) - starts(0));
        if gap > max_gap {
            continue;
        }
        let limit = max_duration.min(gap * 1.32 + 0.035);
        let qualifies = |i: &usize| voices[*i].end - voices[*i].start <= limit;
        if triple
            .iter()
            .all(|g| indices[g.clone()].iter().any(qualifies))
        {
            for &i in &indices[triple[0].start..triple[2].end] {
                riffs[i] |= qualifies(&i);
            }
        }
    }
}

fn classify(voices: &mut [Voice]) {
    let all: Vec<_> = (0..voices.len()).collect();
    let mut flags = vec![false; all.len()];
    mark_runs(voices, &all, 0.29, 0.34, &mut flags);
    let mut pitches: [Vec<usize>; 128] = std::array::from_fn(|_| Vec::new());
    for i in all {
        pitches[usize::from(voices[i].pitch)].push(i);
    }
    for repeats in pitches.iter().filter(|v| v.len() >= 3) {
        mark_runs(voices, repeats, REPEAT_GAP, 0.50, &mut flags);
    }
    let mut onset = f64::NEG_INFINITY;
    let mut step = 0;
    for (v, is_riff) in voices.iter_mut().zip(flags) {
        if !is_riff {
            continue;
        }
        let gap = v.start - onset;
        if gap > CHORD_WINDOW {
            step = if gap > REPEAT_GAP { 0 } else { (step + 1) % 8 };
            onset = v.start;
        }
        v.step = Some(step);
    }
}

// Analyze local runs of distinct attacks. Simultaneous chord members share a
// station and never supply additional steps for evidence of a melodic figure.
fn describe_riffs(riffs: &mut [Voice]) {
    let mut stations: Vec<(usize, f64, u8)> = Vec::new();
    for (i, note) in riffs.iter().enumerate() {
        if let Some(s) = stations.last_mut()
            && note.start - s.1 <= CHORD_WINDOW
        {
            s.2 = s.2.max(note.pitch);
        } else {
            stations.push((i, note.start, note.pitch));
        }
    }
    let mut first = 0;
    while first < stations.len() {
        let mut end = first + 1;
        while end < stations.len() && stations[end].1 - stations[end - 1].1 <= REPEAT_GAP {
            end += 1;
        }
        for i in first..end {
            let width = (end - first).min(5);
            let lo = i.saturating_sub(2).clamp(first, end - width);
            let mut pitches = [0u8; 5];
            for (pitch, s) in pitches.iter_mut().zip(&stations[lo..lo + width]) {
                *pitch = s.2;
            }
            let shape = figure(&pitches[..width]);
            let next = stations.get(i + 1).map_or(riffs.len(), |v| v.0);
            for v in &mut riffs[stations[i].0..next] {
                v.figure = shape;
            }
        }
        first = end;
    }
}

// Exact exponential segments between score changes. Sampling the glide never
// depends on how many frames were rendered before a seek.
#[derive(Clone, Copy)]
struct Key {
    time: f64,
    from: Vec3,
    target: Vec3, // pitch, level, chord spread
    hold: f32,
}
impl Key {
    fn at(&self, time: f64) -> Vec3 {
        let dt = (time - self.time) as f32;
        let tau = Vec3::new(
            0.08,
            if self.target.y > self.from.y {
                0.03
            } else {
                0.12
            },
            0.12,
        );
        self.target + (self.from - self.target) * (-Vec3::splat(dt) / tau).exp()
    }
}

fn curve(voices: &[Voice]) -> Vec<Key> {
    let mut edges = Vec::with_capacity(voices.len() * 2);
    for v in voices {
        edges.push((v.start, 1, v));
        edges.push((v.end, -1, v));
    }
    edges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut keys = Vec::<Key>::new();
    let mut sums = [0.0_f64; 4];
    let mut count = 0;
    let mut i = 0;
    while i < edges.len() {
        let time = edges[i].0;
        while i < edges.len() && edges[i].0 == time {
            let (_, delta, v) = edges[i];
            let w = f64::from(v.strength) * f64::from(delta);
            let pitch = f64::from(v.pitch);
            for (acc, value) in
                sums.iter_mut()
                    .zip([1.0, pitch, pitch * pitch, (v.end - v.start).min(1.4)])
            {
                *acc += w * value;
            }
            count += delta;
            i += 1;
        }
        let last = keys.last();
        let pitch = if count > 0 {
            (sums[1] / sums[0]) as f32
        } else {
            last.map_or(60.0, |k| k.target.x)
        };
        let spread = if count > 0 {
            ((sums[2] / sums[0] - (sums[1] / sums[0]).powi(2))
                .max(0.0)
                .sqrt()
                / 12.0) as f32
        } else {
            0.0
        };
        let level = if count > 0 {
            0.48 + 0.52 * (sums[0] / f64::from(count)) as f32
        } else {
            0.0
        };
        keys.push(Key {
            time,
            from: last.map_or(Vec3::new(pitch, 0.0, 0.0), |k| k.at(time)),
            target: Vec3::new(pitch, level, spread),
            hold: if count > 0 {
                (sums[3] / sums[0] / 1.4) as f32
            } else {
                0.0
            },
        });
    }
    keys
}

pub(super) struct Track {
    riffs: Vec<Voice>,
    classic: Vec<Key>,
    all: Vec<Key>,
    center: f32,
    span: f32,
    pub hue: f32,
    pub lift: f32,
    pub size: f32,
}

#[derive(Clone, Copy)]
pub(super) struct Tone {
    pub height: f32,
    pub energy: f32,
    pub chord_width: f32,
    pub core: f32,
    pub hold: f32,
}
impl Track {
    fn new(mut voices: Vec<Voice>, name: &str) -> Self {
        let mut register = [0.0; 128];
        for v in &voices {
            register[usize::from(v.pitch)] += v.end - v.start;
        }
        let total: f64 = register.iter().sum();
        let percentile = |fraction| {
            let mut weight = 0.0;
            register
                .iter()
                .position(|duration| {
                    weight += duration;
                    weight >= fraction * total
                })
                .unwrap_or(60) as f32
        };
        let low = percentile(0.1);
        let high = percentile(0.9);
        classify(&mut voices);
        let all = curve(&voices);
        let (mut riffs, held): (Vec<_>, Vec<_>) =
            voices.into_iter().partition(|v| v.step.is_some());
        describe_riffs(&mut riffs);
        let name = name.to_lowercase().replace(' ', "_");
        let bass = name.contains("bass");
        let vocal = name.contains("voice") || name.contains("vocal");
        let hue = match name.as_str() {
            "electric_bass" | "acoustic_bass" | "synth_bass_1" => 218.0,
            "distorted_electric_guitar" | "electric_guitar" => 292.0,
            "synth_lead" | "lead_1_(square)" => 130.0,
            "voice" | "vocal" | "vocal_harmony" => 35.0,
            _ => {
                ((if bass {
                    218
                } else if vocal {
                    35
                } else {
                    160
                }) + name.len() * 31) as f32
                    % 360.0
            }
        };
        Self {
            riffs,
            classic: curve(&held),
            all,
            center: (low + high) * 0.5,
            span: (high - low).max(12.0),
            hue,
            lift: if bass {
                0.095
            } else if vocal {
                -0.045
            } else {
                0.0
            },
            size: if bass { 0.86 } else { 1.0 },
        }
    }
    pub fn height(&self, pitch: f32) -> f32 {
        let register =
            (pitch - 60.0) / 72.0 * 0.15 + (pitch - self.center) / self.span * 0.6 * 0.85;
        (0.51 + self.lift - 0.46 * (register / 0.46).tanh() * 0.5 * 3.0 * 1.4).clamp(0.12, 0.88)
    }
    pub fn riffs_at(&self, time: f64, stream: bool) -> impl Iterator<Item = &Voice> {
        let start = self
            .riffs
            .partition_point(|v| v.start < time - (0.5 + RELEASE_SECONDS));
        let end = self.riffs.partition_point(|v| v.start <= time);
        self.riffs[start..end]
            .iter()
            .filter(move |v| time < v.visual_end(stream))
    }
    /// Follow the nearest voice of the next chord without jumping across a rest.
    pub fn next_riff(&self, voice: &Voice) -> Option<&Voice> {
        let next = self
            .riffs
            .partition_point(|v| v.start <= voice.start + CHORD_WINDOW);
        let chord = self.riffs.get(next..)?;
        let start = chord.first()?.start;
        if start - voice.start > REPEAT_GAP {
            return None;
        }
        chord
            .iter()
            .take_while(|v| v.start - start <= CHORD_WINDOW)
            .min_by_key(|v| v.pitch.abs_diff(voice.pitch))
    }
    pub fn sample(&self, time: f64, all: bool) -> Option<Tone> {
        let keys = if all { &self.all } else { &self.classic };
        let key = keys.get(keys.partition_point(|k| k.time <= time).checked_sub(1)?)?;
        let value = key.at(time);
        (value.y > 0.003).then(|| Tone {
            height: self.height(value.x),
            energy: value.y,
            chord_width: value.z.clamp(0.0, 1.0),
            core: if key.target.y > 0.0 {
                1.0
            } else {
                (1.0 - ((time - key.time) / RELEASE_SECONDS).clamp(0.0, 1.0) as f32).powi(2)
            },
            hold: key.hold,
        })
    }
}

struct Hit {
    ordinal: usize,
    start: f64,
    pitch: u8,
    strength: f32,
}

pub(super) struct Drum {
    pub kind: DrumTarget,
    pub ordinal: usize,
    pub pitch: u8,
    pub age: f32,
    pub energy: f32,
}

impl Hit {
    fn at(&self, seconds: f64) -> Option<Drum> {
        let kind = DrumTarget::family(self.pitch);
        let lifetime = match kind {
            DrumTarget::Kick | DrumTarget::Snare => 0.36,
            DrumTarget::Clap => 0.32,
            DrumTarget::ClosedHat => 0.15,
            DrumTarget::OpenHat => 0.48,
            DrumTarget::Tom => 0.42,
            DrumTarget::Crash => LONGEST_DRUM_SECONDS,
            DrumTarget::Ride => 0.55,
            DrumTarget::Stick => 0.20,
            DrumTarget::Shaker => 0.22,
            DrumTarget::Hand => 0.30,
            _ => 0.24,
        };
        let elapsed = seconds - self.start;
        let age = (elapsed / lifetime) as f32;
        (age < 1.0).then(|| Drum {
            ordinal: self.ordinal,
            kind,
            pitch: self.pitch,
            age,
            energy: self.strength * (1.0 - (-elapsed as f32 / 0.006).exp()) * (1.0 - age).powf(1.8),
        })
    }
}

/// Reuse Oscili's FIFO note releases to index both held notes and short histories.
/// All samples are functions of source time, so seek and paused edits need no replay.
pub(crate) struct MuScore {
    pub(super) tracks: Vec<Track>,
    pub(super) melodic_tracks: Option<Vec<Track>>,
    pub(super) harmony: Harmony,
    drums: Vec<Hit>,
    pub(crate) drum_keys: u128,
    pub(super) texture: Option<MuTexture>,
}

impl MuScore {
    pub(crate) fn new(sequence: &MidiSequence, ends: &[Option<f64>]) -> Self {
        let mut tracks = BTreeMap::<_, Vec<Voice>>::new();
        let mut melody = BTreeMap::<_, Vec<Voice>>::new();
        let mut drums = Vec::new();
        let mut ordinals = [0; 128];
        let mut previous = [f64::NEG_INFINITY; 128];
        for (note, end) in sequence.notes.iter().zip(ends) {
            if note.kind != NoteKind::On || note.velocity == 0 {
                continue;
            }
            let strength = f32::from(note.velocity) / 127.0;
            if note.channel == 9 {
                let group = usize::from(match note.key {
                    35 | 36 => 36,
                    38 | 40 => 38,
                    pitch => pitch,
                });
                if note.seconds - previous[group] >= 0.002 {
                    previous[group] = note.seconds;
                    ordinals[group] += 1;
                }
                drums.push(Hit {
                    ordinal: ordinals[group] - 1,
                    start: note.seconds,
                    pitch: note.key,
                    strength,
                });
                continue;
            }
            let end = end.unwrap_or(note.seconds + 0.12).max(note.seconds + 0.01);
            let voice = Voice {
                start: note.seconds,
                end,
                step: None,
                figure: Figure::Phrase,
                pitch: note.key,
                strength,
            };
            tracks.entry(note.track).or_default().push(voice);
            melody
                .entry((note.track, note.channel))
                .or_default()
                .push(voice);
        }
        let make_track = |(index, voices): (usize, Vec<Voice>)| {
            let name = sequence.track_names.get(index).map_or("", String::as_str);
            let mut track = Track::new(voices, name);
            if name.is_empty() {
                track.hue = (179. + index as f32 * 137.508) % 360.;
            }
            track
        };
        let harmony = Harmony::extract(&mut melody);
        let melodic_tracks = (!harmony.is_empty()).then(|| {
            melody
                .into_iter()
                .filter(|(_, voices)| !voices.is_empty())
                .map(|((track, _), voices)| make_track((track, voices)))
                .collect()
        });
        Self {
            tracks: tracks.into_iter().map(make_track).collect(),
            melodic_tracks,
            harmony,
            texture: sequence.mu_texture.clone(),
            drum_keys: drums
                .iter()
                .fold(0u128, |keys, hit| keys | (1u128 << hit.pitch)),
            drums,
        }
    }

    pub(super) fn signal(&self, time: f64, beats: &impl Fn(f64) -> f32, tracks: &[Track]) -> Vec4 {
        if let Some(texture) = &self.texture {
            return texture.sample(time);
        }
        // Reconstruct a music-driven texture for ordinary MIDI companions.
        // Register and activity push the projection while beat phase carries the drift.
        let phase = beats(time) * std::f32::consts::TAU / 12.0;
        let mut weight = 0.0;
        let mut height = 0.0;
        let mut energy = 0.0_f32;
        for track in tracks {
            if let Some(t) = track.sample(time, true) {
                height += (0.5 - t.height) * t.energy;
                weight += t.energy;
                energy = energy.max(t.energy);
            }
        }
        let register = height / weight.max(1.0);
        Vec4::new(
            (0.5 + phase.sin() * 0.36 + register * 0.37).clamp(0.0, 1.0),
            (0.5 + register * 1.1).clamp(0.0, 1.0),
            (0.38 + 0.22 * (phase * 0.71).sin() + register * 0.6 + energy * 0.23).clamp(0.0, 1.0),
            phase,
        )
    }

    pub(super) fn drums_at(&self, seconds: f64) -> impl Iterator<Item = Drum> {
        let start = self
            .drums
            .partition_point(|hit| hit.start < seconds - LONGEST_DRUM_SECONDS);
        let end = self.drums.partition_point(|hit| hit.start <= seconds);
        self.drums[start..end]
            .iter()
            .filter_map(move |hit| hit.at(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::TimedNote;

    #[test]
    fn coincident_attacks_on_different_midi_channels_keep_the_separate_lead() {
        let mut sequence = MidiSequence::default();
        for (time, channel, key) in [
            (0., 0, 60),
            (0., 0, 64),
            (0., 0, 67),
            (0., 1, 72),
            (0.2, 1, 74),
            (0.4, 1, 76),
        ] {
            sequence.notes.push(TimedNote {
                track: 0,
                seconds: time,
                approach_seconds: 0.,
                channel,
                key,
                kind: NoteKind::On,
                velocity: 100,
            });
        }
        let score = MuScore::new(
            &sequence,
            &[
                Some(0.4),
                Some(0.4),
                Some(0.4),
                Some(0.18),
                Some(0.38),
                Some(0.58),
            ],
        );
        let melody = score.melodic_tracks.unwrap();
        assert_eq!(melody.len(), 1);
        assert_eq!(
            melody[0].riffs.iter().map(|v| v.pitch).collect::<Vec<_>>(),
            [72, 74, 76]
        );
        assert!(score.harmony.at(0.1).is_some());
    }

    #[test]
    fn distinct_onsets_identify_local_melodic_figures() {
        for (pitches, expected) in [
            ([63, 63, 63, 63, 63], Figure::Repeat),
            ([64, 66, 64, 66, 64], Figure::Trill),
            ([60, 62, 64, 65, 67], Figure::Climb),
            ([67, 65, 64, 62, 60], Figure::Fall),
            ([60, 64, 67, 72, 67], Figure::Arpeggio),
            ([60, 61, 68, 66, 63], Figure::Phrase),
        ] {
            let mut voices: Vec<_> = pitches
                .into_iter()
                .enumerate()
                .map(|(i, pitch)| Voice {
                    pitch,
                    start: i as f64 * 0.16,
                    end: i as f64 * 0.16 + 0.1,
                    strength: 1.,
                    step: Some(i as u8),
                    figure: Figure::Phrase,
                })
                .collect();
            describe_riffs(&mut voices);
            assert!(voices.iter().all(|v| v.figure == expected), "{pitches:?}");
        }
    }

    #[test]
    fn riff_stations_group_chords_leave_sustains_and_restart_after_a_rest() {
        let note = |start: f64, length: f64, pitch: u8| Voice {
            start,
            end: start + length,
            pitch,
            strength: 1.0,
            step: None,
            figure: Figure::Phrase,
        };
        let mut voices = [
            note(0.0, 1.4, 40),
            note(0.00, 0.09, 60),
            note(0.02, 0.10, 64),
            note(0.18, 0.10, 62),
            note(0.36, 0.10, 65),
            note(1.2, 0.05, 48),
            note(2.0, 0.31, 72),
            note(2.4, 0.31, 72),
            note(2.8, 0.31, 72),
        ];
        classify(&mut voices);
        assert_eq!(
            voices.map(|v| v.step),
            [
                None,
                Some(0),
                Some(0),
                Some(1),
                Some(2),
                None,
                Some(0),
                Some(1),
                Some(2)
            ]
        );
        let track = Track::new(voices.to_vec(), "piano");
        assert_eq!(track.riffs_at(0.20, false).count(), 3);
        assert_eq!(track.riffs_at(1.3, false).count(), 0);
        assert!(track.sample(0.60, false).unwrap().energy > 0.95);
        assert_eq!(track.riffs_at(0.20, false).count(), 3);
    }

    #[test]
    fn score_samples_overlapping_notes_and_releases_at_any_position() {
        let note = |seconds, key, channel| TimedNote {
            seconds,
            approach_seconds: seconds - 0.5,
            track: usize::from(channel),
            channel,
            key,
            velocity: 127,
            kind: NoteKind::On,
        };
        let score = MuScore::new(
            &MidiSequence {
                notes: vec![note(1.0, 48, 0), note(1.2, 72, 0), note(1.3, 36, 9)],
                ..default()
            },
            &[Some(1.9), Some(1.5), None],
        );
        let track = &score.tracks[0];
        let height = track.sample(1.05, false).unwrap().height;
        assert!(track.sample(1.25, false).unwrap().height < height);
        assert!((track.sample(1.85, false).unwrap().height - height).abs() < 0.03);
        assert!(
            track.sample(1.95, false).unwrap().energy < track.sample(1.8, false).unwrap().energy
        );
        assert!(track.sample(2.8, false).is_none());
        assert!(track.sample(0.5, false).is_none());
        assert_eq!(track.sample(1.05, false).unwrap().height, height);
        assert!(
            score
                .drums_at(1.34)
                .any(|drum| drum.kind == DrumTarget::Kick)
        );
        assert_eq!(score.drums_at(1.67).count(), 0);
    }
}
