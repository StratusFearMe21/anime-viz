use super::{MIN_PITCH, PITCH_COUNT, TsumugiInstrument, TsumugiNote, Window};
use crate::Error;

pub(super) struct WindowNote {
    pub pitch: i64,
    pub slot: i64,
    pub begin: i64,
    pub end: i64,
    pub has_onset: bool,
    pub has_offset: bool,
    pub timing: [f32; 2],
    pub instrument: usize,
    pub velocity: u8,
}

struct Segment {
    start: usize,
    end: usize,
    has_onset: bool,
    has_offset: bool,
    instrument: usize,
    velocity: u8,
}

#[derive(Default)]
struct Track {
    last_closed_frame: i64,
    segments: Vec<Segment>,
}

pub(super) struct Stitcher {
    window: Window,
    audio_frames: usize,
    tracks: Vec<Track>,
}

impl Stitcher {
    pub(super) fn new(window: Window, audio_frames: usize) -> Result<Self, Error> {
        let mut tracks = Vec::new();
        tracks.try_reserve_exact(window.track_count())?;
        tracks.resize_with(window.track_count(), Track::default);
        Ok(Self {
            window,
            audio_frames,
            tracks,
        })
    }

    fn window_frame(&self, start: usize) -> i64 {
        (start as f64 / self.window.hop_samples as f64).round_ties_even() as i64
    }

    pub(super) fn start_frames(&self, start: usize, valid: usize, output: &mut [i64]) {
        let start_frame = self.window_frame(start);
        let last_valid = valid.div_ceil(self.window.hop_samples) as i64 - 1;
        for (slot, track) in output.iter_mut().zip(&self.tracks) {
            *slot = (track.last_closed_frame - start_frame).clamp(0, last_valid);
        }
    }

    pub(super) fn push(
        &mut self,
        start: usize,
        valid: usize,
        note: WindowNote,
    ) -> Result<(), Error> {
        let invalid = Error::InvalidTsumugiOutput;
        let hop = self.window.hop_samples;
        if !(MIN_PITCH..MIN_PITCH + PITCH_COUNT as i64).contains(&note.pitch)
            || !(0..self.window.pitch_slots as i64).contains(&note.slot)
            || note.begin < 0
            || note.end < note.begin
            || note.end >= valid.div_ceil(hop) as i64
            || !note
                .timing
                .iter()
                .all(|offset| (0.0..=1.0).contains(offset))
        {
            return Err(invalid(
                "invalid pitch, slot, interval or timing refinement",
            ));
        }

        let index =
            (note.pitch - MIN_PITCH) as usize * self.window.pitch_slots + note.slot as usize;
        let start_frame = self.window_frame(start);
        let track = &mut self.tracks[index];
        if note.has_offset {
            track.last_closed_frame = start_frame + note.end;
        }
        let sample = |frame: i64, offset| {
            ((frame as f64 + f64::from(offset)) * hop as f64).round_ties_even() as usize
        };
        let local_start = sample(note.begin, note.timing[0]);
        if local_start >= valid {
            return Ok(());
        }
        let begin = start + local_start;
        let end = start + sample(note.end, note.timing[1]).min(valid);
        track.segments.push(Segment {
            start: begin,
            end: end.max(begin + 1),
            has_onset: note.has_onset,
            has_offset: note.has_offset,
            instrument: note.instrument,
            velocity: note.velocity,
        });
        Ok(())
    }

    pub(super) fn finish(
        self,
        instruments: &[TsumugiInstrument],
        duration: f64,
    ) -> Vec<TsumugiNote> {
        let rate = f64::from(self.window.sample_rate);
        let merge_onset = (rate * 0.05).round_ties_even() as usize;
        let mut notes = Vec::new();
        for (index, track) in self.tracks.into_iter().enumerate() {
            let mut segments = track.segments;
            if let Some(last) = segments.last_mut() {
                last.has_offset = true;
            }
            segments.sort_by_key(|segment| (segment.start, segment.end));
            let mut segments = segments.into_iter();
            let Some(mut current) = segments.next() else {
                continue;
            };
            let mut emit = |segment: Segment| {
                // Refined times use the resampled clock, then clip to the input's exact duration.
                let start = segment.start as f64 / rate;
                let end = (segment.end.min(self.audio_frames) as f64 / rate).min(duration);
                if segment.has_offset && start < end {
                    notes.push(TsumugiNote {
                        start_seconds: start,
                        end_seconds: end,
                        pitch: (MIN_PITCH as usize + index / self.window.pitch_slots) as u8,
                        slot: index % self.window.pitch_slots,
                        instrument: instruments[segment.instrument],
                        velocity: segment.velocity,
                    });
                }
            };
            for next in segments {
                // Track continuity is pitch/slot-based, even when the instrument scores change.
                // Keep the onset segment's class and velocity when carrying its sustain forward.
                let continuation = !next.has_onset
                    && next.start <= current.end.saturating_add(self.window.hop_samples);
                if continuation || next.start - current.start <= merge_onset {
                    current.end = current.end.max(next.end);
                    current.has_offset = next.has_offset || (!continuation && current.has_offset);
                } else {
                    emit(current);
                    current = next;
                }
            }
            emit(current);
        }
        notes.sort_by(|left, right| {
            left.start_seconds
                .total_cmp(&right.start_seconds)
                .then_with(|| (left.pitch, left.slot).cmp(&(right.pitch, right.slot)))
        });
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stitches_a_sustain_and_keeps_the_onset_class_and_velocity() {
        let window = Window {
            sample_rate: 1000,
            chunk_samples: 200,
            hop_samples: 10,
            pitch_slots: 2,
        };
        let mut stitcher = Stitcher::new(window, 250).unwrap();
        let note = |begin, end, has_onset, has_offset, instrument, velocity| WindowNote {
            pitch: 60,
            slot: 1,
            begin,
            end,
            has_onset,
            has_offset,
            timing: [0.5, 0.5],
            instrument,
            velocity,
        };
        stitcher
            .push(0, 200, note(4, 19, true, false, 0, 79))
            .unwrap();
        stitcher
            .push(50, 200, note(0, 19, false, true, 1, 55))
            .unwrap();
        let mut starts = vec![0; window.track_count()];
        stitcher.start_frames(100, 150, &mut starts);
        assert_eq!(starts[(60 - MIN_PITCH as usize) * 2 + 1], 14);

        let guitar = TsumugiInstrument {
            name: "acoustic_guitar",
            program: 24,
        };
        let piano = TsumugiInstrument {
            name: "piano",
            program: 0,
        };
        let notes = stitcher.finish(&[guitar, piano], 0.244);
        assert_eq!(
            notes,
            [TsumugiNote {
                pitch: 60,
                slot: 1,
                instrument: guitar,
                velocity: 79,
                start_seconds: 0.045,
                end_seconds: 0.244,
            }]
        );
    }
}
