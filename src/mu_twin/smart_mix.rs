//! Fuse the selected transcriptions in source-song time using CassetteMu's Smart Mix rules.
mod evidence;
mod phrase;
use super::{
    MuScore, MuTexture,
    comparison::{Scores, Studio},
};
use crate::{
    midi::{MidiSequence, NoteKind, TimedNote},
    midi_playback::MidiPlayback,
    player::MusicPlayer,
    settings::{MixStrategy, SceneStyle, SmartMixSettings, VisualSettings},
};
use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, poll_once},
};
use evidence::{Contour, Harmonics, Recording};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Clone, Debug)]
pub(super) struct Event {
    start: f64,
    end: f64,
    pitch: u8,
    velocity: u8,
    instrument: Arc<str>,
}
#[derive(Default)]
pub(super) struct Events {
    notes: Vec<Event>,
    drums: Vec<Event>,
}
impl Events {
    pub(super) fn read(seq: &MidiSequence, ends: &[Option<f64>]) -> Self {
        let mut events = Self::default();
        let labels: Vec<Arc<str>> = seq
            .track_names
            .iter()
            .map(|s| Arc::from(s.to_lowercase().replace(' ', "_")))
            .collect();
        for (n, &end) in seq.notes.iter().zip(ends) {
            if n.kind != NoteKind::On || n.velocity == 0 {
                continue;
            }
            let lane = if n.channel == 9 {
                &mut events.drums
            } else {
                &mut events.notes
            };
            lane.push(Event {
                start: n.seconds,
                end: end.unwrap_or(n.seconds + 0.12).max(n.seconds + 0.001),
                pitch: n.key,
                velocity: n.velocity,
                instrument: labels.get(n.track).cloned().unwrap_or_default(),
            });
        }
        events
    }
}
#[derive(Default)]
pub(super) struct Evidence {
    path: PathBuf,
    recording: OnceLock<Result<Recording, String>>,
    contour: Option<Contour>,
    dedicated: bool,
}
impl Evidence {
    pub(super) fn beside(path: &Path, dir: &Path) -> Self {
        let receipt = fs::read(dir.join("provenance.json"))
            .ok()
            .and_then(|s| serde_json::from_slice::<serde_json::Value>(&s).ok());
        let hash = receipt.as_ref().and_then(|r| r["models"]["audio"].as_str());
        let contour = hash.and_then(|h| {
            fs::read(dir.join("vocal-pitch.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Contour>(&bytes).ok())
                .filter(|c| c.valid(h))
        });
        Self {
            path: path.to_owned(),
            contour,
            dedicated: receipt.is_some_and(|r| r["tsumugi_drums"] == "Capybara ADToF"),
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy)]
struct Vote<'a> {
    source: usize,
    event: &'a Event,
    changed: bool,
    in_phrase: bool,
}
fn instrument(raw: &str) -> Option<&'static str> {
    if matches!(raw, "voice" | "vocal" | "sheetsage_vocal" | "vocal_harmony")
        || raw.starts_with("vocal_stem_")
    {
        return Some("voice");
    }
    if raw.starts_with("bass_stem_") {
        return Some("bass");
    }
    let s = raw.strip_prefix("synth_stem_").unwrap_or(raw);
    for (names, label) in [
        (&["bass"][..], "bass"),
        (&["guitar"], "guitar"),
        (
            &[
                "piano",
                "keyboard",
                "organ",
                "clavinet",
                "celesta",
                "accordion",
            ],
            "keys",
        ),
        (&["string", "violin", "cello", "harp"], "strings"),
        (&["brass", "trumpet", "trombone", "tuba"], "brass"),
        (
            &["flute", "woodwind", "sax", "clarinet", "oboe", "harmonica"],
            "winds",
        ),
    ] {
        if names.iter().any(|s2| s.contains(s2)) {
            return Some(label);
        }
    }
    if s.starts_with("synth") {
        Some("synth")
    } else if ["vibraphone", "chromatic_percussion", "timpani"].contains(&s) {
        Some("tuned_percussion")
    } else {
        None
    }
}
impl Vote<'_> {
    fn family(&self) -> usize {
        match self.source {
            2 | 3 => 2,
            // The worker's guitar/vocals/other/bass passes are also Tsumugi.
            4 if instrument(&self.event.instrument) != Some("keys") => 2,
            source => source,
        }
    }
}
fn voted_label(votes: &[Vote]) -> Arc<str> {
    let mut families: BTreeMap<usize, HashSet<&str>> = BTreeMap::new();
    for v in votes {
        if let Some(label) = instrument(&v.event.instrument) {
            families.entry(v.family()).or_default().insert(label);
        }
    }
    let mut counts = BTreeMap::<&str, usize>::new();
    for f in families.values().filter(|f| f.len() == 1) {
        *counts.entry(f.iter().next().unwrap()).or_default() += 1;
    }
    let best = counts.values().copied().max().unwrap_or(0);
    let mut leaders = counts.keys().filter(|&&k| counts[k] == best);
    let leader = leaders.next().copied().unwrap_or("unclassified");
    Arc::from(if votes.len() > 1 && leaders.next().is_none() {
        leader
    } else {
        "unclassified"
    })
}

// Closest pairs join first. Each detection votes once, with one vote per source
// and a bounded total cluster span even in a closely spaced repeated riff.
fn clusters(mut votes: Vec<Vote<'_>>, tolerance: f64) -> Vec<Vec<Vote<'_>>> {
    votes.sort_by(|a, b| {
        a.event
            .start
            .total_cmp(&b.event.start)
            .then(a.source.cmp(&b.source))
            .then(a.event.instrument.cmp(&b.event.instrument))
            .then(a.event.end.total_cmp(&b.event.end))
    });
    let mut edges = Vec::new();
    for (i, a) in votes.iter().enumerate() {
        for (j, b) in votes.iter().enumerate().skip(i + 1) {
            let gap = b.event.start - a.event.start;
            if gap > tolerance {
                break;
            }
            if a.source != b.source {
                edges.push((gap, i, j));
            }
        }
    }
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut parents: Vec<_> = (0..votes.len()).collect();
    let root = |p: &[usize], mut i: usize| {
        while i != p[i] {
            i = p[i];
        }
        i
    };
    let mut spans: Vec<_> = votes
        .iter()
        .map(|v| (v.event.start, v.event.start, 1u8 << v.source))
        .collect();
    for (_, a, b) in edges {
        let (a, b) = (root(&parents, a), root(&parents, b));
        let (lo, hi, mask) = spans[a];
        let (other_lo, other_hi, other_mask) = spans[b];
        let joined = (lo.min(other_lo), hi.max(other_hi), mask | other_mask);
        if mask & other_mask == 0 && joined.1 - joined.0 <= tolerance {
            parents[b] = a;
            spans[a] = joined;
        }
    }
    let mut groups = BTreeMap::<usize, Vec<Vote>>::new();
    for (i, vote) in votes.into_iter().enumerate() {
        groups.entry(root(&parents, i)).or_default().push(vote);
    }
    let mut result: Vec<_> = groups.into_values().collect();
    result.sort_by(|a, b| a[0].event.start.total_cmp(&b[0].event.start));
    result
}
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    (values[(values.len() - 1) / 2] + values[values.len() / 2]) * 0.5
}
fn changes(events: &[Event], audio: &Recording) -> HashSet<usize> {
    let mut lanes = BTreeMap::<&str, Vec<usize>>::new();
    for (i, n) in events.iter().enumerate() {
        lanes.entry(&n.instrument).or_default().push(i);
    }
    let mut supported = HashSet::new();
    for lane in lanes.values() {
        for i in 1..lane.len() {
            let a = &events[lane[i - 1]];
            let b = &events[lane[i]];
            if i >= 2 && a.start - events[lane[i - 2]].start <= 0.036
                || i + 1 < lane.len() && events[lane[i + 1]].start - b.start <= 0.036
            {
                continue;
            }
            if (1..=12).contains(&a.pitch.abs_diff(b.pitch))
                && (-0.07..=0.12).contains(&(b.start - a.end))
                && b.start - a.start >= 0.055
                && (a.end - a.start).min(b.end - b.start) >= 0.055
                && audio.change(a, b)
            {
                supported.extend([lane[i - 1], lane[i]]);
            }
        }
    }
    supported
}
struct Fused {
    notes: Vec<Event>,
    matched: usize,
}
fn fuse(
    selected: &[(usize, &Events)],
    kit: bool,
    opts: SmartMixSettings,
    audio: Option<&Recording>,
    contour: Option<&Contour>,
) -> Fused {
    use MixStrategy::*;
    let literal = matches!(opts.strategy, AllEvents | Deduplicate);
    let contextual = !kit && matches!(opts.strategy, Adaptive | RiffFocus);
    let mut harmonics = if opts.strategy == HarmonicRescue {
        audio.map(Harmonics::new)
    } else {
        None
    };
    let duration = audio.map_or(f64::INFINITY, Recording::duration);
    let mut lanes = BTreeMap::<(u8, &str), Vec<Vote>>::new();
    for &(source, input) in selected {
        let events = if kit { &input.drums } else { &input.notes };
        let phrasing = if contextual {
            phrase::members(events)
        } else {
            HashSet::new()
        };
        let steps = if opts.strategy == PitchChanges || contextual {
            audio.map(|a| changes(events, a)).unwrap_or_default()
        } else {
            HashSet::new()
        };
        let mut order: Vec<_> = events.iter().enumerate().collect();
        order.sort_by(|a, b| {
            a.1.start
                .total_cmp(&b.1.start)
                .then(a.1.end.total_cmp(&b.1.end))
                .then(a.1.instrument.cmp(&b.1.instrument))
        });
        let mut last = [f64::NEG_INFINITY; 128];
        for (i, e) in order {
            let p = e.pitch as usize;
            if !literal && (e.start - last[p] <= 0.012 || e.start >= duration) {
                continue;
            }
            last[p] = e.start;
            let label = if !kit && opts.strategy == Deduplicate && opts.match_instruments {
                instrument(&e.instrument).unwrap_or(&e.instrument)
            } else {
                ""
            };
            lanes.entry((e.pitch, label)).or_default().push(Vote {
                source,
                event: e,
                changed: steps.contains(&i),
                in_phrase: phrasing.contains(&i),
            });
        }
    }
    if contextual {
        let groups = lanes
            .into_values()
            .flat_map(|votes| clusters(votes, 0.065))
            .collect();
        return phrase::fuse(groups, opts.strategy, audio, contour);
    }
    let mut notes: Vec<Event> = vec![];
    let mut matched = 0;
    for votes in lanes.into_values() {
        let mut sounding = Vec::<(usize, u8, bool)>::new();
        for group in clusters(votes, if kit { 0.030 } else { 0.065 }) {
            let first = group[0];
            let shared = group.len() > 1;
            if opts.strategy == AllEvents {
                matched += usize::from(shared) * group.len();
                notes.extend(group.iter().map(|v| v.event.clone()));
                continue;
            }
            let mut note = first.event.clone();
            if opts.strategy == Deduplicate {
                note.end = group.iter().map(|v| v.event.end).fold(note.end, f64::max);
                let mut counts = HashMap::new();
                for v in &group {
                    *counts.entry(&v.event.instrument).or_insert(0) += 1;
                }
                let max = counts.values().max().unwrap();
                note.instrument = group
                    .iter()
                    .find(|v| counts.get(&v.event.instrument) == Some(max))
                    .unwrap()
                    .event
                    .instrument
                    .clone();
            } else {
                note.start = median(group.iter().map(|v| v.event.start).collect());
                note.end = (note.start
                    + median(group.iter().map(|v| v.event.end - v.event.start).collect()))
                .min(duration);
                note.velocity = median(group.iter().map(|v| f64::from(v.event.velocity)).collect())
                    .round() as u8;
                let independent = group.iter().any(|v| v.family() != first.family());
                if opts.strategy == Agreement && !independent {
                    continue;
                }
                let vocal = group
                    .iter()
                    .any(|v| instrument(&v.event.instrument) == Some("voice"));
                let voice = (vocal || opts.strategy == VocalContour)
                    && contour.is_some_and(|c| c.supports(&note));
                let balanced = independent
                    || vocal && voice
                    || audio.is_some_and(|a| group.iter().any(|v| a.attack(v.event)));
                let mask = group.iter().fold(0u8, |m, v| m | (1 << v.source));
                if !balanced {
                    let overtone = harmonics.as_mut().is_some_and(|h| h.supports(&note));
                    if !(overtone
                        || opts.strategy == VocalContour && voice
                        || group.iter().any(|v| v.changed))
                    {
                        continue;
                    }
                    sounding.retain(|(idx, ..)| notes[*idx].end > note.start);
                    if overtone
                        && let Some((_, sources, was_shared)) =
                            sounding.iter_mut().rev().find(|(idx, m, _)| {
                                let prev = &notes[*idx];
                                m & mask == 0
                                    && prev.end.min(note.end) - prev.start.max(note.start)
                                        >= (note.end - note.start) * 0.8
                            })
                    {
                        *sources |= mask;
                        matched += usize::from(!*was_shared);
                        *was_shared = true;
                        continue;
                    }
                }
                if voice {
                    note.instrument = "voice".into();
                } else if opts.strategy != HarmonicRescue || shared {
                    note.instrument = voted_label(&group);
                }
                if opts.strategy == HarmonicRescue {
                    sounding.push((notes.len(), mask, shared));
                }
            }
            notes.push(note);
            matched += usize::from(shared);
        }
    }
    Fused { notes, matched }
}

pub(crate) struct MixResult {
    pub score: MuScore,
    pub notes: usize,
    pub drums: usize,
    pub matched: usize,
}
impl Scores {
    pub(crate) fn mix(&self, opts: SmartMixSettings) -> Result<MixResult, String> {
        use MixStrategy::*;
        let selected: Vec<_> = self
            .0
            .iter()
            .enumerate()
            .filter(|(i, _)| opts.sources[*i])
            .filter_map(|(i, s)| s.as_ref().map(|s| (i, &s.events)))
            .collect();
        let Some(&(first, _)) = selected.first() else {
            return Err("Choose an available source for Smart Mix.".into());
        };
        let audio = if matches!(opts.strategy, AllEvents | Deduplicate | Agreement) {
            None
        } else {
            Some(
                self.1
                    .recording
                    .get_or_init(|| Recording::load(&self.1.path))
                    .as_ref()
                    .map_err(Clone::clone)?,
            )
        };
        let fused = fuse(&selected, false, opts, audio, self.1.contour.as_ref());
        let drums = if matches!(opts.strategy, AllEvents | Deduplicate) {
            fuse(&selected, true, opts, None, None).notes
        } else {
            let chosen = selected
                .iter()
                .rev()
                .find(|(i, e)| self.1.dedicated && matches!(i, 2 | 3) && !e.drums.is_empty())
                .or_else(|| selected.iter().find(|(_, e)| !e.drums.is_empty()));
            match (chosen, opts.strategy, audio) {
                (Some(&primary), Adaptive, Some(recording)) => {
                    phrase::drums(primary, &selected, recording)
                }
                (Some((_, e)), _, _) => e.drums.clone(),
                (None, _, _) => Vec::new(),
            }
        };
        let notes = fused.notes.len();
        let drum_count = drums.len();
        let texture = self.0[first].as_ref().unwrap().score.texture.clone();
        let score = make_score(fused.notes, drums, texture);
        Ok(MixResult {
            score,
            notes,
            drums: drum_count,
            matched: fused.matched,
        })
    }
}
fn make_score(notes: Vec<Event>, drums: Vec<Event>, texture: Option<MuTexture>) -> MuScore {
    let mut events: Vec<_> = notes
        .into_iter()
        .map(|e| (e, 0))
        .chain(drums.into_iter().map(|e| (e, 9)))
        .collect();
    events.sort_by(|(a, _), (b, _)| {
        a.start
            .total_cmp(&b.start)
            .then(a.pitch.cmp(&b.pitch))
            .then(a.end.total_cmp(&b.end))
    });
    let mut sequence = MidiSequence {
        mu_texture: texture,
        ..Default::default()
    };
    let mut ids = BTreeMap::new();
    let mut ends = Vec::with_capacity(events.len());
    for (e, channel) in events {
        let track = *ids.entry(e.instrument.clone()).or_insert_with(|| {
            sequence.track_names.push(e.instrument.to_string());
            sequence.track_names.len() - 1
        });
        sequence.notes.push(TimedNote {
            track,
            seconds: e.start,
            approach_seconds: e.start,
            velocity: e.velocity,
            channel,
            key: e.pitch,
            kind: NoteKind::On,
        });
        ends.push(Some(e.end));
    }
    MuScore::new(&sequence, &ends)
}

#[derive(Resource, Default)]
pub(crate) struct SmartMix {
    request: Option<(Entity, SmartMixSettings)>,
    task: Option<Task<Result<MixResult, String>>>,
    pub result: Option<Result<MixResult, String>>,
}
pub(super) fn prepare(
    mut mix: ResMut<SmartMix>,
    studio: Res<Studio>,
    settings: Res<VisualSettings>,
    player: Res<MusicPlayer>,
    songs: Query<&MidiPlayback>,
) {
    let active = settings.background.scene == SceneStyle::MuTwin && studio.uses_mix();
    let current = player
        .song_entity()
        .and_then(|song| songs.get(song).ok().map(|p| (song, p)));
    let Some((entity, song)) = current.filter(|_| active) else {
        if mix.request.is_some() {
            *mix = SmartMix::default();
        }
        return;
    };
    let options = settings.background.smart_mix;
    if mix.request != Some((entity, options)) {
        let scores = song.shared_comparisons();
        mix.result = None;
        mix.request = Some((entity, options));
        mix.task = Some(AsyncComputeTaskPool::get().spawn(async move { scores.mix(options) }));
    }
    if let Some(task) = &mut mix.task
        && let Some(result) = block_on(poll_once(task))
    {
        if let Ok(m) = &result {
            info!(
                "Smart Mix {:?}: {} notes ({} shared), {} drums",
                options.strategy, m.notes, m.matched, m.drums
            );
        }
        mix.result = Some(result);
        mix.task = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(start: f64, name: &str) -> Event {
        Event {
            start,
            end: start + 0.15,
            pitch: 60,
            velocity: 100,
            instrument: name.into(),
        }
    }
    fn source(notes: &[(f64, &str)]) -> Events {
        Events {
            notes: notes.iter().map(|&(t, s)| event(t, s)).collect(),
            drums: Vec::new(),
        }
    }
    #[test]
    fn closest_attacks_preserve_reattacks_and_family_votes_across_source_masks() {
        let a = source(&[(0.97, "synth_lead"), (1.073, "synth_lead")]);
        let b = source(&[(1.01, "electric_guitar"), (1.08, "electric_guitar")]);
        let c = source(&[(1.079, "distorted_guitar")]);
        let d = source(&[(1.07, "synth_stem_distorted_guitar")]);
        let options = SmartMixSettings {
            strategy: MixStrategy::Agreement,
            ..Default::default()
        };
        assert_eq!(options.sources, [true, true, true, true, false]);
        let result = fuse(
            &[(0, &a), (1, &b), (2, &c), (3, &d)],
            false,
            options,
            None,
            None,
        );
        assert_eq!((result.notes.len(), result.matched), (2, 2));
        assert!((result.notes[0].start - 0.99).abs() < 0.001);
        assert_eq!(
            (&*result.notes[0].instrument, &*result.notes[1].instrument),
            ("unclassified", "guitar")
        );
        assert!(
            fuse(&[(2, &c), (3, &d), (4, &c)], false, options, None, None)
                .notes
                .is_empty()
        );
        assert_eq!(
            fuse(&[(1, &b), (3, &d)], false, options, None, None)
                .notes
                .len(),
            1
        );
    }
    #[test]
    fn related_scores_share_one_timing_vote_and_chord_attacks_do_not_form_a_riff() {
        let a = source(&[(1., "guitar")]);
        let b = source(&[(1.05, "guitar")]);
        let result = fuse(
            &[(0, &a), (2, &b), (3, &b), (4, &b)],
            false,
            SmartMixSettings {
                strategy: MixStrategy::Adaptive,
                ..Default::default()
            },
            None,
            None,
        );
        assert_eq!((result.notes.len(), result.matched), (1, 1));
        assert!((result.notes[0].start - 1.025).abs() < 1e-6);
        let mut chords = vec![];
        for start in [0.1, 0.24, 0.38] {
            for pitch in [60, 64, 67] {
                chords.push(Event {
                    pitch,
                    ..event(start, "piano")
                });
            }
        }
        assert!(phrase::members(&chords).is_empty());
    }

    #[test]
    fn raw_and_deduplicated_mixes_respect_note_and_drum_tolerance() {
        let a = source(&[(1.0, "guitar"), (1.18, "guitar")]);
        let b = source(&[(1.05, "piano")]);
        let got = |strategy, match_instruments, kit| {
            let a = Events {
                notes: a.notes.clone(),
                drums: a.notes.clone(),
            };
            let b = Events {
                notes: b.notes.clone(),
                drums: b.notes.clone(),
            };
            fuse(
                &[(0, &a), (1, &b)],
                kit,
                SmartMixSettings {
                    strategy,
                    match_instruments,
                    ..Default::default()
                },
                None,
                None,
            )
            .notes
            .len()
        };
        assert_eq!(got(MixStrategy::AllEvents, false, false), 3);
        assert_eq!(got(MixStrategy::Deduplicate, false, false), 2);
        assert_eq!(got(MixStrategy::Deduplicate, true, false), 3);
        assert_eq!(got(MixStrategy::Deduplicate, false, true), 3);
    }
}
