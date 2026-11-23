use std::{collections::BTreeMap, io::Write};

use midly::{
    Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind, num::u7,
};

use crate::{Error, midi::midi_delta};

use super::{TsumugiInstrument, TsumugiNote, TsumugiTranscription};

const PPQ: u16 = 1920;
const TEMPO: u32 = 500_000;
const TICKS_PER_SECOND: f64 = PPQ as f64 * 1_000_000.0 / TEMPO as f64;
const MELODIC_CHANNELS: [u8; 15] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15];

// Representative GM programs from the pinned Tsumugi instrument taxonomy.
const PROGRAMS: &[(&str, u8)] = &[
    ("accordion_family", 21),
    ("acoustic_bass", 32),
    ("acoustic_guitar", 24),
    ("brass", 56),
    ("choir", 52),
    ("chromatic_percussion", 8),
    ("distorted_guitar", 29),
    ("drums", 0),
    ("electric_bass", 33),
    ("electric_guitar_clean", 26),
    ("electric_guitar_muted", 28),
    ("electric_piano", 4),
    ("ethnic", 104),
    ("flute_pipe", 72),
    ("guitar_harmonics", 31),
    ("harmonica", 22),
    ("orchestra_hit", 55),
    ("orchestral_harp", 46),
    ("orchestral_woodwind", 68),
    ("organ", 16),
    ("percussive_fx", 112),
    ("piano", 0),
    ("pizzicato_strings", 45),
    ("plucked_keyboard", 6),
    ("sax", 64),
    ("slap_bass", 36),
    ("sound_fx", 120),
    ("strings", 40),
    ("synth_bass", 38),
    ("synth_fx", 96),
    ("synth_lead", 80),
    ("synth_pad", 88),
    ("timpani", 47),
    ("melody", 65),
    ("vocal_harmony", 65),
    ("wind_chimes", 124),
];

pub(super) fn instrument(name: &str) -> Option<TsumugiInstrument> {
    let &(name, program) = PROGRAMS.iter().find(|entry| entry.0 == name)?;
    Some(TsumugiInstrument { name, program })
}

impl TsumugiTranscription {
    /// Serialize a Standard MIDI File with a tempo track and one track per predicted instrument.
    /// Use additional MIDI ports when more than 15 melodic classes occur.
    pub fn write_midi(&self, writer: impl Write) -> Result<(), Error> {
        let end_tick = (self.duration_seconds * TICKS_PER_SECOND).ceil() as u64;
        let conductor = vec![
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::Tempo(TEMPO.into())),
            },
            TrackEvent {
                delta: midi_delta(end_tick)?,
                kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
            },
        ];
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for note in &self.notes {
            groups.entry(note.instrument).or_default().push(note);
        }
        let mut tracks = vec![conductor];
        let mut melodic = 0;
        for (instrument, notes) in groups {
            let (port, channel) = if instrument.is_percussion() {
                (0, 9)
            } else {
                let port = melodic / MELODIC_CHANNELS.len();
                let channel = MELODIC_CHANNELS[melodic % MELODIC_CHANNELS.len()];
                melodic += 1;
                (port as u8, channel)
            };
            tracks.push(instrument_track(
                instrument, notes, port, channel, end_tick,
            )?);
        }
        let smf = Smf {
            header: Header::new(Format::Parallel, Timing::Metrical(PPQ.into())),
            tracks,
        };
        smf.write_std(writer).map_err(Error::WriteTsumugiMidi)
    }
}

fn instrument_track(
    instrument: TsumugiInstrument,
    notes: Vec<&TsumugiNote>,
    port: u8,
    channel: u8,
    end_tick: u64,
) -> Result<Vec<TrackEvent<'static>>, Error> {
    let mut next_starts = [end_tick; 128];
    let mut messages = Vec::new();
    for note in notes.into_iter().rev() {
        // MIDI note-offs address a key, so same-key slots may not overlap on this channel.
        let next = &mut next_starts[usize::from(note.pitch)];
        let start = (note.start_seconds * TICKS_PER_SECOND).round() as u64;
        let end = ((note.end_seconds * TICKS_PER_SECOND).round() as u64)
            .max(start.saturating_add(1))
            .min(*next);
        if end <= start {
            continue;
        }
        *next = start;
        let key = u7::from(note.pitch);
        messages.push((
            start,
            true,
            MidiMessage::NoteOn {
                key,
                vel: note.velocity.into(),
            },
        ));
        messages.push((end, false, MidiMessage::NoteOff { key, vel: 0.into() }));
    }
    messages.sort_by_key(|&(tick, onset, _)| (tick, onset));
    let midi = |message| TrackEventKind::Midi {
        channel: channel.into(),
        message,
    };
    let mut track = vec![TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Meta(MetaMessage::TrackName(instrument.name.as_bytes())),
    }];
    if port != 0 {
        track.push(TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::MidiPort(port.into())),
        });
    }
    track.push(TrackEvent {
        delta: 0.into(),
        kind: midi(MidiMessage::ProgramChange {
            program: instrument.program.into(),
        }),
    });
    let mut previous = 0;
    for (tick, _, message) in messages {
        track.push(TrackEvent {
            delta: midi_delta(tick - previous)?,
            kind: midi(message),
        });
        previous = tick;
    }
    track.push(TrackEvent {
        delta: midi_delta(end_tick - previous)?,
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    Ok(track)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn puts_overflow_instruments_on_a_new_port_and_releases_keys_before_retriggering() {
        let note = |instrument, start_seconds, end_seconds, slot| TsumugiNote {
            instrument,
            start_seconds,
            end_seconds,
            slot,
            pitch: 60,
            velocity: 100,
        };
        let guitar = instrument("acoustic_guitar").unwrap();
        let mut notes: Vec<_> = PROGRAMS[..17]
            .iter()
            .map(|&(name, _)| note(instrument(name).unwrap(), 0.5, 1.5, 0))
            .collect();
        notes.push(note(guitar, 1.0, 2.0, 1));
        let transcription = TsumugiTranscription {
            notes,
            duration_seconds: 2.5,
        };
        let mut bytes = Vec::new();
        transcription.write_midi(&mut bytes).unwrap();
        let midi = Smf::parse(&bytes).unwrap();
        assert_eq!(midi.tracks.len(), 18);

        let mut channels = BTreeSet::new();
        for track in &midi.tracks[1..] {
            let mut port = 0;
            let mut name = b"".as_slice();
            let mut tick = 0;
            let mut retrigger = Vec::new();
            for event in track {
                tick += event.delta.as_int();
                match event.kind {
                    TrackEventKind::Meta(MetaMessage::TrackName(value)) => name = value,
                    TrackEventKind::Meta(MetaMessage::MidiPort(value)) => port = value.as_int(),
                    TrackEventKind::Midi { channel, message } => match message {
                        MidiMessage::ProgramChange { .. } => {
                            let channel = channel.as_int();
                            assert_eq!(channel == 9, name == b"drums");
                            assert!(channels.insert((port, channel)));
                        }
                        _ if name == b"acoustic_guitar" && tick == 3840 => retrigger.push(message),
                        _ => {}
                    },
                    _ => {}
                }
            }
            assert_eq!(tick, 9600);
            if name == b"acoustic_guitar" {
                assert!(matches!(
                    retrigger.as_slice(),
                    [MidiMessage::NoteOff { .. }, MidiMessage::NoteOn { .. }]
                ));
            }
        }
        assert_eq!(channels.len(), 17);
        assert!(channels.contains(&(1, 0)));
    }
}
