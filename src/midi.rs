//! Load companion MIDI files and convert their tick-based events to song time.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

use midly::{Format, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

/// MIDI channel 10, using zero-based channel indices.
pub const DRUM_CHANNEL: u8 = 9;

/// Resolution of the beat-tracked clock used by offline processing.
pub const MERGED_PPQ: u16 = 1_920;
const MIN_TRACKED_BPM: f64 = 105.0;
pub const SONGFORMER_TRACK_NAME: &[u8] = b"Oscili SongFormer segments";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    On,
    Off,
}

#[derive(Clone, Copy, Debug)]
pub struct TimedNote {
    pub seconds: f64,
    /// Song time one visual beat before this note.
    pub approach_seconds: f64,
    pub track: usize,
    pub channel: u8,
    pub key: u8,
    pub velocity: u8,
    pub kind: NoteKind,
}

#[derive(Debug, Default, Clone)]
pub struct MidiSequence {
    pub notes: Vec<TimedNote>,
    pub loudest: Vec<LoudestTracks>,
    pub stages: Vec<SongStage>,
    pub pitch_ranges: RegionPitchRanges,
    pub drum_velocity_ranks: DrumVelocityRanks,
    /// First explicit MIDI tempo, in BPM; absent when the file has no tempo event.
    pub bpm: Option<f64>,
    pub tempos: BeatTimeline,
}

/// Immutable song timing shared by playback and effects that outlive the song entity.
/// Parsing builds this before sharing it; effect clones retain only an Arc.
#[derive(Debug, Clone, Default)]
pub struct BeatTimeline(Arc<Vec<SongTempo>>);

impl BeatTimeline {
    pub fn bpm_at_seconds(&self, seconds: f64) -> f64 {
        let index = self
            .0
            .partition_point(|p| p.seconds <= seconds)
            .saturating_sub(1);
        self.0.get(index).map_or(120.0, |p| p.bpm)
    }

    pub fn beats_at_seconds(&self, seconds: f64) -> f64 {
        let index = self
            .0
            .partition_point(|p| p.seconds <= seconds)
            .saturating_sub(1);
        self.0.get(index).map_or(seconds * 2.0, |p| {
            p.beat + (seconds - p.seconds) * p.bpm / 60.0
        })
    }

    pub fn seconds_at_beat(&self, beat: f64) -> f64 {
        let index = self.0.partition_point(|p| p.beat <= beat).saturating_sub(1);
        self.0
            .get(index)
            .map_or(beat * 0.5, |p| p.seconds + (beat - p.beat) * 60.0 / p.bpm)
    }

    pub fn elapsed_beats(&self, start: f64, now: f64) -> f64 {
        self.beats_at_seconds(now) - self.beats_at_seconds(start)
    }

    pub fn seconds_for_beats(&self, start: f64, beats: f64) -> f64 {
        self.seconds_at_beat(self.beats_at_seconds(start) + beats) - start
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SongTempo {
    pub seconds: f64,
    pub bpm: f64,
    beat: f64,
}

/// The serialized tempo clock, shared by merging and native loudness analysis.
/// All conversions use the rounded MIDI tempos, avoiding a second drifting clock.
#[derive(Debug)]
pub struct MergedTempoMap(Vec<MergedTempoPoint>);

#[derive(Debug)]
struct MergedTempoPoint {
    tick: u64,
    seconds: f64,
    micros: u32,
}

impl MergedTempoMap {
    pub fn from_beats(beats: &[f64]) -> Result<Self, String> {
        if beats.len() < 2 || beats.iter().any(|t| !t.is_finite() || *t < 0.0) {
            return Err("Beat This! must return at least two finite, nonnegative beats".into());
        }
        let max_micros = tempo_micros(MIN_TRACKED_BPM)?;
        for pair in beats.windows(2) {
            if pair[1] <= pair[0] || pair[1] - pair[0] > 60.0 / MIN_TRACKED_BPM + 1e-9 {
                return Err(format!(
                    "Beat This! beats must increase and respect the {MIN_TRACKED_BPM} BPM minimum"
                ));
            }
        }
        let first_duration = beats[1] - beats[0];
        let opening_beats = (beats[0] / first_duration).ceil();
        if opening_beats >= (u64::MAX / u64::from(MERGED_PPQ)) as f64 {
            return Err("Beat grid exceeds MIDI clock range".into());
        }
        let opening_duration = if opening_beats > 0.0 {
            beats[0] / opening_beats
        } else {
            first_duration
        };
        tempo_micros(60.0 / opening_duration)?;
        // The shortened opening interval places the first detection on an
        // integer quarter note without shifting any audio. Round upwards here
        // so the final opening beat can correct the tiny accumulated error.
        let micros = (opening_duration * 1_000_000.0)
            .ceil()
            .min(f64::from(max_micros)) as u32;
        let mut map = Self(vec![MergedTempoPoint {
            tick: 0,
            seconds: 0.0,
            micros,
        }]);
        let first_tick = opening_beats as u64 * u64::from(MERGED_PPQ);
        if opening_beats > 1.0 {
            let tick = first_tick - u64::from(MERGED_PPQ);
            let seconds = map.seconds_at_beat(opening_beats - 1.0);
            let micros = tempo_micros(60.0 / (beats[0] - seconds))?.min(max_micros);
            if micros != map.0[0].micros {
                map.0.push(MergedTempoPoint {
                    tick,
                    seconds,
                    micros,
                });
            }
        }
        // Every detected beat is now an integer quarter note, one PPQ apart.
        for (index, pair) in beats.windows(2).enumerate() {
            let tick = first_tick
                .checked_add(
                    (index as u64)
                        .checked_mul(u64::from(MERGED_PPQ))
                        .ok_or("Beat grid exceeds MIDI clock range")?,
                )
                .ok_or("Beat grid exceeds MIDI clock range")?;
            let seconds = map.seconds_at_beat(tick as f64 / f64::from(MERGED_PPQ));
            // Compensate integer-microsecond rounding at every beat, so drift
            // cannot accumulate over a long recording.
            let micros = tempo_micros(60.0 / (pair[1] - seconds))?.min(max_micros);
            if tick == 0 {
                map.0[0].micros = micros;
            } else if micros != map.0.last().expect("opening tempo").micros {
                map.0.push(MergedTempoPoint {
                    tick,
                    seconds,
                    micros,
                });
            }
        }
        Ok(map)
    }

    #[cfg(test)]
    pub fn constant(bpm: f64) -> Result<Self, String> {
        Ok(Self(vec![MergedTempoPoint {
            tick: 0,
            seconds: 0.0,
            micros: tempo_micros(bpm)?,
        }]))
    }

    fn tick_at_seconds(&self, seconds: f64) -> u64 {
        let index = self
            .0
            .partition_point(|p| p.seconds <= seconds)
            .saturating_sub(1);
        let p = &self.0[index];
        (p.tick as f64
            + (seconds - p.seconds) * 1_000_000.0 * f64::from(MERGED_PPQ) / f64::from(p.micros))
        .round() as u64
    }

    pub fn seconds_at_beat(&self, beat: f64) -> f64 {
        let tick = beat * f64::from(MERGED_PPQ);
        let index = self
            .0
            .partition_point(|p| p.tick as f64 <= tick)
            .saturating_sub(1);
        let p = &self.0[index];
        p.seconds
            + (tick - p.tick as f64) * f64::from(p.micros) / (1_000_000.0 * f64::from(MERGED_PPQ))
    }
}

/// Simultaneous `loudest` markers replace the selected tracks until the next change.
#[derive(Debug, Clone)]
pub struct LoudestTracks {
    pub seconds: f64,
    pub tracks: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SongStage {
    pub seconds: f64,
    pub label: String,
}

/// Cached pitch quantiles for each SongFormer interval on the original audio clock.
#[derive(Debug, Default, Clone)]
pub struct RegionPitchRanges(Vec<PitchRegion>);

/// Whole-song expansion ranks per drum pitch, initialized on the loading task.
#[derive(Debug, Default, Clone)]
pub struct DrumVelocityRanks(Option<BTreeMap<u8, [f32; 128]>>);

/// Map average occurrence ranks onto 0–1, sharing one result for tied values.
/// Empty and constant distributions let callers choose their own fallback.
fn quantile_lookup(counts: &[usize; 128]) -> Option<[f32; 128]> {
    let mut below = 0;
    let mut ranks = Vec::new();
    for (value, &count) in counts.iter().enumerate() {
        if count > 0 {
            ranks.push((value, below as f64 + count as f64 * 0.5));
            below += count;
        }
    }
    let &(low, first) = ranks.first()?;
    let &(high, last) = ranks.last()?;
    if low == high {
        return None;
    }
    let mut table = [0.0; 128];
    table[high..].fill(1.0);
    // Interpolate missing values while preserving monotonicity and endpoint clamps.
    for pair in ranks.windows(2) {
        let (start, start_rank) = pair[0];
        let (end, end_rank) = pair[1];
        for (value, result) in table.iter_mut().enumerate().take(end + 1).skip(start) {
            let blend = (value - start) as f64 / (end - start) as f64;
            let rank = start_rank + (end_rank - start_rank) * blend;
            *result = ((rank - first) / (last - first)) as f32;
        }
    }
    Some(table)
}

impl DrumVelocityRanks {
    fn new(notes: &[TimedNote]) -> Self {
        let mut histograms = BTreeMap::<u8, [usize; 128]>::new();
        for note in notes.iter().filter(|note| {
            note.channel == DRUM_CHANNEL
                && note.kind == NoteKind::On
                && note.velocity > 0
                && note.seconds.is_finite()
        }) {
            histograms.entry(note.key).or_insert([0; 128])[usize::from(note.velocity.min(127))] +=
                1;
        }
        let profiles = histograms
            .into_iter()
            .map(|(key, counts)| (key, quantile_lookup(&counts).unwrap_or([0.5; 128])))
            .collect();
        Self(Some(profiles))
    }

    fn blend(&self, key: u8, velocity: u8) -> Option<f32> {
        self.0
            .as_ref()?
            .get(&key)
            .map(|table| table[usize::from(velocity.min(127))])
    }
}

#[derive(Debug, Clone)]
struct PitchRegion {
    seconds: f64,
    quantiles: Option<[f32; 128]>,
}

impl RegionPitchRanges {
    fn new(notes: &[TimedNote], stages: &[SongStage]) -> Self {
        let mut starts = vec![0.0];
        starts.extend(
            stages
                .iter()
                .map(|stage| stage.seconds)
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0),
        );
        starts.sort_by(f64::total_cmp);
        starts.dedup();
        let mut histograms = vec![[0usize; 128]; starts.len()];
        for note in notes.iter().filter(|note| {
            note.kind == NoteKind::On && note.velocity > 0 && note.seconds.is_finite()
        }) {
            // Resolve by onset, independently of track order or visual preroll.
            let index = starts
                .partition_point(|&seconds| seconds <= note.seconds)
                .saturating_sub(1);
            histograms[index][usize::from(note.key.min(127))] += 1;
        }
        Self(
            starts
                .into_iter()
                .zip(histograms)
                .map(|(seconds, counts)| PitchRegion {
                    seconds,
                    quantiles: quantile_lookup(&counts),
                })
                .collect(),
        )
    }

    fn blend_option_at(&self, seconds: f64, key: u8) -> Option<f32> {
        let index = self
            .0
            .partition_point(|region| region.seconds <= seconds)
            .saturating_sub(1);
        let table = self.0.get(index)?.quantiles.as_ref()?;
        Some(table[usize::from(key.min(127))])
    }
}

pub struct CompanionMidi {
    pub path: PathBuf,
    pub sequence: MidiSequence,
}

pub type MidiLoadResult = Result<Option<CompanionMidi>, String>;

/// SongFormer boundaries in original audio seconds, independent of MIDI tempo.
#[derive(Debug, serde::Deserialize)]
pub struct SongSection {
    pub start: f64,
    pub end: f64,
    pub label: String,
}

/// A change in the loudest pair, indexed by source stem rather than MIDI track.
#[derive(Debug, PartialEq)]
pub struct LoudestMoment {
    pub beat: f64,
    pub stems: [usize; 2],
}

#[derive(Clone, Copy)]
pub enum StemRouting {
    Preserve,
    Piano,
    Drums,
    ElectricGuitar,
    VocalHarmony,
    SynthBass,
    SynthLead,
}

impl StemRouting {
    fn fixed_instrument(self) -> Option<(u8, &'static [u8])> {
        // General MIDI program numbers are zero-based in the file.
        match self {
            Self::ElectricGuitar => Some((27, b"Electric Guitar (clean)")),
            Self::VocalHarmony => Some((52, b"Vocal Harmony")),
            Self::SynthBass => Some((38, b"Synth Bass 1")),
            Self::SynthLead => Some((80, b"Lead 1 (square)")),
            _ => None,
        }
    }

    fn track_name(self) -> Option<&'static [u8]> {
        match self {
            Self::Piano => Some(b"Piano"),
            Self::Drums => Some(b"Drums"),
            _ => self.fixed_instrument().map(|(_, name)| name),
        }
    }
}

pub struct Transcription<'a> {
    pub bytes: &'a [u8],
    pub routing: StemRouting,
}

/// Combine independently transcribed stems without letting their tempo maps interfere.
pub fn merge_transcriptions(
    transcriptions: &[Transcription<'_>],
    sections: &[SongSection],
    tempo: &MergedTempoMap,
    loudest: &[LoudestMoment],
) -> Result<Vec<u8>, String> {
    // Convert original seconds through the full detected tempo map.
    let loudest_ticks = loudest_marker_ticks(loudest, transcriptions.len(), MERGED_PPQ)?;
    let mut tracks = vec![Vec::new()];
    let mut time_signatures = Vec::new();
    let mut used_channels = [false; 16];
    used_channels[usize::from(DRUM_CHANNEL)] = true;
    for (stem, Transcription { bytes, routing }) in transcriptions.iter().enumerate() {
        let smf = Smf::parse(bytes).map_err(|error| error.to_string())?;
        let fixed_channel = routing
            .fixed_instrument()
            .map(|_| allocate_channel(&mut used_channels, 0))
            .transpose()?;
        let mut stem_tracks = Vec::new();
        // Program changes, controllers and overlapping notes from independent
        // stems must not interfere on the same melodic channel.
        let mut channel_map = [None; 16];
        let mut events = Vec::new();
        for (index, track) in smf.tracks.iter().enumerate() {
            collect_track(index, track, &mut events)?;
        }
        events.sort_by_key(|event| event.tick);
        let shared_map = TempoMap::new(&events, smf.header.timing)?;
        let mut offset = 0.0;
        for track in smf.tracks {
            let sequential_map;
            let map = if smf.header.format == Format::Sequential {
                let mut events = Vec::new();
                collect_track(0, &track, &mut events)?;
                sequential_map = TempoMap::new(&events, smf.header.timing)?;
                &sequential_map
            } else {
                &shared_map
            };
            let mut merged_track = Vec::with_capacity(track.len());
            let mut source_tick = 0u64;
            let mut previous_tick = 0u64;
            for event in track {
                source_tick += u64::from(event.delta.as_int());
                let mut kind = event.kind;
                if matches!(kind, TrackEventKind::Meta(MetaMessage::Tempo(_))) {
                    continue;
                }
                let tick = tempo.tick_at_seconds(offset + map.seconds_at(source_tick as f64));
                if let TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, c, b)) = kind {
                    time_signatures.push((tick, [n, d, c, b]));
                    continue;
                }
                if let TrackEventKind::Midi { channel, .. } = &mut kind {
                    if matches!(routing, StemRouting::Drums) {
                        *channel = DRUM_CHANNEL.into();
                    } else if let Some(target) = fixed_channel {
                        *channel = target.into();
                    } else {
                        let source = usize::from(channel.as_int());
                        let target = match channel_map[source] {
                            Some(target) => target,
                            None => {
                                let target = allocate_channel(&mut used_channels, source)?;
                                channel_map[source] = Some(target);
                                target
                            }
                        };
                        *channel = target.into();
                    }
                }
                let delta = u32::try_from(tick - previous_tick)
                    .ok()
                    .and_then(midly::num::u28::try_from)
                    .ok_or("Merged MIDI event gap exceeds the MIDI delta limit")?;
                merged_track.push(TrackEvent { delta, kind });
                previous_tick = tick;
            }
            if smf.header.format == Format::Sequential {
                offset += map.seconds_at(source_tick as f64);
            }
            stem_tracks.push(merged_track);
        }
        if let Some(name) = routing.track_name() {
            let instrument =
                fixed_channel.zip(routing.fixed_instrument().map(|(program, _)| program));
            stem_tracks = vec![combine_stem_tracks(stem_tracks, name, instrument)?];
        }
        if !loudest_ticks[stem].is_empty() {
            if stem_tracks.is_empty() {
                stem_tracks.push(Vec::new());
            }
            // Process routings have one consolidated track. The generic Preserve
            // mode may retain metadata tracks before its first musical track.
            let representative = stem_tracks
                .iter()
                .position(|track| {
                    track.iter().any(|event| {
                        matches!(event.kind,
                    TrackEventKind::Midi { message: MidiMessage::NoteOn { vel, .. }, .. }
                        if vel.as_int() > 0)
                    })
                })
                .unwrap_or(0);
            insert_loudest_markers(&mut stem_tracks[representative], &loudest_ticks[stem])?;
        }
        tracks.extend(stem_tracks);
    }
    if !sections.is_empty() {
        let mut markers = vec![TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::TrackName(SONGFORMER_TRACK_NAME)),
        }];
        let mut previous_end = 0.0;
        let mut previous_tick = 0u64;
        for section in sections {
            if !section.start.is_finite()
                || !section.end.is_finite()
                || section.start < previous_end
                || section.end <= section.start
                || section.label.trim().is_empty()
            {
                return Err(format!("Invalid SongFormer section: {section:?}"));
            }
            let tick = tempo.tick_at_seconds(section.start);
            let delta = u32::try_from(tick - previous_tick)
                .ok()
                .and_then(midly::num::u28::try_from)
                .ok_or("Song section gap exceeds the MIDI delta limit")?;
            markers.push(TrackEvent {
                delta,
                kind: TrackEventKind::Meta(MetaMessage::Marker(section.label.as_bytes())),
            });
            previous_tick = tick;
            previous_end = section.end;
        }
        markers.push(TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });
        tracks.push(markers);
    }
    tracks[0] = conductor_track(tempo, time_signatures)?;
    let merged = Smf {
        header: midly::Header::new(Format::Parallel, Timing::Metrical(MERGED_PPQ.into())),
        tracks,
    };
    let mut bytes = Vec::new();
    merged
        .write_std(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// Use the same rounded tempo for audio analysis and MIDI serialization.
pub fn tempo_micros(bpm: f64) -> Result<u32, String> {
    let micros = 60_000_000.0 / bpm;
    if !bpm.is_finite() || bpm <= 0.0 || !(1.0..=16_777_215.0).contains(&micros) {
        return Err("Song BPM cannot be represented by a MIDI tempo event".into());
    }
    Ok(micros.round() as u32)
}

fn loudest_marker_ticks(
    moments: &[LoudestMoment],
    stem_count: usize,
    ppq: u16,
) -> Result<Vec<Vec<u64>>, String> {
    let mut ticks = vec![Vec::new(); stem_count];
    let mut previous_beat = None;
    let mut previous_pair = None;
    for moment in moments {
        let mut pair = moment.stems;
        pair.sort_unstable();
        let tick = moment.beat * f64::from(ppq);
        if !moment.beat.is_finite()
            || moment.beat < 0.0
            || tick >= u64::MAX as f64
            || previous_beat.is_none() && moment.beat != 0.0
            || previous_beat.is_some_and(|previous| moment.beat <= previous)
            || pair[0] == pair[1]
            || pair[1] >= stem_count
        {
            return Err(format!("Invalid stem loudness interval: {moment:?}"));
        }
        if previous_pair != Some(pair) {
            for stem in pair {
                ticks[stem].push(tick.round() as u64);
            }
        }
        previous_beat = Some(moment.beat);
        previous_pair = Some(pair);
    }
    Ok(ticks)
}

fn insert_loudest_markers(track: &mut Vec<TrackEvent<'_>>, ticks: &[u64]) -> Result<(), String> {
    let mut events = Vec::with_capacity(track.len() + ticks.len() + 1);
    let mut end_tick = 0;
    for event in track.iter() {
        end_tick += u64::from(event.delta.as_int());
        if !matches!(event.kind, TrackEventKind::Meta(MetaMessage::EndOfTrack)) {
            events.push((end_tick, event.kind));
        }
    }
    for &tick in ticks {
        events.push((tick, TrackEventKind::Meta(MetaMessage::Marker(b"loudest"))));
        end_tick = end_tick.max(tick);
    }
    events.sort_by_key(|(tick, _)| *tick);
    events.push((end_tick, TrackEventKind::Meta(MetaMessage::EndOfTrack)));
    let mut previous_tick = 0;
    let mut merged = Vec::with_capacity(events.len());
    for (tick, kind) in events {
        let delta = u32::try_from(tick - previous_tick)
            .ok()
            .and_then(midly::num::u28::try_from)
            .ok_or("Stem loudness marker gap exceeds the MIDI delta limit")?;
        merged.push(TrackEvent { delta, kind });
        previous_tick = tick;
    }
    *track = merged;
    Ok(())
}

/// Format 1 stores the global tempo and meter map in its first track.
fn conductor_track(
    tempo: &MergedTempoMap,
    mut signatures: Vec<(u64, [u8; 4])>,
) -> Result<Vec<TrackEvent<'static>>, String> {
    signatures.sort_by_key(|(tick, _)| *tick);
    if signatures.first().is_none_or(|(tick, _)| *tick > 0) {
        signatures.insert(0, (0, [4, 2, 24, 8]));
    }
    let mut events: Vec<_> = tempo
        .0
        .iter()
        .map(|p| {
            (
                p.tick,
                TrackEventKind::Meta(MetaMessage::Tempo(p.micros.into())),
            )
        })
        .collect();
    let mut previous_signature = None;
    let mut previous_source_tick = None;
    for (tick, signature) in signatures {
        if previous_source_tick == Some(tick) && previous_signature != Some(signature) {
            return Err(format!(
                "Conflicting stem time signatures at merged MIDI tick {tick}"
            ));
        }
        previous_source_tick = Some(tick);
        if previous_signature == Some(signature) {
            continue;
        }
        let [n, d, c, b] = signature;
        events.push((
            tick,
            TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, c, b)),
        ));
        previous_signature = Some(signature);
    }
    events.sort_by_key(|(tick, _)| *tick);
    let mut previous_tick = 0;
    let mut track = Vec::with_capacity(events.len() + 1);
    for (tick, kind) in events {
        let delta = u32::try_from(tick - previous_tick)
            .ok()
            .and_then(midly::num::u28::try_from)
            .ok_or("Merged MIDI conductor gap exceeds the MIDI delta limit")?;
        track.push(TrackEvent { delta, kind });
        previous_tick = tick;
    }
    track.push(TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    Ok(track)
}

fn allocate_channel(used: &mut [bool; 16], preferred: usize) -> Result<u8, String> {
    let target = if !used[preferred] {
        preferred
    } else {
        used.iter()
            .position(|used| !used)
            .ok_or("Merged MIDI exceeds the 15 available melodic channels")?
    };
    used[target] = true;
    Ok(target as u8)
}

/// Collapse a stem after its tracks have been converted to the shared MIDI clock.
fn combine_stem_tracks<'a>(
    tracks: Vec<Vec<TrackEvent<'a>>>,
    name: &'static [u8],
    instrument: Option<(u8, u8)>,
) -> Result<Vec<TrackEvent<'a>>, String> {
    let mut events = Vec::new();
    let mut end_tick = 0;
    for track in tracks {
        let mut tick = 0;
        for event in track {
            tick += u64::from(event.delta.as_int());
            if matches!(
                event.kind,
                TrackEventKind::Meta(MetaMessage::EndOfTrack | MetaMessage::TrackName(_))
            ) {
                continue;
            }
            // Fixed instruments replace source program/bank selections and
            // instrument names; piano and drums retain their source settings.
            if instrument.is_some()
                && (matches!(
                    event.kind,
                    TrackEventKind::Meta(MetaMessage::InstrumentName(_))
                        | TrackEventKind::Midi {
                            message: MidiMessage::ProgramChange { .. },
                            ..
                        }
                ) || matches!(event.kind,
                    TrackEventKind::Midi { message: MidiMessage::Controller { controller, .. }, .. }
                        if matches!(controller.as_int(), 0 | 32)))
            {
                continue;
            }
            events.push((tick, event.kind));
        }
        end_tick = end_tick.max(tick);
    }
    events.sort_by_key(|(tick, _)| *tick);
    let mut merged = vec![TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Meta(MetaMessage::TrackName(name)),
    }];
    if let Some((channel, program)) = instrument {
        for message in [
            MidiMessage::Controller {
                controller: 0.into(),
                value: 0.into(),
            },
            MidiMessage::Controller {
                controller: 32.into(),
                value: 0.into(),
            },
            MidiMessage::ProgramChange {
                program: program.into(),
            },
        ] {
            merged.push(TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Midi {
                    channel: channel.into(),
                    message,
                },
            });
        }
    }
    events.push((end_tick, TrackEventKind::Meta(MetaMessage::EndOfTrack)));
    let mut previous_tick = 0;
    for (tick, kind) in events {
        let delta = u32::try_from(tick - previous_tick)
            .ok()
            .and_then(midly::num::u28::try_from)
            .ok_or("Merged stem MIDI event gap exceeds the MIDI delta limit")?;
        merged.push(TrackEvent { delta, kind });
        previous_tick = tick;
    }
    Ok(merged)
}

pub fn load_companion(song: &Path) -> MidiLoadResult {
    for extension in ["mid", "midi", "MID", "MIDI"] {
        let path = song.with_extension(extension);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let sequence =
            MidiSequence::parse(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
        return Ok(Some(CompanionMidi { path, sequence }));
    }
    Ok(None)
}

#[derive(Clone)]
enum TickEventKind {
    Tempo(u32),
    Loudest,
    Stage(String),
    Note {
        channel: u8,
        key: u8,
        velocity: u8,
        kind: NoteKind,
    },
}

struct TickEvent {
    tick: u64,
    track: usize,
    kind: TickEventKind,
}

impl MidiSequence {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let smf = Smf::parse(bytes).map_err(|error| error.to_string())?;
        // Reject zero divisions before calculating durations.
        seconds_per_tick(smf.header.timing, 500_000)?;
        let mut sequence = Self::default();

        if smf.header.format == Format::Sequential {
            let mut offset = 0.0;
            for (index, track) in smf.tracks.iter().enumerate() {
                let mut events = Vec::new();
                let end = collect_track(index, track, &mut events)?;
                offset += sequence.append_events(events, end, smf.header.timing, offset)?;
            }
        } else {
            let mut events = Vec::new();
            let mut end = 0;
            for (index, track) in smf.tracks.iter().enumerate() {
                end = end.max(collect_track(index, track, &mut events)?);
            }
            // Stable sorting preserves event order within a track and deterministic track order.
            events.sort_by_key(|event| event.tick);
            sequence.append_events(events, end, smf.header.timing, 0.0)?;
        }
        for index in 0..sequence.notes.len() {
            let seconds = sequence.notes[index].seconds;
            sequence.notes[index].approach_seconds =
                sequence.seconds_at_beat(sequence.beats_at_seconds(seconds) - 1.0);
        }
        sequence.ensure_pitch_ranges();
        sequence.ensure_drum_velocity_ranks();
        Ok(sequence)
    }

    /// Parsing performs this scan on the loading task. Constructed sequences can
    /// initialize the same cache before playback without changing source events.
    pub(crate) fn ensure_pitch_ranges(&mut self) {
        if self.pitch_ranges.0.is_empty() {
            self.pitch_ranges = RegionPitchRanges::new(&self.notes, &self.stages);
        }
    }

    pub(crate) fn ensure_drum_velocity_ranks(&mut self) {
        if self.drum_velocity_ranks.0.is_none() {
            self.drum_velocity_ranks = DrumVelocityRanks::new(&self.notes);
        }
    }

    pub fn drum_expansion_blend(&self, key: u8, velocity: u8) -> Option<f32> {
        self.drum_velocity_ranks.blend(key, velocity)
    }

    #[cfg(test)]
    pub fn pitch_blend_at(&self, seconds: f64, key: u8) -> f32 {
        self.pitch_blend_option_at(seconds, key).unwrap_or(0.5)
    }

    pub fn pitch_blend_option_at(&self, seconds: f64, key: u8) -> Option<f32> {
        self.pitch_ranges.blend_option_at(seconds, key)
    }

    /// Adjust visual lead times without changing decoded note timestamps.
    #[cfg(test)]
    pub fn set_visual_bpm(&mut self, bpm: f64) {
        if bpm.is_finite() && bpm > 0.0 {
            for note in &mut self.notes {
                note.approach_seconds = note.seconds - 60.0 / bpm;
            }
        }
    }

    pub fn bpm_at_seconds(&self, seconds: f64) -> f64 {
        self.tempos.bpm_at_seconds(seconds)
    }

    pub fn beats_at_seconds(&self, seconds: f64) -> f64 {
        self.tempos.beats_at_seconds(seconds)
    }

    pub fn seconds_at_beat(&self, beat: f64) -> f64 {
        self.tempos.seconds_at_beat(beat)
    }

    fn push_tempo(&mut self, seconds: f64, bpm: f64) {
        let beat = self.beats_at_seconds(seconds);
        let tempos = Arc::make_mut(&mut self.tempos.0);
        if tempos.last().is_some_and(|p| p.seconds == seconds) {
            tempos.pop();
        }
        tempos.push(SongTempo { seconds, bpm, beat });
    }

    #[cfg(test)]
    pub(crate) fn with_test_tempos(changes: &[(f64, f64)]) -> Self {
        let mut sequence = Self::default();
        for &(seconds, bpm) in changes {
            sequence.push_tempo(seconds, bpm);
        }
        sequence
    }

    pub fn preroll_seconds(&self) -> f64 {
        self.notes
            .iter()
            .filter(|note| note.kind == NoteKind::On)
            .map(|note| -note.approach_seconds)
            .fold(0.0, f64::max)
    }

    /// Resolve against the note's own onset, including markers at that instant.
    /// This also handles notes caught up after a slow render frame correctly.
    pub fn is_loudest_at(&self, track: usize, seconds: f64) -> bool {
        let end = self
            .loudest
            .partition_point(|change| change.seconds <= seconds);
        end.checked_sub(1)
            .is_some_and(|index| self.loudest[index].tracks.contains(&track))
    }

    fn append_events(
        &mut self,
        events: Vec<TickEvent>,
        end: u64,
        timing: Timing,
        offset: f64,
    ) -> Result<f64, String> {
        let map = TempoMap::new(&events, timing)?;
        self.push_tempo(offset, 120.0);
        for event in events {
            if let TickEventKind::Stage(ref label) = event.kind {
                self.stages.push(SongStage {
                    seconds: offset + map.seconds_at(event.tick as f64),
                    label: label.clone(),
                });
            }
            if let TickEventKind::Tempo(tempo) = event.kind {
                if tempo == 0 {
                    return Err("MIDI tempo must be greater than zero".into());
                }
                self.bpm.get_or_insert(60_000_000.0 / f64::from(tempo));
                self.push_tempo(
                    offset + map.seconds_at(event.tick as f64),
                    60_000_000.0 / f64::from(tempo),
                );
            }
            if let TickEventKind::Loudest = event.kind {
                let seconds = offset + map.seconds_at(event.tick as f64);
                if let Some(change) = self.loudest.last_mut()
                    && change.seconds == seconds
                {
                    if !change.tracks.contains(&event.track) {
                        change.tracks.push(event.track);
                    }
                } else {
                    self.loudest.push(LoudestTracks {
                        seconds,
                        tracks: vec![event.track],
                    });
                }
            }
            if let TickEventKind::Note {
                channel,
                key,
                velocity,
                kind,
            } = event.kind
            {
                let seconds = offset + map.seconds_at(event.tick as f64);
                self.notes.push(TimedNote {
                    seconds,
                    // Updated from MIDI tempo after all tracks have been decoded.
                    approach_seconds: seconds - 0.5,
                    track: event.track,
                    channel,
                    key,
                    velocity,
                    kind,
                });
            }
        }
        Ok(map.seconds_at(end as f64))
    }
}

struct TempoPoint {
    tick: u64,
    seconds: f64,
    seconds_per_tick: f64,
}

struct TempoMap(Vec<TempoPoint>);

impl TempoMap {
    fn new(events: &[TickEvent], timing: Timing) -> Result<Self, String> {
        let mut points = vec![TempoPoint {
            tick: 0,
            seconds: 0.0,
            seconds_per_tick: seconds_per_tick(timing, 500_000)?,
        }];
        if matches!(timing, Timing::Metrical(_)) {
            for event in events {
                if let TickEventKind::Tempo(tempo) = event.kind {
                    if tempo == 0 {
                        return Err("MIDI tempo must be greater than zero".into());
                    }
                    let previous = points.last_mut().expect("default tempo point");
                    let seconds = previous.seconds
                        + (event.tick - previous.tick) as f64 * previous.seconds_per_tick;
                    let rate = seconds_per_tick(timing, tempo)?;
                    if previous.tick == event.tick {
                        previous.seconds_per_tick = rate;
                    } else {
                        points.push(TempoPoint {
                            tick: event.tick,
                            seconds,
                            seconds_per_tick: rate,
                        });
                    }
                }
            }
        }
        Ok(Self(points))
    }

    fn seconds_at(&self, tick: f64) -> f64 {
        let index = self
            .0
            .partition_point(|point| point.tick as f64 <= tick)
            .saturating_sub(1);
        let point = &self.0[index];
        // Extend the effective opening tempo backwards to provide a full beat of pre-roll.
        point.seconds + (tick - point.tick as f64) * point.seconds_per_tick
    }
}

fn collect_track(
    track: usize,
    events: &[TrackEvent<'_>],
    output: &mut Vec<TickEvent>,
) -> Result<u64, String> {
    let songformer = events.iter().any(|event| {
        matches!(event.kind,
        TrackEventKind::Meta(MetaMessage::TrackName(name)) if name == SONGFORMER_TRACK_NAME)
    });
    let mut tick = 0u64;
    for event in events {
        tick = tick
            .checked_add(u64::from(event.delta.as_int()))
            .ok_or("MIDI tick position overflowed")?;
        let kind = match event.kind {
            TrackEventKind::Meta(MetaMessage::Tempo(tempo)) => TickEventKind::Tempo(tempo.as_int()),
            TrackEventKind::Meta(MetaMessage::Marker(label)) if songformer => {
                TickEventKind::Stage(String::from_utf8_lossy(label).into_owned())
            }
            TrackEventKind::Meta(MetaMessage::Marker(b"loudest")) => TickEventKind::Loudest,
            TrackEventKind::Midi { channel, message } => {
                let (key, velocity, kind) = match message {
                    MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                        (key, vel, NoteKind::On)
                    }
                    MidiMessage::NoteOn { key, vel } | MidiMessage::NoteOff { key, vel } => {
                        (key, vel, NoteKind::Off)
                    }
                    _ => continue,
                };
                TickEventKind::Note {
                    channel: channel.as_int(),
                    key: key.as_int(),
                    velocity: velocity.as_int(),
                    kind,
                }
            }
            _ => continue,
        };
        output.push(TickEvent { tick, track, kind });
    }
    Ok(tick)
}

fn seconds_per_tick(timing: Timing, tempo: u32) -> Result<f64, String> {
    match timing {
        Timing::Metrical(division) if division.as_int() > 0 => {
            Ok(f64::from(tempo) / (1_000_000.0 * f64::from(division.as_int())))
        }
        Timing::Timecode(fps, subframe) if subframe > 0 => {
            let frames_per_second = match fps {
                midly::Fps::Fps24 => 24.0,
                midly::Fps::Fps25 => 25.0,
                midly::Fps::Fps29 => 30_000.0 / 1001.0,
                midly::Fps::Fps30 => 30.0,
            };
            Ok(1.0 / (frames_per_second * f64::from(subframe)))
        }
        _ => Err("MIDI timing division must be greater than zero".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_tempo_map_keeps_beats_and_original_event_seconds() {
        let beats = [0.2, 0.7, 1.0, 1.55, 2.0];
        let clock = MergedTempoMap::from_beats(&beats).unwrap();
        let source = encode(
            Format::SingleTrack,
            Timing::Metrical(1000.into()),
            vec![vec![
                tempo(0, 500_000),
                note(1300, 60, 91),
                note(900, 60, 0),
                end(2800),
            ]],
        );
        let sections = [SongSection {
            start: 0.9,
            end: 2.5,
            label: "verse".into(),
        }];
        let bytes = merge_transcriptions(
            &[Transcription {
                bytes: &source,
                routing: StemRouting::Piano,
            }],
            &sections,
            &clock,
            &[],
        )
        .unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        let sequence = MidiSequence::parse(&bytes).unwrap();
        assert!((sequence.notes[0].seconds - 0.65).abs() < 0.00016);
        assert!((sequence.notes[1].seconds - 1.1).abs() < 0.00016);
        assert_eq!(sequence.notes[0].velocity, 91);
        assert!((sequence.stages[0].seconds - 0.9).abs() < 0.00016);
        assert!(
            smf.tracks[0]
                .iter()
                .filter(|event| matches!(event.kind, TrackEventKind::Meta(MetaMessage::Tempo(_))))
                .count()
                >= 4
        );
        assert!(
            smf.tracks[1..]
                .iter()
                .flatten()
                .all(|event| !matches!(event.kind, TrackEventKind::Meta(MetaMessage::Tempo(_))))
        );
        let first_tick = clock.tick_at_seconds(beats[0]);
        assert_eq!(first_tick % u64::from(MERGED_PPQ), 0);
        for (index, expected) in beats.iter().enumerate() {
            let beat = first_tick as f64 / f64::from(MERGED_PPQ) + index as f64;
            assert!((clock.seconds_at_beat(beat) - expected).abs() < 0.00016);
        }
        // Tail notes and silence extend the last detected tempo unchanged.
        assert!(
            (clock.seconds_at_beat(first_tick as f64 / f64::from(MERGED_PPQ) + 5.0) - 2.45).abs()
                < 1e-6
        );
    }

    #[test]
    fn beat_clock_rounding_does_not_accumulate_over_a_long_performance() {
        let mut beats = vec![0.123456];
        for index in 0..20_000 {
            beats.push(beats.last().unwrap() + if index % 2 == 0 { 0.4999997 } else { 0.3333333 });
        }
        let clock = MergedTempoMap::from_beats(&beats).unwrap();
        let first = clock.tick_at_seconds(beats[0]) as f64 / f64::from(MERGED_PPQ);
        for (index, seconds) in beats.iter().enumerate().skip(1) {
            assert!((clock.seconds_at_beat(first + index as f64) - seconds).abs() <= 0.00000051);
        }
    }

    #[test]
    fn tracked_beats_reject_missing_unordered_and_sub_minimum_tempos() {
        for beats in [
            vec![],
            vec![0.0],
            vec![0.0, 0.0],
            vec![0.5, 0.2],
            vec![-0.1, 0.3],
            vec![0.0, f64::NAN],
            vec![0.0, f64::INFINITY],
            vec![0.0, 0.6],
            vec![0.0, 0.58],
            vec![0.0, 60.0 / 104.9],
            vec![0.0, 0.0000001],
        ] {
            assert!(MergedTempoMap::from_beats(&beats).is_err(), "{beats:?}");
        }
        let period = 60.0 / MIN_TRACKED_BPM;
        let clock =
            MergedTempoMap::from_beats(&[0.123456, 0.123456 + period, 0.123456 + 2.0 * period])
                .unwrap();
        assert!(
            clock
                .0
                .iter()
                .all(|p| p.micros <= tempo_micros(MIN_TRACKED_BPM).unwrap())
        );
    }

    #[test]
    fn note_approaches_and_musical_clock_integrate_across_tempo_changes() {
        let sequence = parse(
            Format::SingleTrack,
            Timing::Metrical(1000.into()),
            vec![vec![
                tempo(0, 500_000),
                tempo(1000, 300_000),
                note(500, 60, 90),
                tempo(500, 600_000),
                note(500, 64, 90),
                end(0),
            ]],
        )
        .unwrap();
        assert!((sequence.notes[0].seconds - 0.65).abs() < 1e-9);
        assert!((sequence.notes[0].approach_seconds - 0.25).abs() < 1e-9);
        assert!((sequence.notes[1].seconds - 1.1).abs() < 1e-9);
        assert!((sequence.notes[1].approach_seconds - 0.65).abs() < 1e-9);
        assert!((sequence.beats_at_seconds(1.1) - 2.5).abs() < 1e-9);
        assert_eq!(sequence.bpm_at_seconds(0.5), 200.0);
        assert_eq!(sequence.bpm_at_seconds(0.8), 100.0);
        assert!((sequence.seconds_at_beat(3.0) - 1.4).abs() < 1e-9);
    }

    #[test]
    fn retained_beat_timeline_counts_fractional_spans_preroll_and_the_tail() {
        let timeline = MidiSequence::with_test_tempos(&[(0.0, 120.0), (0.5, 240.0), (1.0, 90.0)])
            .tempos
            .clone();
        // The sequence is gone, but its timing remains usable by final effects.
        assert!((timeline.elapsed_beats(0.25, 0.75) - 1.5).abs() < 1e-12);
        assert!((timeline.elapsed_beats(0.25, 1.2) - 2.8).abs() < 1e-12);
        assert!((timeline.seconds_for_beats(0.25, 3.4) - 1.35).abs() < 1e-12);
        assert!((timeline.elapsed_beats(0.25, 1.6) - 3.4).abs() < 1e-12);
        assert!((timeline.elapsed_beats(-0.5, 0.0) - 1.0).abs() < 1e-12);
        assert!((timeline.elapsed_beats(2.0, 4.0) - 3.0).abs() < 1e-12);
        assert_eq!(BeatTimeline::default().elapsed_beats(1.0, 2.0), 2.0);
    }

    fn event(delta: u32, kind: TrackEventKind<'static>) -> TrackEvent<'static> {
        TrackEvent {
            delta: delta.into(),
            kind,
        }
    }

    fn note(delta: u32, key: u8, velocity: u8) -> TrackEvent<'static> {
        event(
            delta,
            TrackEventKind::Midi {
                channel: 2.into(),
                message: MidiMessage::NoteOn {
                    key: key.into(),
                    vel: velocity.into(),
                },
            },
        )
    }

    fn tempo(delta: u32, value: u32) -> TrackEvent<'static> {
        event(
            delta,
            TrackEventKind::Meta(MetaMessage::Tempo(value.into())),
        )
    }

    fn end(delta: u32) -> TrackEvent<'static> {
        event(delta, TrackEventKind::Meta(MetaMessage::EndOfTrack))
    }

    fn parse(
        format: Format,
        timing: Timing,
        tracks: Vec<Vec<TrackEvent<'static>>>,
    ) -> Result<MidiSequence, String> {
        let smf = Smf {
            header: midly::Header::new(format, timing),
            tracks,
        };
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        MidiSequence::parse(&bytes)
    }

    fn encode(format: Format, timing: Timing, tracks: Vec<Vec<TrackEvent<'static>>>) -> Vec<u8> {
        let smf = Smf {
            header: midly::Header::new(format, timing),
            tracks,
        };
        let mut bytes = Vec::new();
        smf.write_std(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn parsed_drum_ranks_use_the_whole_song_per_pitch_and_ignore_releases_and_melody() {
        let drum = |delta, key: u8, velocity: u8| {
            event(
                delta,
                TrackEventKind::Midi {
                    channel: DRUM_CHANNEL.into(),
                    message: MidiMessage::NoteOn {
                        key: key.into(),
                        vel: velocity.into(),
                    },
                },
            )
        };
        let tracks = vec![
            vec![
                drum(0, 35, 110),
                drum(480, 35, 110),
                drum(480, 35, 111),
                end(0),
            ],
            vec![
                note(0, 35, 1), // The same melodic pitch must not change kick ranks.
                drum(0, 35, 0), // Zero-velocity onsets are releases.
                event(
                    0,
                    TrackEventKind::Midi {
                        channel: DRUM_CHANNEL.into(),
                        message: MidiMessage::NoteOff {
                            key: 35.into(),
                            vel: 1.into(),
                        },
                    },
                ),
                drum(0, 38, 50),
                drum(480, 38, 60),
                end(0),
            ],
            vec![drum(9600, 35, 127), end(0)],
        ];
        for (format, timing) in [
            (Format::Parallel, Timing::Metrical(480.into())),
            (Format::Sequential, Timing::Metrical(480.into())),
            (Format::Parallel, Timing::Timecode(midly::Fps::Fps25, 40)),
        ] {
            let mut sequence = parse(format, timing, tracks.clone()).unwrap();
            assert!(sequence.drum_velocity_ranks.0.is_some());
            for (key, velocity, expected) in [
                (35, 110, 0.0),
                (35, 111, 0.6),
                (35, 127, 1.0),
                (38, 50, 0.0),
                (38, 60, 1.0),
            ] {
                let actual = sequence.drum_expansion_blend(key, velocity).unwrap();
                assert!((actual - expected).abs() < 0.00001);
            }
            assert_eq!(sequence.drum_expansion_blend(42, 100), None);
            let velocities: Vec<_> = sequence
                .notes
                .iter()
                .filter(|note| {
                    note.channel == DRUM_CHANNEL && note.key == 35 && note.kind == NoteKind::On
                })
                .map(|note| note.velocity)
                .collect();
            assert_eq!(velocities, [110, 110, 111, 127]);
            sequence.set_visual_bpm(240.0);
            assert_eq!(sequence.drum_expansion_blend(35, 111), Some(0.6));
        }
    }

    #[test]
    fn tied_drum_velocities_share_weighted_ranks_and_constant_pitches_use_the_midpoint() {
        let mut notes = Vec::new();
        for (key, velocities) in [
            (35, vec![100, 100, 100, 100, 102, 104, 106, 106, 106, 106]),
            (38, vec![120, 120]),
            (42, vec![90]),
        ] {
            for velocity in velocities {
                notes.push(TimedNote {
                    seconds: 0.0,
                    approach_seconds: -0.5,
                    track: 0,
                    channel: DRUM_CHANNEL,
                    key,
                    velocity,
                    kind: NoteKind::On,
                });
            }
        }
        let mut sequence = MidiSequence {
            notes,
            ..Default::default()
        };
        sequence.ensure_drum_velocity_ranks();
        assert_eq!(sequence.drum_expansion_blend(35, 100), Some(0.0));
        assert!((sequence.drum_expansion_blend(35, 102).unwrap() - 5.0 / 12.0).abs() < 0.00001);
        assert_eq!(sequence.drum_expansion_blend(35, 103), Some(0.5));
        assert!((sequence.drum_expansion_blend(35, 104).unwrap() - 7.0 / 12.0).abs() < 0.00001);
        assert_eq!(sequence.drum_expansion_blend(35, 106), Some(1.0));
        assert_eq!(sequence.drum_expansion_blend(38, 120), Some(0.5));
        assert_eq!(sequence.drum_expansion_blend(42, 90), Some(0.5));
        let mut previous = 0.0;
        for velocity in 0..=127 {
            let blend = sequence.drum_expansion_blend(35, velocity).unwrap();
            assert!((0.0..=1.0).contains(&blend) && blend >= previous);
            previous = blend;
        }
        assert_eq!(DrumVelocityRanks::new(&[]).blend(35, 100), None);
    }

    #[test]
    fn songformer_pitch_quantiles_use_note_ons_and_exact_region_boundaries() {
        let mut sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![
                    event(
                        0,
                        TrackEventKind::Meta(MetaMessage::TrackName(SONGFORMER_TRACK_NAME)),
                    ),
                    event(0, TrackEventKind::Meta(MetaMessage::Marker(b"intro"))),
                    event(480, TrackEventKind::Meta(MetaMessage::Marker(b"verse"))),
                    event(480, TrackEventKind::Meta(MetaMessage::Marker(b"silent"))),
                    event(480, TrackEventKind::Meta(MetaMessage::Marker(b"verse"))),
                    event(480, TrackEventKind::Meta(MetaMessage::Marker(b"verse"))),
                    end(480),
                ],
                vec![
                    note(0, 48, 100),
                    note(240, 72, 100),
                    note(240, 60, 100),
                    note(240, 84, 100),
                    note(240, 12, 0), // A release does not give the silent region a pitch.
                    note(480, 65, 100), // A single-pitch region.
                    note(480, 90, 100),
                    note(120, 102, 100),
                    end(0),
                ],
                vec![
                    event(
                        0,
                        TrackEventKind::Midi {
                            channel: DRUM_CHANNEL.into(),
                            message: MidiMessage::NoteOn {
                                key: 36.into(),
                                vel: 100.into(),
                            },
                        },
                    ),
                    note(0, 0, 0),
                    event(
                        120,
                        TrackEventKind::Midi {
                            channel: 2.into(),
                            message: MidiMessage::NoteOff {
                                key: 127.into(),
                                vel: 100.into(),
                            },
                        },
                    ),
                    end(0),
                ],
            ],
        )
        .unwrap();
        assert_eq!(sequence.pitch_ranges.0.len(), 5);
        for (seconds, key, expected) in [
            (0.0, 36, 0.0),
            (0.25, 72, 1.0),
            (0.0, 48, 0.5),
            (0.0, 54, 0.625),
            (0.499, 60, 0.75),
            (0.5, 60, 0.0),
            (0.75, 84, 1.0),
            (0.5, 72, 0.5),
            (1.0, 0, 0.5),
            (1.0, 127, 0.5),
            (1.5, 65, 0.5),
            (2.0, 90, 0.0),
            (2.125, 102, 1.0),
            (2.0, 96, 0.5),
        ] {
            assert!(
                (sequence.pitch_blend_at(seconds, key) - expected).abs() < 1e-6,
                "at {seconds}, key {key}"
            );
        }
        // Manual tempo edits move lead-ins, preserving each note's original region.
        sequence.set_visual_bpm(400.0);
        assert_eq!(sequence.pitch_blend_at(0.5, 60), 0.0);
        assert_eq!(sequence.pitch_blend_at(2.0, 90), 0.0);
    }

    #[test]
    fn regional_pitch_quantiles_count_ties_and_spread_clustered_notes_across_the_palette() {
        let mut first = Vec::new();
        for key in [60, 60, 60, 60, 61, 84, 96, 96, 96, 96] {
            first.push(note(0, key, 100));
        }
        first.extend([note(960, 60, 1), note(0, 61, 127), note(0, 96, 64), end(0)]);
        let sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                first,
                vec![
                    event(
                        0,
                        TrackEventKind::Meta(MetaMessage::TrackName(SONGFORMER_TRACK_NAME)),
                    ),
                    event(960, TrackEventKind::Meta(MetaMessage::Marker(b"verse"))),
                    end(0),
                ],
            ],
        )
        .unwrap();
        for (seconds, key, expected) in [
            (0.0, 60, 0.0),
            (0.0, 61, 5.0 / 12.0),
            (0.0, 84, 7.0 / 12.0),
            (0.0, 96, 1.0),
            (1.0, 61, 0.5), // A fresh distribution starts exactly at the section marker.
        ] {
            assert!((sequence.pitch_blend_at(seconds, key) - expected).abs() < 1e-6);
        }
        let mut previous = 0.0;
        for key in 0..=127 {
            let blend = sequence.pitch_blend_at(0.0, key);
            assert!((0.0..=1.0).contains(&blend) && blend >= previous);
            previous = blend;
        }
        assert_eq!(sequence.pitch_blend_at(0.0, 0), 0.0);
        assert_eq!(sequence.pitch_blend_at(0.0, 127), 1.0);
    }

    #[test]
    fn unmarked_midi_and_notes_before_the_first_region_use_their_own_pitch_quantiles() {
        let notes = vec![
            note(0, 20, 100),
            note(240, 40, 100),
            note(240, 70, 100),
            note(240, 90, 100),
            end(0),
        ];
        let unmarked = parse(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![notes.clone()],
        )
        .unwrap();
        assert_eq!(unmarked.pitch_blend_at(0.0, 20), 0.0);
        assert_eq!(unmarked.pitch_blend_at(0.75, 90), 1.0);
        assert!((unmarked.pitch_blend_at(0.0, 40) - 1.0 / 3.0).abs() < 1e-6);
        assert!((unmarked.pitch_blend_at(0.0, 70) - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(unmarked.pitch_blend_at(0.0, 55), 0.5);

        let marked = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                notes,
                vec![
                    event(
                        0,
                        TrackEventKind::Meta(MetaMessage::TrackName(SONGFORMER_TRACK_NAME)),
                    ),
                    event(480, TrackEventKind::Meta(MetaMessage::Marker(b"verse"))),
                    end(0),
                ],
            ],
        )
        .unwrap();
        assert_eq!(marked.pitch_blend_at(0.0, 20), 0.0);
        assert_eq!(marked.pitch_blend_at(0.25, 40), 1.0);
        assert_eq!(marked.pitch_blend_at(0.5, 70), 0.0);
        assert_eq!(marked.pitch_blend_at(0.75, 90), 1.0);

        let empty = parse(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![end(480)]],
        )
        .unwrap();
        assert_eq!(empty.pitch_blend_at(0.0, 60), 0.5);
    }

    fn merged_tick_seconds(smf: &Smf<'_>) -> f64 {
        let Timing::Metrical(division) = smf.header.timing else {
            panic!("merged MIDI must use metrical timing");
        };
        let TrackEventKind::Meta(MetaMessage::Tempo(tempo)) = smf.tracks[0][0].kind else {
            panic!("merged MIDI must begin with its detected tempo");
        };
        f64::from(tempo.as_int()) / 1_000_000.0 / f64::from(division.as_int())
    }

    fn merge_pair(piano: &[u8], drums: &[u8], sections: &[SongSection]) -> Result<Vec<u8>, String> {
        merge_transcriptions(
            &[
                Transcription {
                    bytes: piano,
                    routing: StemRouting::Preserve,
                },
                Transcription {
                    bytes: drums,
                    routing: StemRouting::Drums,
                },
            ],
            sections,
            &MergedTempoMap::constant(120.0).unwrap(),
            &[],
        )
    }

    #[test]
    fn merged_transcriptions_preserve_independent_timing_and_drum_channels() {
        let piano = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(480, 1_000_000), end(480)],
                vec![note(480, 60, 100), note(480, 60, 0), end(0)],
            ],
        );
        let drums = encode(
            Format::SingleTrack,
            Timing::Metrical(960.into()),
            vec![vec![
                tempo(0, 250_000),
                note(960, 36, 90),
                note(960, 36, 0),
                end(0),
            ]],
        );
        let bytes = merge_pair(&piano, &drums, &[]).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert_eq!(smf.header.format, Format::Parallel);
        assert_eq!(smf.header.timing, Timing::Metrical(1_920.into()));
        assert_eq!(smf.tracks.len(), 4);
        let sequence = MidiSequence::parse(&bytes).unwrap();
        for (key, channel, expected_times) in [(60, 2, [0.5, 1.5]), (36, DRUM_CHANNEL, [0.25, 0.5])]
        {
            let notes: Vec<_> = sequence
                .notes
                .iter()
                .filter(|note| note.key == key)
                .collect();
            assert_eq!(notes.len(), 2);
            for (note, expected) in notes.iter().zip(expected_times) {
                assert!((note.seconds - expected).abs() <= merged_tick_seconds(&smf) / 2.0 + 1e-9);
                assert_eq!(note.channel, channel);
            }
            assert_eq!(notes[0].kind, NoteKind::On);
            assert_eq!(notes[1].kind, NoteKind::Off);
        }
    }

    #[test]
    fn conductor_consolidates_meter_changes_without_moving_notes() {
        let signature = |delta, n, d| {
            event(
                delta,
                TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, 24, 8)),
            )
        };
        let source = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 500_000), tempo(480, 1_000_000), end(960)],
                vec![
                    note(0, 60, 90),
                    signature(480, 3, 2),
                    note(480, 60, 0),
                    signature(0, 3, 2),
                    signature(480, 6, 3),
                    end(0),
                ],
            ],
        );
        for routing in [
            StemRouting::Preserve,
            StemRouting::Piano,
            StemRouting::Drums,
            StemRouting::ElectricGuitar,
            StemRouting::VocalHarmony,
            StemRouting::SynthBass,
            StemRouting::SynthLead,
        ] {
            let stems = [
                Transcription {
                    bytes: &source,
                    routing,
                },
                Transcription {
                    bytes: &source,
                    routing,
                },
            ];
            let bytes =
                merge_transcriptions(&stems, &[], &MergedTempoMap::constant(96.0).unwrap(), &[])
                    .unwrap();
            let smf = Smf::parse(&bytes).unwrap();
            let tick_seconds = merged_tick_seconds(&smf);
            let mut tick = 0u64;
            let mut signatures = Vec::new();
            for event in &smf.tracks[0] {
                tick += u64::from(event.delta.as_int());
                if let TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, c, b)) = event.kind {
                    signatures.push((tick as f64 * tick_seconds, [n, d, c, b]));
                }
            }
            assert_eq!(signatures.len(), 3);
            for ((seconds, actual), (expected_seconds, expected)) in signatures.into_iter().zip([
                (0.0, [4, 2, 24, 8]),
                (0.5, [3, 2, 24, 8]),
                (2.5, [6, 3, 24, 8]),
            ]) {
                assert!((seconds - expected_seconds).abs() <= tick_seconds / 2.0 + 1e-9);
                assert_eq!(actual, expected);
            }
            assert!(smf.tracks[1..].iter().flatten().all(|event| !matches!(
                event.kind,
                TrackEventKind::Meta(MetaMessage::Tempo(_) | MetaMessage::TimeSignature(..))
            )));
            let sequence = MidiSequence::parse(&bytes).unwrap();
            assert_eq!(sequence.bpm, Some(96.0));
            assert_eq!(sequence.notes.len(), 4);
            for (note, expected) in sequence.notes.iter().zip([0.0, 0.0, 1.5, 1.5]) {
                assert!((note.seconds - expected).abs() <= tick_seconds / 2.0 + 1e-9);
            }
        }
    }

    #[test]
    fn conductor_rejects_conflicting_simultaneous_time_signatures() {
        let source = |n| {
            encode(
                Format::SingleTrack,
                Timing::Metrical(480.into()),
                vec![vec![
                    event(
                        0,
                        TrackEventKind::Meta(MetaMessage::TimeSignature(n, 2, 24, 8)),
                    ),
                    note(480, 60, 90),
                    end(0),
                ]],
            )
        };
        assert!(
            merge_pair(&source(4), &source(3), &[])
                .unwrap_err()
                .contains("Conflicting stem time signatures")
        );
    }

    #[test]
    fn merges_six_velocity_midis_with_independent_channels_and_section_markers() {
        let inputs: Vec<_> = (0..6u8)
            .map(|index| {
                encode(
                    Format::SingleTrack,
                    Timing::Metrical(480.into()),
                    vec![vec![
                        tempo(0, 250_000),
                        event(
                            0,
                            TrackEventKind::Midi {
                                channel: 2.into(),
                                message: MidiMessage::ProgramChange {
                                    program: (20 + index).into(),
                                },
                            },
                        ),
                        note(480 * u32::from(index + 1), 60 + index, 30 + index),
                        note(480, 60 + index, 0),
                        end(0),
                    ]],
                )
            })
            .collect();
        let stems: Vec<_> = inputs
            .iter()
            .enumerate()
            .map(|(index, bytes)| Transcription {
                bytes,
                routing: if index == 1 {
                    StemRouting::Drums
                } else {
                    StemRouting::Preserve
                },
            })
            .collect();
        let sections = [SongSection {
            start: 0.0,
            end: 3.0,
            label: "intro".into(),
        }];
        let bytes = merge_transcriptions(
            &stems,
            &sections,
            &MergedTempoMap::constant(120.0).unwrap(),
            &[],
        )
        .unwrap();
        let sequence = MidiSequence::parse(&bytes).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert_eq!(smf.tracks.len(), 8);
        let mut channels = std::collections::HashSet::new();
        for index in 0..6u8 {
            let notes: Vec<_> = sequence
                .notes
                .iter()
                .filter(|note| note.key == 60 + index)
                .collect();
            assert_eq!(notes.len(), 2);
            let half_tick = merged_tick_seconds(&smf) / 2.0 + 1e-9;
            assert!((notes[0].seconds - f64::from(index + 1) * 0.25).abs() <= half_tick);
            assert!((notes[1].seconds - f64::from(index + 2) * 0.25).abs() <= half_tick);
            assert_eq!(notes[0].velocity, 30 + index);
            assert_eq!(notes[0].channel, notes[1].channel);
            assert!(channels.insert(notes[0].channel));
            assert_eq!(notes[0].channel == DRUM_CHANNEL, index == 1);
            assert!(smf.tracks.iter().flatten().any(|event| matches!(event.kind,
                TrackEventKind::Midi { channel, message: MidiMessage::ProgramChange { program } }
                    if channel.as_int() == notes[0].channel && program.as_int() == 20 + index)));
        }
        assert!(smf.tracks.last().unwrap().iter().any(|event| matches!(
            event.kind,
            TrackEventKind::Meta(MetaMessage::Marker(b"intro"))
        )));
    }

    #[test]
    fn too_many_melodic_channels_are_rejected_without_collapsing_instruments() {
        let source = encode(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![note(0, 60, 90), end(480)]],
        );
        let mut stems: Vec<_> = (0..15)
            .map(|_| Transcription {
                bytes: &source,
                routing: StemRouting::Preserve,
            })
            .collect();
        assert!(
            merge_transcriptions(&stems, &[], &MergedTempoMap::constant(120.0).unwrap(), &[])
                .is_ok()
        );
        stems.push(Transcription {
            bytes: &source,
            routing: StemRouting::Preserve,
        });
        assert!(
            merge_transcriptions(&stems, &[], &MergedTempoMap::constant(120.0).unwrap(), &[])
                .unwrap_err()
                .contains("15 available melodic channels")
        );
    }

    #[test]
    fn fixed_instrument_stems_collapse_all_source_channels_and_keep_note_data() {
        let mut source_tracks = vec![vec![tempo(0, 1_000_000), tempo(480, 500_000), end(480)]];
        for channel in 0..16u8 {
            let midi = |message| TrackEventKind::Midi {
                channel: channel.into(),
                message,
            };
            source_tracks.push(vec![
                event(
                    0,
                    TrackEventKind::Meta(MetaMessage::TrackName(b"Original instrument")),
                ),
                event(
                    0,
                    TrackEventKind::Meta(MetaMessage::InstrumentName(b"Original instrument")),
                ),
                event(
                    0,
                    midi(MidiMessage::Controller {
                        controller: 0.into(),
                        value: 72.into(),
                    }),
                ),
                event(0, midi(MidiMessage::ProgramChange { program: 5.into() })),
                event(
                    u32::from(channel) * 60,
                    midi(MidiMessage::NoteOn {
                        key: (60 + channel).into(),
                        vel: (40 + channel).into(),
                    }),
                ),
                event(
                    30,
                    midi(MidiMessage::Controller {
                        controller: 32.into(),
                        value: 5.into(),
                    }),
                ),
                event(0, midi(MidiMessage::ProgramChange { program: 42.into() })),
                event(
                    30,
                    midi(MidiMessage::NoteOff {
                        key: (60 + channel).into(),
                        vel: 0.into(),
                    }),
                ),
                end(30),
            ]);
        }
        let source = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            source_tracks,
        );
        let normal = encode(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![note(0, 40, 99), note(480, 40, 0), end(0)]],
        );
        let bytes = merge_transcriptions(
            &[
                Transcription {
                    bytes: &normal,
                    routing: StemRouting::Piano,
                },
                Transcription {
                    bytes: &normal,
                    routing: StemRouting::Drums,
                },
                Transcription {
                    bytes: &source,
                    routing: StemRouting::SynthBass,
                },
                Transcription {
                    bytes: &source,
                    routing: StemRouting::SynthLead,
                },
                Transcription {
                    bytes: &source,
                    routing: StemRouting::ElectricGuitar,
                },
                Transcription {
                    bytes: &source,
                    routing: StemRouting::VocalHarmony,
                },
            ],
            &[],
            &MergedTempoMap::constant(120.0).unwrap(),
            &[],
        )
        .unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert_eq!(smf.tracks.len(), 7);
        let original = MidiSequence::parse(&source).unwrap();
        let merged = MidiSequence::parse(&bytes).unwrap();
        let mut channels = std::collections::HashSet::new();
        for (index, expected_program, expected_name) in [
            (3, 38, b"Synth Bass 1".as_slice()),
            (4, 80, b"Lead 1 (square)".as_slice()),
            (5, 27, b"Electric Guitar (clean)".as_slice()),
            (6, 52, b"Vocal Harmony".as_slice()),
        ] {
            let track = &smf.tracks[index];
            assert!(
                matches!(track[0].kind, TrackEventKind::Meta(MetaMessage::TrackName(name)) if name == expected_name)
            );
            let programs: Vec<_> = track
                .iter()
                .filter_map(|event| match event.kind {
                    TrackEventKind::Midi {
                        channel,
                        message: MidiMessage::ProgramChange { program },
                    } => Some((channel.as_int(), program.as_int())),
                    _ => None,
                })
                .collect();
            assert_eq!(programs.len(), 1);
            assert_eq!(programs[0].1, expected_program);
            let channel = programs[0].0;
            assert!(channels.insert(channel));
            assert_ne!(channel, DRUM_CHANNEL);
            assert_ne!(channel, merged.notes[0].channel);
            for event in track {
                if let TrackEventKind::Midi {
                    channel: actual,
                    message,
                } = event.kind
                {
                    assert_eq!(actual.as_int(), channel);
                    if let MidiMessage::Controller { controller, value } = message {
                        assert!(matches!(controller.as_int(), 0 | 32));
                        assert_eq!(value.as_int(), 0);
                    }
                }
            }
            let notes: Vec<_> = merged
                .notes
                .iter()
                .filter(|note| note.track == index)
                .collect();
            assert_eq!(notes.len(), 32);
            for (actual, expected) in notes.iter().zip(&original.notes) {
                assert_eq!(
                    (actual.key, actual.velocity, actual.kind),
                    (expected.key, expected.velocity, expected.kind)
                );
                assert!(
                    (actual.seconds - expected.seconds).abs()
                        <= merged_tick_seconds(&smf) / 2.0 + 1e-9
                );
            }
            let end_tick: u64 = track
                .iter()
                .map(|event| u64::from(event.delta.as_int()))
                .sum();
            assert!(
                (end_tick as f64 * merged_tick_seconds(&smf) - 1.53125).abs()
                    <= merged_tick_seconds(&smf) / 2.0 + 1e-9
            );
        }
    }

    #[test]
    fn stem_track_consolidation_preserves_sequential_source_offsets() {
        let source = encode(
            Format::Sequential,
            Timing::Metrical(480.into()),
            vec![
                vec![
                    tempo(0, 1_000_000),
                    note(0, 60, 80),
                    note(480, 60, 0),
                    end(240),
                ],
                vec![
                    tempo(0, 250_000),
                    note(0, 64, 100),
                    note(480, 64, 0),
                    end(0),
                ],
            ],
        );
        for routing in [
            StemRouting::Piano,
            StemRouting::Drums,
            StemRouting::ElectricGuitar,
            StemRouting::VocalHarmony,
            StemRouting::SynthBass,
            StemRouting::SynthLead,
        ] {
            let bytes = merge_transcriptions(
                &[Transcription {
                    bytes: &source,
                    routing,
                }],
                &[],
                &MergedTempoMap::constant(120.0).unwrap(),
                &[],
            )
            .unwrap();
            let smf = Smf::parse(&bytes).unwrap();
            assert_eq!(smf.tracks.len(), 2);
            let notes = MidiSequence::parse(&bytes).unwrap().notes;
            assert_eq!(notes.len(), 4);
            for (actual, expected) in notes.iter().zip([0.0, 1.0, 1.5, 1.75]) {
                assert!(
                    (actual.seconds - expected).abs() <= merged_tick_seconds(&smf) / 2.0 + 1e-9
                );
                assert_eq!(actual.track, 1);
                assert_eq!(actual.channel, notes[0].channel);
            }
        }
    }

    #[test]
    fn merged_sections_use_audio_seconds_and_preserve_notes() {
        let source = encode(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![tempo(0, 1_000_000), note(480, 60, 100), end(0)]],
        );
        let sections: Vec<SongSection> = serde_json::from_str(
            r#"[{"start":0.0,"end":0.5,"label":"intro"},
                {"start":0.5,"end":2.25,"label":"verse"},
                {"start":2.25,"end":4.0,"label":"chorus"}]"#,
        )
        .unwrap();
        let bytes = merge_pair(&source, &source, &sections).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        let mut tick = 0u64;
        let mut markers = Vec::new();
        for event in smf.tracks.last().unwrap() {
            tick += u64::from(event.delta.as_int());
            if let TrackEventKind::Meta(MetaMessage::Marker(text)) = event.kind {
                markers.push((tick as f64 * merged_tick_seconds(&smf), text));
            }
        }
        assert_eq!(markers.len(), 3);
        for ((seconds, text), section) in markers.iter().zip(&sections) {
            assert!((seconds - section.start).abs() <= merged_tick_seconds(&smf) / 2.0 + 1e-9);
            assert_eq!(*text, section.label.as_bytes());
        }
        let notes = MidiSequence::parse(&bytes).unwrap().notes;
        assert_eq!(notes.len(), 2);
        assert!(
            notes
                .iter()
                .all(|note| (note.seconds - 1.0).abs() <= merged_tick_seconds(&smf) / 2.0 + 1e-9)
        );
        assert_eq!(notes[1].channel, DRUM_CHANNEL);
    }

    #[test]
    fn loudest_markers_follow_stem_membership_and_preserve_musical_events() {
        let source = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 500_000), tempo(480, 1_000_000), end(480)],
                vec![
                    event(0, TrackEventKind::Meta(MetaMessage::Marker(b"user marker"))),
                    note(480, 60, 90),
                    note(480, 60, 0),
                    end(480),
                ],
                vec![note(0, 64, 70), note(480, 64, 0), end(0)],
            ],
        );
        let stems: Vec<_> = [
            StemRouting::Piano,
            StemRouting::Drums,
            StemRouting::ElectricGuitar,
            StemRouting::VocalHarmony,
            StemRouting::SynthLead,
            StemRouting::SynthBass,
        ]
        .into_iter()
        .map(|routing| Transcription {
            bytes: &source,
            routing,
        })
        .collect();
        let moments = [
            LoudestMoment {
                beat: 0.0,
                stems: [0, 2],
            },
            LoudestMoment {
                beat: 1.0,
                stems: [2, 0],
            }, // Rank swap is ignored.
            LoudestMoment {
                beat: 2.0,
                stems: [0, 3],
            },
            LoudestMoment {
                beat: 2.5,
                stems: [4, 5],
            }, // Fractional intervals work.
            LoudestMoment {
                beat: 20.0,
                stems: [2, 5],
            }, // Beyond source EndOfTrack.
        ];
        let baseline =
            merge_transcriptions(&stems, &[], &MergedTempoMap::constant(130.0).unwrap(), &[])
                .unwrap();
        let marked = merge_transcriptions(
            &stems,
            &[],
            &MergedTempoMap::constant(130.0).unwrap(),
            &moments,
        )
        .unwrap();
        let smf = Smf::parse(&marked).unwrap();
        assert_eq!(smf.tracks.len(), 7); // Six stems and the conductor track.
        let original = Smf::parse(&baseline).unwrap();
        let mut markers = Vec::new();
        for (index, (actual, expected)) in smf.tracks.iter().zip(&original.tracks).enumerate() {
            let contents = |track: &Vec<TrackEvent<'_>>| {
                let mut tick = 0;
                let mut events = Vec::new();
                for event in track {
                    tick += u64::from(event.delta.as_int());
                    if !matches!(
                        event.kind,
                        TrackEventKind::Meta(
                            MetaMessage::EndOfTrack | MetaMessage::Marker(b"loudest")
                        )
                    ) {
                        events.push((tick, format!("{:?}", event.kind)));
                    }
                }
                events
            };
            assert_eq!(contents(actual), contents(expected));
            assert!(matches!(
                actual.last().unwrap().kind,
                TrackEventKind::Meta(MetaMessage::EndOfTrack)
            ));
            let mut tick = 0;
            for event in actual {
                tick += u64::from(event.delta.as_int());
                if matches!(
                    event.kind,
                    TrackEventKind::Meta(MetaMessage::Marker(b"loudest"))
                ) {
                    markers.push((tick, index));
                }
            }
        }
        markers.sort_unstable();
        // Each stem has one track, and each change marks exactly two stems.
        assert_eq!(
            markers,
            [
                (0, 1),
                (0, 3),
                (3840, 1),
                (3840, 4),
                (4800, 5),
                (4800, 6),
                (38400, 3),
                (38400, 6),
            ]
        );
        // Markers after the source finishes must appear before the sole EOT.
        assert_eq!(
            smf.tracks[6]
                .iter()
                .filter(|event| matches!(event.kind, TrackEventKind::Meta(MetaMessage::EndOfTrack)))
                .count(),
            1
        );
    }

    #[test]
    fn loudest_markers_support_empty_notes_and_reject_invalid_analysis() {
        let source = encode(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![end(0)]],
        );
        let stems = [
            Transcription {
                bytes: &source,
                routing: StemRouting::Preserve,
            },
            Transcription {
                bytes: &source,
                routing: StemRouting::SynthBass,
            },
        ];
        let first = || LoudestMoment {
            beat: 0.0,
            stems: [0, 1],
        };
        let bytes = merge_transcriptions(
            &stems,
            &[],
            &MergedTempoMap::constant(120.0).unwrap(),
            &[first()],
        )
        .unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        for track in &smf.tracks[1..] {
            assert_eq!(
                track
                    .iter()
                    .filter(|event| matches!(
                        event.kind,
                        TrackEventKind::Meta(MetaMessage::Marker(b"loudest"))
                    ))
                    .count(),
                1
            );
        }
        for moment in [
            LoudestMoment {
                beat: 0.0,
                stems: [1, 1],
            },
            LoudestMoment {
                beat: 0.0,
                stems: [0, 2],
            },
            LoudestMoment {
                beat: -1.0,
                stems: [0, 1],
            },
            LoudestMoment {
                beat: f64::NAN,
                stems: [0, 1],
            },
            LoudestMoment {
                beat: f64::INFINITY,
                stems: [0, 1],
            },
            LoudestMoment {
                beat: 1.0,
                stems: [0, 1],
            },
        ] {
            assert!(
                merge_transcriptions(
                    &stems,
                    &[],
                    &MergedTempoMap::constant(120.0).unwrap(),
                    &[moment]
                )
                .is_err()
            );
        }
        assert!(
            merge_transcriptions(
                &stems,
                &[],
                &MergedTempoMap::constant(120.0).unwrap(),
                &[first(), first()]
            )
            .is_err()
        );
        // A changed pair with an unrepresentable delta is an error, not truncation.
        let third_stem = [
            Transcription {
                bytes: &source,
                routing: StemRouting::Preserve,
            },
            Transcription {
                bytes: &source,
                routing: StemRouting::Preserve,
            },
            Transcription {
                bytes: &source,
                routing: StemRouting::Preserve,
            },
        ];
        assert!(
            merge_transcriptions(
                &third_stem,
                &[],
                &MergedTempoMap::constant(120.0).unwrap(),
                &[
                    first(),
                    LoudestMoment {
                        beat: 1e12,
                        stems: [1, 2]
                    },
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn loaded_loudest_markers_group_tracks_before_notes_at_the_same_time() {
        let marker = |delta, text| event(delta, TrackEventKind::Meta(MetaMessage::Marker(text)));
        let bytes = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 500_000), tempo(480, 1_000_000), end(480)],
                vec![
                    note(0, 60, 90),
                    marker(0, b"loudest"),
                    note(480, 61, 90),
                    marker(0, b"chorus"),
                    end(480),
                ],
                vec![
                    marker(0, b"loudest"),
                    marker(480, b"loudest"),
                    note(0, 64, 90),
                    end(480),
                ],
                vec![
                    note(0, 65, 90),
                    marker(480, b"loudest"),
                    note(0, 66, 90),
                    end(480),
                ],
            ],
        );
        let mut sequence = MidiSequence::parse(&bytes).unwrap();
        assert_eq!(sequence.loudest.len(), 2);
        assert_eq!(sequence.loudest[0].tracks, [1, 2]);
        assert_eq!(sequence.loudest[1].tracks, [2, 3]);
        assert_eq!(sequence.loudest[1].seconds, 0.5);
        assert!(!sequence.is_loudest_at(1, -0.01));
        for bpm in [60.0, 120.0, 240.0] {
            sequence.set_visual_bpm(bpm);
            for (track, seconds, expected) in [
                (1, 0.0, true),
                (1, 0.49, true),
                (1, 0.5, false),
                (2, 0.0, true),
                (2, 0.5, true),
                (3, 0.0, false),
                (3, 0.5, true),
            ] {
                assert_eq!(sequence.is_loudest_at(track, seconds), expected);
            }
        }
        let selected: Vec<_> = sequence
            .notes
            .iter()
            .filter(|note| sequence.is_loudest_at(note.track, note.seconds))
            .map(|note| note.key)
            .collect();
        assert_eq!(selected, [60, 64, 66]);
    }

    #[test]
    fn loaded_loudest_markers_follow_sequential_offsets_and_smpte_timing() {
        let marker = |delta| event(delta, TrackEventKind::Meta(MetaMessage::Marker(b"loudest")));
        let sequence = parse(
            Format::Sequential,
            Timing::Metrical(480.into()),
            vec![vec![marker(0), end(480)], vec![marker(0), end(480)]],
        )
        .unwrap();
        assert!(sequence.is_loudest_at(0, 0.0));
        assert!(!sequence.is_loudest_at(1, 0.0));
        assert!(!sequence.is_loudest_at(0, 0.5));
        assert!(sequence.is_loudest_at(1, 0.5));
        let sequence = parse(
            Format::Parallel,
            Timing::Timecode(midly::Fps::Fps25, 40),
            vec![
                vec![tempo(0, 2_000_000), marker(0), end(100)],
                vec![marker(100), end(0)],
            ],
        )
        .unwrap();
        assert_eq!(sequence.loudest[1].seconds, 0.1);
        assert!(sequence.is_loudest_at(1, 0.1));
        assert!(!sequence.is_loudest_at(0, 0.1));
        assert!(!MidiSequence::default().is_loudest_at(0, 0.0));
    }

    #[test]
    fn only_songformer_track_markers_become_stages_on_the_original_tempo_map() {
        let marker = |delta, label| event(delta, TrackEventKind::Meta(MetaMessage::Marker(label)));
        let stages = vec![
            event(
                0,
                TrackEventKind::Meta(MetaMessage::TrackName(SONGFORMER_TRACK_NAME)),
            ),
            marker(0, b"intro"),
            marker(480, b"silent"),
            marker(480, b"verse"),
            end(0),
        ];
        let sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 500_000), tempo(480, 1_000_000), end(480)],
                vec![
                    note(0, 60, 90),
                    marker(480, b"user marker"),
                    marker(0, b"loudest"),
                    end(480),
                ],
                stages.clone(),
            ],
        )
        .unwrap();
        assert_eq!(
            sequence.stages,
            [
                SongStage {
                    seconds: 0.0,
                    label: "intro".into()
                },
                SongStage {
                    seconds: 0.5,
                    label: "silent".into()
                },
                SongStage {
                    seconds: 1.5,
                    label: "verse".into()
                }
            ]
        );
        assert_eq!(sequence.notes.len(), 1);
        assert_eq!(sequence.loudest.len(), 1);
        let sequential = parse(
            Format::Sequential,
            Timing::Metrical(480.into()),
            vec![vec![end(480)], stages.clone()],
        )
        .unwrap();
        assert_eq!(sequential.stages[0].seconds, 0.5);
        let smpte = parse(
            Format::Parallel,
            Timing::Timecode(midly::Fps::Fps25, 40),
            vec![stages],
        )
        .unwrap();
        assert_eq!(smpte.stages[1].seconds, 0.48);
    }

    #[test]
    fn merged_sections_reject_invalid_boundaries_and_excessive_gaps() {
        let source = encode(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![end(0)]],
        );
        for (start, end, label) in [
            (-1.0, 1.0, "verse"),
            (0.0, f64::NAN, "verse"),
            (f64::INFINITY, f64::INFINITY, "verse"),
            (0.0, 0.0, "verse"),
            (0.0, 1.0, " "),
            (100_000.0, 100_001.0, "verse"),
        ] {
            let sections = [SongSection {
                start,
                end,
                label: label.into(),
            }];
            assert!(merge_pair(&source, &source, &sections).is_err());
        }
        let sections = [
            SongSection {
                start: 0.0,
                end: 2.0,
                label: "intro".into(),
            },
            SongSection {
                start: 1.0,
                end: 3.0,
                label: "verse".into(),
            },
        ];
        assert!(merge_pair(&source, &source, &sections).is_err());
    }

    #[test]
    fn merged_transcriptions_support_sequential_and_timecode_sources() {
        let signature = |delta, n, d| {
            event(
                delta,
                TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, 24, 8)),
            )
        };
        let piano = encode(
            Format::Sequential,
            Timing::Metrical(480.into()),
            vec![
                vec![
                    tempo(0, 250_000),
                    signature(0, 3, 2),
                    note(0, 60, 100),
                    end(960),
                ],
                vec![signature(0, 6, 3), note(480, 64, 100), end(0)],
            ],
        );
        let drums = encode(
            Format::SingleTrack,
            Timing::Timecode(midly::Fps::Fps25, 40),
            vec![vec![signature(500, 6, 3), note(250, 36, 100), end(0)]],
        );
        let bytes = merge_pair(&piano, &drums, &[]).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        let sequence = MidiSequence::parse(&bytes).unwrap();
        for (key, expected) in [(60, 0.0), (64, 1.0), (36, 0.75)] {
            let note = sequence.notes.iter().find(|note| note.key == key).unwrap();
            assert!((note.seconds - expected).abs() <= merged_tick_seconds(&smf) / 2.0 + 1e-9);
        }
        let mut tick = 0u64;
        let signatures: Vec<_> = smf.tracks[0]
            .iter()
            .filter_map(|event| {
                tick += u64::from(event.delta.as_int());
                if let TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, ..)) = event.kind {
                    Some((tick as f64 * merged_tick_seconds(&smf), n, d))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(signatures, vec![(0.0, 3, 2), (0.5, 6, 3)]);
        assert!(merge_pair(b"not MIDI", &drums, &[]).is_err());
        assert!(merge_pair(&piano, b"not MIDI", &[]).is_err());
    }

    #[test]
    fn merges_tracks_and_applies_tempo_changes_at_their_absolute_ticks() {
        let sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(480, 1_000_000), end(480)],
                vec![
                    note(0, 60, 100),
                    note(480, 60, 0),
                    note(480, 64, 100),
                    note(240, 64, 0),
                    end(0),
                ],
            ],
        )
        .unwrap();
        let times: Vec<_> = sequence.notes.iter().map(|note| note.seconds).collect();
        assert_eq!(times, vec![0.0, 0.5, 1.5, 2.0]);
        assert_eq!(sequence.notes[0].track, 1);
        assert_eq!(sequence.notes[0].channel, 2);
        assert_eq!(sequence.notes[0].velocity, 100);
        assert_eq!(sequence.notes[1].kind, NoteKind::Off);
    }

    #[test]
    fn sequential_tracks_include_trailing_silence_and_reset_their_tempo() {
        let sequence = parse(
            Format::Sequential,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 250_000), note(0, 60, 100), end(960)],
                vec![note(480, 64, 100), end(0)],
            ],
        )
        .unwrap();
        assert_eq!(sequence.notes[0].seconds, 0.0);
        assert_eq!(sequence.notes[1].seconds, 1.0);
    }

    #[test]
    fn timecode_ignores_tempo_and_supports_drop_frame_timing() {
        let sequence = parse(
            Format::SingleTrack,
            Timing::Timecode(midly::Fps::Fps29, 1),
            vec![vec![tempo(0, 250_000), note(30_000, 60, 100), end(0)]],
        )
        .unwrap();
        assert!((sequence.notes[0].seconds - 1001.0).abs() < 1e-9);
    }

    #[test]
    fn manual_beat_length_changes_preserve_note_timestamps() {
        let mut sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(480, 1_000_000), end(480)],
                vec![note(0, 60, 100), note(480, 64, 100), note(480, 67, 100)],
            ],
        )
        .unwrap();
        let timestamps: Vec<_> = sequence.notes.iter().map(|note| note.seconds).collect();
        assert_eq!(timestamps, vec![0.0, 0.5, 1.5]);
        for bpm in [90.0, 120.0, 150.0, 180.0] {
            sequence.set_visual_bpm(bpm);
            for (note, timestamp) in sequence.notes.iter().zip(&timestamps) {
                assert_eq!(note.seconds, *timestamp);
                assert!((note.seconds - note.approach_seconds - 60.0 / bpm).abs() < 1e-12);
            }
            assert!((sequence.preroll_seconds() - 60.0 / bpm).abs() < 1e-12);
        }
    }

    #[test]
    fn merged_song_bpm_sets_the_clock_without_moving_notes_or_markers() {
        let source = encode(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(0, 500_000), tempo(480, 1_000_000), end(480)],
                vec![note(480, 60, 90), note(480, 60, 0), end(0)],
            ],
        );
        let sections = [SongSection {
            start: 0.123456,
            end: 2.0,
            label: "verse".into(),
        }];
        for bpm in [40.0, 65.25, 130.0, 191.0, 400.0] {
            let bytes = merge_transcriptions(
                &[Transcription {
                    bytes: &source,
                    routing: StemRouting::Preserve,
                }],
                &sections,
                &MergedTempoMap::constant(bpm).unwrap(),
                &[],
            )
            .unwrap();
            let sequence = MidiSequence::parse(&bytes).unwrap();
            let decoded_bpm = sequence.bpm.unwrap();
            assert!((decoded_bpm - bpm).abs() < 0.001);
            let smf = Smf::parse(&bytes).unwrap();
            let tick_seconds = merged_tick_seconds(&smf);
            let half_tick = tick_seconds / 2.0 + 1e-9;
            for (note, expected) in sequence.notes.iter().zip([0.5, 1.5]) {
                assert!((note.seconds - expected).abs() <= half_tick);
                assert!((note.seconds - note.approach_seconds - 60.0 / decoded_bpm).abs() < 1e-12);
            }
            let mut tick = 0u64;
            for event in smf.tracks.last().unwrap() {
                tick += u64::from(event.delta.as_int());
                if matches!(event.kind, TrackEventKind::Meta(MetaMessage::Marker(_))) {
                    let seconds = tick as f64 * tick_seconds;
                    assert!((seconds - sections[0].start).abs() <= half_tick);
                }
            }
        }
        for bpm in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-9, 120_000_000.0] {
            assert!(MergedTempoMap::constant(bpm).is_err());
        }
    }

    #[test]
    fn midi_visual_bpm_uses_first_explicit_tempo_and_detects_its_absence() {
        let sequence = parse(
            Format::Parallel,
            Timing::Metrical(480.into()),
            vec![
                vec![tempo(480, 250_000)],
                vec![tempo(0, 461_538), note(480, 60, 90)],
            ],
        )
        .unwrap();
        assert!((sequence.bpm.unwrap() - 130.0).abs() < 0.001);
        let sequence = parse(
            Format::SingleTrack,
            Timing::Metrical(480.into()),
            vec![vec![note(0, 60, 90), end(480)]],
        )
        .unwrap();
        assert_eq!(sequence.bpm, None);
        assert_eq!(sequence.notes[0].approach_seconds, -0.5);
    }

    #[test]
    fn malformed_midi_and_invalid_timing_return_errors() {
        assert!(MidiSequence::parse(b"not MIDI").is_err());
        assert!(
            parse(
                Format::SingleTrack,
                Timing::Metrical(0.into()),
                vec![vec![end(0)]]
            )
            .is_err()
        );
        assert!(
            parse(
                Format::SingleTrack,
                Timing::Metrical(480.into()),
                vec![vec![tempo(0, 0), end(0)]]
            )
            .is_err()
        );
    }
}
