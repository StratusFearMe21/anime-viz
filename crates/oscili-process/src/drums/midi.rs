use std::io::Write;

use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

use crate::{Error, midi::midi_delta};

use super::DrumTranscription;

const PPQ: u16 = 960;
const TEMPO: u32 = 500_000;
const TICKS_PER_SECOND: f64 = PPQ as f64 * 1_000_000.0 / TEMPO as f64;
const DRUM_CHANNEL: u8 = 9;

impl DrumTranscription {
    /// Write a single General MIDI percussion track on channel 10.
    pub fn write_midi(&self, writer: impl Write) -> Result<(), Error> {
        let end_tick = (self.duration_seconds * TICKS_PER_SECOND).ceil() as u64;
        let mut messages = Vec::with_capacity(self.notes.len() * 2);
        for note in &self.notes {
            let start = (note.start_seconds * TICKS_PER_SECOND).round() as u64;
            let end = (note.end_seconds * TICKS_PER_SECOND).round() as u64;
            // Retain at least one tick for a note clipped at the end of the input.
            let start = start.min(end_tick - 1);
            let end = end.max(start + 1).min(end_tick);
            let key = note.pitch.into();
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
        // Release a hit before retriggering the same key at a shared tick.
        messages.sort_by_key(|&(tick, onset, _)| (tick, onset));
        let mut track = vec![
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::Tempo(TEMPO.into())),
            },
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::TrackName(b"Drums")),
            },
        ];
        let mut previous = 0;
        for (tick, _, message) in messages {
            track.push(TrackEvent {
                delta: midi_delta(tick - previous)?,
                kind: TrackEventKind::Midi {
                    channel: DRUM_CHANNEL.into(),
                    message,
                },
            });
            previous = tick;
        }
        track.push(TrackEvent {
            delta: midi_delta(end_tick - previous)?,
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });
        Smf {
            header: Header::new(Format::SingleTrack, Timing::Metrical(PPQ.into())),
            tracks: vec![track],
        }
        .write_std(writer)
        .map_err(Error::WriteDrumMidi)
    }
}
