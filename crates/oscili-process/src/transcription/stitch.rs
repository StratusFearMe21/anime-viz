use crate::Error;

use super::{PITCH_COUNT, PianoEvent, PianoTranscription, Window, pitch_index};

pub(super) struct ChunkEvent {
    pub pitch: i64,
    pub start: i64,
    pub end: i64,
    pub velocity: i64,
    pub timing: [f32; 2],
    pub has_onset: bool,
    pub has_offset: bool,
}

struct PendingEvent {
    event: PianoEvent,
    has_offset: bool,
}

pub(super) struct Stitcher {
    window: Window,
    duration_seconds: f64,
    start_frames: [i64; PITCH_COUNT],
    tracks: [Vec<PendingEvent>; PITCH_COUNT],
}

impl Stitcher {
    pub(super) fn new(window: Window, duration_seconds: f64) -> Self {
        Self {
            window,
            duration_seconds,
            start_frames: [(window.padding / window.hop_samples) as i64; PITCH_COUNT],
            tracks: [const { Vec::new() }; PITCH_COUNT],
        }
    }

    pub(super) fn start_frames(&self) -> &[i64; PITCH_COUNT] {
        &self.start_frames
    }

    pub(super) fn push_chunk(
        &mut self,
        chunk_start: f64,
        events: impl IntoIterator<Item = ChunkEvent>,
    ) -> Result<(), Error> {
        let frame_seconds = self.window.hop_samples as f64 / f64::from(self.window.sample_rate);
        let step_frames = (self.window.step_samples / self.window.hop_samples) as i64;
        let mut earliest_frames = self.start_frames;
        let mut end_seconds = [0.0_f64; PITCH_COUNT];
        let mut next_starts = [0; PITCH_COUNT];
        for raw in events {
            let index =
                pitch_index(raw.pitch).ok_or(Error::InvalidTranskunOutput("unknown pitch"))?;
            if raw.start < earliest_frames[index]
                || raw.end < raw.start
                || raw.end >= self.window.frame_count
            {
                return Err(Error::InvalidTranskunOutput(
                    "invalid or unsorted interval frames",
                ));
            }
            if !(0..=127).contains(&raw.velocity)
                || !raw.timing.iter().all(|value| (-0.5..=0.5).contains(value))
            {
                return Err(Error::InvalidTranskunOutput(
                    "velocity or timing refinement out of range",
                ));
            }
            earliest_frames[index] = raw.end;
            if raw.has_offset {
                next_starts[index] = (raw.end - step_frames).max(0);
            }

            // Refinements preserve the same-pitch interval order within a chunk.
            let start = ((raw.start as f64 + f64::from(raw.timing[0])) * frame_seconds)
                .max(end_seconds[index]);
            let end =
                ((raw.end as f64 + f64::from(raw.timing[1])) * frame_seconds).max(start + 1e-8);
            end_seconds[index] = end;
            let start_seconds = (chunk_start + start).max(0.0);
            if start_seconds >= self.duration_seconds {
                continue;
            }
            let event = PendingEvent {
                event: PianoEvent {
                    start_seconds,
                    end_seconds: (chunk_start + end).max(start_seconds),
                    pitch: raw.pitch as i8,
                    velocity: raw.velocity as u8,
                },
                has_offset: raw.has_offset,
            };

            let track = &mut self.tracks[index];
            if let Some(last) = track.last_mut()
                && event.event.start_seconds < last.event.end_seconds
            {
                if raw.has_onset {
                    *last = event;
                } else {
                    last.event.end_seconds = last.event.end_seconds.max(event.event.end_seconds);
                    last.has_offset = event.has_offset;
                }
            } else if raw.has_onset {
                track.push(event);
            }
        }

        self.start_frames = next_starts;
        Ok(())
    }

    pub(super) fn finish(self) -> PianoTranscription {
        let duration_seconds = self.duration_seconds;
        let mut events = Vec::new();
        for mut track in self.tracks {
            // Upstream retains the final event per pitch even if the offset
            // extends into the trailing padding. Bound it to the source audio.
            if let Some(last) = track.last_mut() {
                last.has_offset = true;
            }
            track.retain(|pending| pending.has_offset);
            track.sort_by(|a, b| event_order(&a.event, &b.event));
            for index in 0..track.len() {
                let clip_at = track
                    .get(index + 1)
                    .map_or(duration_seconds, |next| next.event.start_seconds);
                let mut event = track[index].event;
                event.end_seconds = event.end_seconds.min(clip_at);
                if event.start_seconds < event.end_seconds {
                    events.push(event);
                }
            }
        }
        events.sort_by(event_order);
        PianoTranscription {
            events,
            duration_seconds,
        }
    }
}

fn event_order(a: &PianoEvent, b: &PianoEvent) -> std::cmp::Ordering {
    a.start_seconds
        .total_cmp(&b.start_seconds)
        .then(a.end_seconds.total_cmp(&b.end_seconds))
        .then(a.pitch.cmp(&b.pitch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_per_pitch_starts_and_stitches_an_open_note_through_the_tail() {
        let window = Window {
            sample_rate: 100,
            chunk_samples: 800,
            hop_samples: 100,
            frame_count: 9,
            step_samples: 400,
            padding: 400,
        };
        let mut stitcher = Stitcher::new(window, 5.5);
        let event = |pitch, start, end, velocity, has_onset, has_offset| ChunkEvent {
            pitch,
            start,
            end,
            velocity,
            timing: [0.0; 2],
            has_onset,
            has_offset,
        };
        assert_eq!(stitcher.start_frames(), &[4; PITCH_COUNT]);
        stitcher
            .push_chunk(
                -4.0,
                [
                    event(-64, 4, 6, 100, true, true),
                    event(60, 5, 8, 80, true, false),
                ],
            )
            .unwrap();
        assert_eq!(stitcher.start_frames()[0], 2);
        assert_eq!(stitcher.start_frames()[pitch_index(60).unwrap()], 0);

        stitcher
            .push_chunk(0.0, [event(60, 0, 7, 100, false, true)])
            .unwrap();
        assert_eq!(stitcher.start_frames()[pitch_index(60).unwrap()], 3);
        stitcher
            .push_chunk(4.0, [event(60, 3, 4, 120, true, true)])
            .unwrap();
        let transcription = stitcher.finish();
        assert_eq!(transcription.duration_seconds(), 5.5);
        assert_eq!(
            transcription.events(),
            &[
                PianoEvent {
                    pitch: -64,
                    velocity: 100,
                    start_seconds: 0.0,
                    end_seconds: 2.0
                },
                PianoEvent {
                    pitch: 60,
                    velocity: 80,
                    start_seconds: 1.0,
                    end_seconds: 5.5
                },
            ]
        );
    }
}
