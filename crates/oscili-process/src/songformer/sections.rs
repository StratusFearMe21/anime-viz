use super::{FRAME_RATE, LABEL_COUNT, Model, SongSection};

#[derive(Default)]
pub(super) struct Frame {
    scores: [f64; LABEL_COUNT],
    boundary: f64,
    windows: u32,
}

impl Frame {
    pub(super) fn push(&mut self, scores: [f64; LABEL_COUNT], boundary: f64) {
        for (sum, score) in self.scores.iter_mut().zip(scores) {
            *sum += score;
        }
        self.boundary = boundary;
        self.windows += 1;
    }

    fn probabilities(&self) -> [f64; LABEL_COUNT] {
        let max = self
            .scores
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let weights = self
            .scores
            .map(|score| ((score - max) / f64::from(self.windows)).exp());
        let total: f64 = weights.iter().sum();
        weights.map(|weight| weight / total)
    }
}

pub(super) fn decode_sections(frames: &[Frame], duration: f64, model: &Model) -> Vec<SongSection> {
    let boundary_probs: Vec<_> = frames
        .iter()
        .map(|frame| 1.0 / (1.0 + (-frame.boundary).exp()))
        .collect();
    let peaks = boundary_peaks(&boundary_probs, model.local_maxima_radius);
    let mut sections = Vec::new();
    let mut start = 0;
    let seconds = |frame: usize| frame as f64 / FRAME_RATE;
    for end in peaks
        .filter(|&frame| frame != 0 && seconds(frame) < duration)
        .chain(std::iter::once(frames.len()))
    {
        let mut totals = [0.0; LABEL_COUNT];
        for frame in &frames[start..end] {
            for (total, probability) in totals.iter_mut().zip(frame.probabilities()) {
                *total += probability;
            }
        }
        // The metadata is sorted by class ID, matching argmax's first tie.
        let mut winner = 0;
        for index in 1..LABEL_COUNT {
            if totals[index] > totals[winner] {
                winner = index;
            }
        }
        sections.push(SongSection {
            start: seconds(start),
            end: seconds(end),
            label: model.labels[winner].1.clone(),
        });
        start = end;
    }
    if model.edge_rules {
        apply_edge_rules(&mut sections);
    }
    // Preserve source duration despite the final frame's coarse time grid.
    sections.last_mut().unwrap().end = duration;
    sections
}

// SongFormer's local-maxima filter followed by its 12-second peak picking.
// Upstream implementation adapted from MIT-licensed all-in-one:
// https://github.com/mir-aidj/all-in-one/blob/main/src/allin1/postprocessing/functional.py
fn boundary_peaks(probs: &[f64], radius: usize) -> impl Iterator<Item = usize> {
    let around = |index: usize, radius: usize| {
        index.saturating_sub(radius)
            ..index
                .saturating_add(radius)
                .saturating_add(1)
                .min(probs.len())
    };
    let maxima: Vec<_> = probs
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            if probs[around(index, radius)]
                .iter()
                .all(|&other| other <= value)
            {
                value
            } else {
                0.0
            }
        })
        .collect();
    let context = (12.0 * FRAME_RATE) as usize;
    (0..probs.len()).filter(move |&index| {
        let center = maxima[index];
        if center == 0.0 {
            return false;
        }
        let start = index.saturating_sub(context);
        let end = (index + context + 1).min(maxima.len());
        let neighborhood = &maxima[start..end];
        let (past, present_and_future) = neighborhood.split_at(index - start);
        let future = &present_and_future[1..];
        let baseline =
            (past.iter().sum::<f64>() + future.iter().sum::<f64>()) / (2 * context) as f64;
        center > baseline && neighborhood.iter().all(|&value| center >= value)
    })
}

fn apply_edge_rules(sections: &mut Vec<SongSection>) {
    // Upstream first absorbs sub-second edge sections, then joins matching labels
    // near the start and end. Equal labels in the middle keep their boundaries.
    while sections.len() > 1 && sections[0].end < 1.0 {
        sections.remove(0);
        sections[0].start = 0.0;
    }
    while let [.., _, last] = sections.as_slice() {
        if last.end - last.start >= 1.0 {
            break;
        }
        let end = last.end;
        sections.pop();
        sections.last_mut().unwrap().end = end;
    }
    while let [first, second, ..] = sections.as_slice() {
        if first.label != second.label || second.start > 10.0 {
            break;
        }
        let end = sections.remove(1).end;
        sections[0].end = end;
    }
    while let [.., previous, last] = sections.as_slice() {
        if previous.label != last.label || last.end - last.start > 10.0 {
            break;
        }
        let end = last.end;
        sections.pop();
        sections.last_mut().unwrap().end = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_averages_function_logits_and_keeps_the_latest_boundary() {
        let mut frame = Frame::default();
        let mut first = [0.0; LABEL_COUNT];
        first[1] = 4.0;
        frame.push(first, 3.0);
        let mut second = [0.0; LABEL_COUNT];
        second[2] = 3.0;
        frame.push(second, -1.0);

        let probs = frame.probabilities();
        assert!((probs[1] / probs[2] - 0.5_f64.exp()).abs() < 1e-12);
        assert_eq!(frame.boundary, -1.0);
    }

    #[test]
    fn peak_picker_suppresses_weaker_peaks_within_twelve_seconds_and_keeps_ties() {
        let mut probs = vec![0.1; 260];
        probs[5] = 0.9;
        probs[60] = 0.8;
        probs[150] = 0.85;
        probs[220] = 0.85;
        assert_eq!(boundary_peaks(&probs, 1).collect::<Vec<_>>(), [5, 150, 220]);
    }

    #[test]
    fn only_short_or_repeated_edge_sections_are_joined() {
        let mut sections = [
            (0.0, 0.5, "intro"),
            (0.5, 6.0, "verse"),
            (6.0, 20.0, "verse"),
            (20.0, 33.0, "chorus"),
            (33.0, 46.0, "chorus"),
            (46.0, 53.0, "chorus"),
            (53.0, 53.5, "outro"),
        ]
        .into_iter()
        .map(|(start, end, label)| SongSection {
            start,
            end,
            label: label.into(),
        })
        .collect::<Vec<_>>();

        apply_edge_rules(&mut sections);
        assert_eq!(
            sections
                .iter()
                .map(|s| (s.start, s.end, s.label.as_str()))
                .collect::<Vec<_>>(),
            [
                (0.0, 20.0, "verse"),
                (20.0, 33.0, "chorus"),
                (33.0, 53.5, "chorus")
            ]
        );
    }
}
