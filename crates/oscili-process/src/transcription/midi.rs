use std::io::Write;

use midly::{
    Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind, num::u7,
};

use crate::{Error, midi::midi_delta};

use super::{PITCH_COUNT, PianoTranscription, pitch_index};

const PPQ: u16 = 960;
const TEMPO: u32 = 500_000;
const TICKS_PER_SECOND: f64 = PPQ as f64 * 1_000_000.0 / TEMPO as f64;

impl PianoTranscription {
    /// Serialize to a standard MIDI file, including note velocities and pedal control changes.
    pub fn write_midi(&self, writer: impl Write) -> Result<(), Error> {
        let end_tick = (self.duration_seconds * TICKS_PER_SECOND).ceil() as u64;
        let mut next_starts = [end_tick; PITCH_COUNT];
        let mut messages = Vec::new();
        for event in self.events.iter().rev() {
            let pitch = pitch_index(i64::from(event.pitch)).expect("validated Transkun pitch");
            let start = (event.start_seconds * TICKS_PER_SECOND).round() as u64;
            let end = ((event.end_seconds * TICKS_PER_SECOND).round() as u64)
                .max(start.saturating_add(1))
                .min(next_starts[pitch]);
            if end <= start {
                continue;
            }
            next_starts[pitch] = start;
            let velocity = u7::from(event.velocity);
            let key = u7::from(event.pitch.unsigned_abs());
            let (on, off) = if event.pitch < 0 {
                (
                    MidiMessage::Controller {
                        controller: key,
                        value: velocity,
                    },
                    MidiMessage::Controller {
                        controller: key,
                        value: 0.into(),
                    },
                )
            } else {
                (
                    MidiMessage::NoteOn { key, vel: velocity },
                    MidiMessage::NoteOff { key, vel: 0.into() },
                )
            };
            messages.push((start, true, on));
            messages.push((end, false, off));
        }
        // Release a note or pedal before the next onset at a shared tick.
        messages.sort_by_key(|&(tick, onset, _)| (tick, onset));
        let mut track = vec![
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::Tempo(TEMPO.into())),
            },
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Meta(MetaMessage::TrackName(b"Piano")),
            },
            TrackEvent {
                delta: 0.into(),
                kind: TrackEventKind::Midi {
                    channel: 0.into(),
                    message: MidiMessage::ProgramChange { program: 0.into() },
                },
            },
        ];
        let mut previous = 0;
        for (tick, _, message) in messages {
            track.push(TrackEvent {
                delta: midi_delta(tick - previous)?,
                kind: TrackEventKind::Midi {
                    channel: 0.into(),
                    message,
                },
            });
            previous = tick;
        }
        track.push(TrackEvent {
            delta: midi_delta(end_tick - previous)?,
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });
        let smf = Smf {
            header: Header::new(Format::SingleTrack, Timing::Metrical(PPQ.into())),
            tracks: vec![track],
        };
        smf.write_std(writer).map_err(Error::WriteMidi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PianoEvent;

    #[test]
    fn writes_velocities_pedals_and_retrigger_order_at_a_shared_tick() {
        let event = |pitch, velocity, start_seconds, end_seconds| PianoEvent {
            pitch,
            velocity,
            start_seconds,
            end_seconds,
        };
        let transcription = PianoTranscription {
            events: vec![
                event(-67, 127, 0.0, 2.0),
                event(60, 83, 0.5, 1.0),
                event(60, 59, 1.0, 1.5),
            ],
            duration_seconds: 3.0,
        };
        let mut bytes = Vec::new();
        transcription.write_midi(&mut bytes).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert_eq!(smf.header.timing, Timing::Metrical(PPQ.into()));
        let mut tick = 0;
        let mut messages = Vec::new();
        for event in &smf.tracks[0] {
            tick += event.delta.as_int();
            if let TrackEventKind::Midi { message, .. } = event.kind {
                messages.push((tick, message));
            }
        }
        assert_eq!(
            messages,
            [
                (0, MidiMessage::ProgramChange { program: 0.into() }),
                (
                    0,
                    MidiMessage::Controller {
                        controller: 67.into(),
                        value: 127.into()
                    }
                ),
                (
                    960,
                    MidiMessage::NoteOn {
                        key: 60.into(),
                        vel: 83.into()
                    }
                ),
                (
                    1920,
                    MidiMessage::NoteOff {
                        key: 60.into(),
                        vel: 0.into()
                    }
                ),
                (
                    1920,
                    MidiMessage::NoteOn {
                        key: 60.into(),
                        vel: 59.into()
                    }
                ),
                (
                    2880,
                    MidiMessage::NoteOff {
                        key: 60.into(),
                        vel: 0.into()
                    }
                ),
                (
                    3840,
                    MidiMessage::Controller {
                        controller: 67.into(),
                        value: 0.into()
                    }
                ),
            ]
        );
        assert_eq!(tick, 5760);
    }
}
