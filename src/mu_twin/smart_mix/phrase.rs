//! Phrase-aware fusion. Independent model families establish anchors. Only the
//! selected sources can propose a note, even when the recording contains more.
use super::{
    Contour, Event, Events, Fused, Harmonics, MixStrategy, Recording, Vote, clusters, instrument,
    median, voted_label,
};
use std::collections::{BTreeMap, HashSet};

/// Three short, successive attacks on one instrument, including repeated notes.
/// A long overlapping pedal or the pitches of a block chord cannot form a run.
pub(super) fn members(events: &[Event]) -> HashSet<usize> {
    let mut lanes = BTreeMap::<&str, Vec<usize>>::new();
    for (i, n) in events.iter().enumerate() {
        lanes.entry(&n.instrument).or_default().push(i);
    }
    let mut members = HashSet::new();
    for lane in lanes.values() {
        // Group simultaneous pitches before checking for a monophonic phrase.
        let mut stations: Vec<(usize, bool)> = Vec::new();
        for &i in lane {
            if let Some((first, single)) = stations.last_mut()
                && events[i].start - events[*first].start <= 0.036
            {
                *single = false;
            } else {
                stations.push((i, true));
            }
        }
        for run in stations.windows(3) {
            if !run
                .iter()
                .all(|&(i, single)| single && events[i].end - events[i].start <= 0.55)
            {
                continue;
            }
            if run.windows(2).all(|w| {
                let a = &events[w[0].0];
                let b = &events[w[1].0];
                (0.045..=0.45).contains(&(b.start - a.start)) && a.end <= b.start + 0.08
            }) {
                members.extend(run.iter().map(|r| r.0));
            }
        }
    }
    members
}

fn independent(group: &[Vote]) -> bool {
    group.iter().any(|v| v.family() != group[0].family())
}

type Anchors<'a> = BTreeMap<(usize, &'a str), Vec<f64>>;

fn anchors<'a>(groups: &[Vec<Vote<'a>>]) -> Anchors<'a> {
    let mut anchors = Anchors::new();
    for v in groups.iter().filter(|g| independent(g)).flatten() {
        anchors
            .entry((v.source, &v.event.instrument))
            .or_default()
            .push(v.event.start);
    }
    for times in anchors.values_mut() {
        times.sort_by(f64::total_cmp);
    }
    anchors
}

fn inside_phrase(v: Vote, anchors: &Anchors) -> bool {
    if !v.in_phrase {
        return false;
    }
    let Some(times) = anchors.get(&(v.source, v.event.instrument.as_ref())) else {
        return false;
    };
    // Simultaneous notes at this attack cannot serve as neighbors on either side.
    let lo = times.partition_point(|t| *t < v.event.start - 0.036);
    let hi = times.partition_point(|t| *t <= v.event.start + 0.036);
    lo > 0
        && hi < times.len()
        && v.event.start - times[lo - 1] <= 0.50
        && times[hi] - v.event.start <= 0.50
}

/// Each independent family contributes one estimate of attack, duration and
/// velocity, even when its mix, stems and worker all detected the same note.
fn family_note(group: &[Vote], duration: f64) -> Event {
    let mut note = group[0].event.clone();
    if group.len() == 1 {
        note.end = note.end.min(duration);
        return note;
    }
    let mut families = BTreeMap::<usize, Vec<&Event>>::new();
    for v in group {
        families.entry(v.family()).or_default().push(v.event);
    }
    let estimate = |value: fn(&Event) -> f64| {
        median(
            families
                .values()
                .map(|family| median(family.iter().map(|&n| value(n)).collect()))
                .collect(),
        )
    };
    note.start = estimate(|n| n.start);
    note.end = (note.start + estimate(|n| n.end - n.start)).min(duration);
    note.velocity = estimate(|n| f64::from(n.velocity)).round() as u8;
    note
}

struct Accepted {
    event: Event,
    sources: u8,
}

pub(super) fn fuse(
    mut groups: Vec<Vec<Vote>>,
    strategy: MixStrategy,
    audio: Option<&Recording>,
    contour: Option<&Contour>,
) -> Fused {
    let anchors = anchors(&groups);
    groups.sort_by(|a, b| {
        a[0].event
            .start
            .total_cmp(&b[0].event.start)
            .then(a[0].event.pitch.cmp(&b[0].event.pitch))
    });
    let mut harmonics = audio.map(Harmonics::new);
    let duration = audio.map_or(f64::INFINITY, Recording::duration);
    let mut notes = Vec::<Accepted>::new();
    let mut sounding: [Vec<usize>; 128] = std::array::from_fn(|_| Vec::new());
    for group in groups {
        let mut note = family_note(&group, duration);
        let agreement = independent(&group);
        let voice = contour.is_some_and(|c| c.supports(&note));
        let vocal_lane = group
            .iter()
            .any(|v| instrument(&v.event.instrument) == Some("voice"));
        let in_run = group.iter().any(|v| v.in_phrase);
        let solo_voice = voice && (vocal_lane || in_run);
        let change = group.iter().any(|v| v.changed);
        let attack = !agreement && audio.is_some_and(|a| group.iter().any(|v| a.attack(v.event)));
        let rhythmic = attack || change;
        let audible_attack = rhythmic && (in_run || strategy == MixStrategy::Adaptive);
        if !(agreement || solo_voice || audible_attack) {
            let bridge = group.iter().any(|&v| inside_phrase(v, &anchors));
            let sustained = strategy == MixStrategy::Adaptive
                && group.len() > 1
                && note.end - note.start >= 0.25;
            if !(bridge || sustained) || !harmonics.as_mut().is_some_and(|h| h.supports(&note)) {
                continue;
            }
        }

        let label = voted_label(&group);
        note.instrument = if solo_voice && (vocal_lane || &*label == "unclassified") {
            "voice".into()
        } else if &*label != "unclassified" {
            label
        } else {
            // When instruments disagree, use a unanimous phrase lane if possible.
            // Keeping a known solo instrument also keeps it out of the catch-all chord track.
            let mut lanes = group
                .iter()
                .filter(|v| group.len() == 1 || v.in_phrase)
                .filter_map(|v| instrument(&v.event.instrument));
            match lanes.next() {
                Some(first) if lanes.all(|s| s == first) => first.into(),
                _ if group.len() == 1 => note.instrument.clone(),
                _ => label,
            }
        };
        let sources = group.iter().fold(0u8, |m, v| m | 1 << v.source);
        let active = &mut sounding[note.pitch as usize];
        active.retain(|&idx| notes[idx].event.end > group[0].event.start);
        // Alternate estimates inside a held note should not manufacture another
        // attack. Distinct timbres and individually evidenced reattacks survive.
        if !agreement
            && !rhythmic
            && note.instrument.as_ref() != "unclassified"
            && let Some(idx) = active.iter().copied().rev().find(|&i| {
                let old = &notes[i];
                old.sources & sources == 0
                    && old.event.instrument == note.instrument
                    && old.event.start <= note.start
                    && old.event.end >= note.start + 0.75 * (note.end - note.start)
            })
        {
            notes[idx].sources |= sources;
            notes[idx].event.end = notes[idx].event.end.max(note.end);
        } else {
            active.push(notes.len());
            notes.push(Accepted {
                event: note,
                sources,
            });
        }
    }
    let matched = notes.iter().filter(|n| n.sources.count_ones() > 1).count();
    Fused {
        notes: notes.into_iter().map(|n| n.event).collect(),
        matched,
    }
}

/// Fill gaps in the primary kit only when two other detector families and a
/// recorded transient agree. Never quantize, move or discard a primary hit.
pub(super) fn drums(
    primary: (usize, &Events),
    selected: &[(usize, &Events)],
    audio: &Recording,
) -> Vec<Event> {
    let family = |source: usize| source.min(2); // both Tsumugi passes and the worker can share ADToF
    let articulation = |pitch: u8| match pitch {
        35 => 36,
        40 => 38,
        _ => pitch,
    };
    let mut result = primary.1.drums.clone();
    let mut times: BTreeMap<u8, Vec<f64>> = BTreeMap::new();
    for e in &result {
        times
            .entry(articulation(e.pitch))
            .or_default()
            .push(e.start);
    }
    let mut lanes = BTreeMap::<u8, Vec<Vote>>::new();
    for &(source, events) in selected {
        if family(source) == family(primary.0) {
            continue;
        }
        for event in &events.drums {
            let pitch = articulation(event.pitch);
            if !(35..=81).contains(&pitch) {
                continue;
            }
            lanes.entry(pitch).or_default().push(Vote {
                source,
                event,
                changed: false,
                in_phrase: false,
            });
        }
    }
    for (pitch, votes) in lanes {
        let played = times.get(&pitch).map_or(&[][..], Vec::as_slice);
        let mut last_added = f64::NEG_INFINITY;
        for group in clusters(votes, 0.030) {
            if group
                .iter()
                .all(|v| family(v.source) == family(group[0].source))
            {
                continue;
            }
            let event = family_note(&group, audio.duration());
            let near = played.partition_point(|t| *t < event.start - 0.050);
            if played.get(near).is_some_and(|t| *t <= event.start + 0.050)
                || event.start - last_added <= 0.035
                || event.end <= event.start
                || !audio.drum_attack(pitch, event.start)
            {
                continue;
            }
            last_added = event.start;
            result.push(event);
        }
    }
    result.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    result
}
