use std::collections::HashMap;

use midly::{
    BytemappedTrack, Format, MetaMessage, MidiMessage, SmfBytemap, Timing, TrackEventKind,
};

use crate::{Error, midi::TempoMap};

#[derive(Debug)]
pub(super) struct Note {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub pitch: u8,
    pub program: u8,
    pub is_drum: bool,
    pub velocity_byte: usize,
}

pub(super) fn notes(midi: &[u8]) -> Result<Vec<Note>, Error> {
    let smf = SmfBytemap::parse(midi).map_err(Error::ParseVelocityMidi)?;
    let timing = smf.header.timing;
    let sequential = smf.header.format == Format::Sequential;
    let shared_map = tempo_map(timing, if sequential { &[] } else { &smf.tracks })?;
    let mut offset = 0.0;
    let mut notes = Vec::new();
    for track in &smf.tracks {
        let track_map;
        let clock = if sequential {
            track_map = tempo_map(timing, std::slice::from_ref(track))?;
            &track_map
        } else {
            &shared_map
        };
        let end_tick = collect_notes(midi, track, clock, offset, &mut notes)?;
        if sequential {
            offset += clock.seconds_at(end_tick);
        }
    }
    notes.sort_unstable_by(|a, b| {
        a.start_seconds
            .total_cmp(&b.start_seconds)
            .then(a.velocity_byte.cmp(&b.velocity_byte))
    });
    Ok(notes)
}

fn collect_notes(
    midi: &[u8],
    track: &BytemappedTrack<'_>,
    tempo: &TempoMap,
    offset: f64,
    notes: &mut Vec<Note>,
) -> Result<u64, Error> {
    let mut port = 0;
    let mut programs = HashMap::new();
    let mut open: HashMap<_, Vec<(u64, usize)>> = HashMap::new();
    let mut end_tick = 0;
    for (tick, bytes, kind) in timed_events(track) {
        end_tick = tick;
        let (channel, message) = match kind {
            TrackEventKind::Midi { channel, message } => (channel.as_int(), message),
            TrackEventKind::Meta(MetaMessage::MidiPort(value)) => {
                port = value.as_int();
                continue;
            }
            _ => continue,
        };
        match message {
            MidiMessage::ProgramChange { program } => {
                programs.insert((port, channel), program.as_int());
            }
            MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                // Midly's bytemap ends at the velocity byte, with or without running status.
                let index = bytes.as_ptr().addr() - midi.as_ptr().addr() + bytes.len() - 1;
                if midi.get(index) != Some(&vel.as_int()) {
                    return Err(Error::InvalidVelocityMidi(
                        "could not locate a Note On velocity byte",
                    ));
                }
                open.entry((port, channel, key.as_int()))
                    .or_default()
                    .push((tick, index));
            }
            MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, .. } => {
                let key = (port, channel, key.as_int());
                if let Some(mut onsets) = open.remove(&key) {
                    // Match PrettyMIDI's treatment of overlapping same-key notes.
                    let earlier = onsets.partition_point(|&(start_tick, _)| start_tick < tick);
                    let end_seconds = offset + tempo.seconds_at(tick);
                    let program = programs.get(&(port, channel)).copied().unwrap_or(0);
                    notes.extend(
                        onsets
                            .drain(..earlier)
                            .map(|(start_tick, velocity_byte)| Note {
                                start_seconds: offset + tempo.seconds_at(start_tick),
                                end_seconds,
                                pitch: key.2,
                                program,
                                is_drum: channel == 9,
                                velocity_byte,
                            }),
                    );
                    if earlier > 0 && !onsets.is_empty() {
                        open.insert(key, onsets);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(end_tick)
}

fn timed_events<'track, 'midi>(
    track: &'track BytemappedTrack<'midi>,
) -> impl Iterator<Item = (u64, &'midi [u8], TrackEventKind<'midi>)> + 'track {
    let mut tick = 0_u64;
    track.iter().map(move |&(bytes, event)| {
        tick += u64::from(event.delta.as_int());
        (tick, bytes, event.kind)
    })
}

fn tempo_map(timing: Timing, tracks: &[BytemappedTrack<'_>]) -> Result<TempoMap, Error> {
    let mut changes: Vec<_> = tracks
        .iter()
        .flat_map(timed_events)
        .filter_map(|(tick, _, kind)| match kind {
            TrackEventKind::Meta(MetaMessage::Tempo(tempo)) => Some((tick, tempo)),
            _ => None,
        })
        .collect();
    changes.sort_by_key(|&(tick, _)| tick);
    TempoMap::new(timing, changes).map_err(Error::InvalidVelocityMidi)
}

#[cfg(test)]
mod tests {
    use midly::{Fps, Header, Smf, TrackEvent};

    use super::*;

    fn event(delta: u32, kind: TrackEventKind<'static>) -> TrackEvent<'static> {
        TrackEvent {
            delta: delta.into(),
            kind,
        }
    }

    fn note(delta: u32, channel: u8, key: u8, velocity: u8) -> TrackEvent<'static> {
        event(
            delta,
            TrackEventKind::Midi {
                channel: channel.into(),
                message: MidiMessage::NoteOn {
                    key: key.into(),
                    vel: velocity.into(),
                },
            },
        )
    }

    fn encode(format: Format, timing: Timing, tracks: Vec<Vec<TrackEvent<'static>>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        Smf {
            header: Header::new(format, timing),
            tracks,
        }
        .write_std(&mut bytes)
        .unwrap();
        bytes
    }

    #[test]
    fn finds_running_status_velocity_bytes_across_tempo_changes() {
        let bytes = encode(
            Format::Parallel,
            Timing::Metrical(1000.into()),
            vec![
                vec![
                    event(
                        1000,
                        TrackEventKind::Meta(MetaMessage::Tempo(1_000_000.into())),
                    ),
                    event(600, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
                ],
                vec![
                    event(
                        0,
                        TrackEventKind::Midi {
                            channel: 2.into(),
                            message: MidiMessage::ProgramChange { program: 27.into() },
                        },
                    ),
                    note(800, 2, 60, 90),
                    note(300, 2, 60, 100),
                    note(400, 2, 60, 0),
                    note(0, 9, 42, 70),
                    note(100, 9, 42, 0),
                    note(0, 2, 64, 50),
                    event(0, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
                ],
            ],
        );
        let queries = notes(&bytes).unwrap();
        assert_eq!(queries.len(), 3);
        let originals = queries
            .iter()
            .map(|note| bytes[note.velocity_byte])
            .collect::<Vec<_>>();
        assert_eq!(originals, [90, 100, 70]);
        assert_eq!(queries[0].start_seconds, 0.4);
        assert_eq!(queries[1].start_seconds, 0.6);
        assert_eq!(queries[0].end_seconds, 1.0);
        assert_eq!(queries[1].end_seconds, 1.0);
        assert_eq!(queries[1].program, 27);
        assert_eq!(queries[2].pitch, 42);
        assert!(queries[2].is_drum);
    }

    #[test]
    fn uses_sequential_track_offsets_and_smpte_clock() {
        let bytes = encode(
            Format::Sequential,
            Timing::Timecode(Fps::Fps25, 40),
            vec![
                vec![
                    event(
                        0,
                        TrackEventKind::Meta(MetaMessage::Tempo(1_000_000.into())),
                    ),
                    event(1000, TrackEventKind::Meta(MetaMessage::EndOfTrack)),
                ],
                vec![note(250, 0, 60, 80), note(500, 0, 60, 0)],
            ],
        );
        let queries = notes(&bytes).unwrap();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].start_seconds, 1.25);
        assert_eq!(queries[0].end_seconds, 1.75);
    }
}
