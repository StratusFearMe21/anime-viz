use ort::{
    session::{Session, SessionOutputs},
    value::{TensorElementType::Float32, TensorRef},
};

use crate::{
    Error,
    session::{InferenceSession, tensor_output, validate_outlets},
};

use super::{DrumNote, SAMPLE_RATE, STEMS};

const HOP: usize = 441;
const FPS: f64 = SAMPLE_RATE as f64 / HOP as f64;
const PITCHES: [u8; STEMS.len()] = [35, 38, 47, 42, 49];
const THRESHOLDS: [f32; STEMS.len()] = [0.22, 0.24, 0.32, 0.22, 0.30];
const TOMS: usize = 2;
const HI_HAT: usize = 3;
const CYMBALS: usize = 4;
const ENERGY_FLOOR_DB: f64 = -90.0;

pub(super) fn inspect_model(session: &Session) -> Result<(), Error> {
    let invalid = Error::InvalidAdtofModel;
    let metadata = session.metadata()?;
    if metadata.custom("model").as_deref() != Some("adtof-frame-rnn") {
        return Err(invalid("expected model metadata of adtof-frame-rnn"));
    }
    for (key, expected) in [
        ("sample_rate", SAMPLE_RATE as usize),
        ("hop_samples", HOP),
        ("window_samples", 2048),
    ] {
        if metadata.custom(key).and_then(|text| text.parse().ok()) != Some(expected) {
            return Err(invalid(key));
        }
    }
    let pitches = metadata
        .custom("pitch_order")
        .ok_or_else(|| invalid("pitch_order"))?;
    let thresholds = metadata
        .custom("peak_thresholds")
        .ok_or_else(|| invalid("peak_thresholds"))?;
    if serde_json::from_str::<[u8; STEMS.len()]>(&pitches).ok() != Some(PITCHES) {
        return Err(invalid("unexpected pitch order"));
    }
    if serde_json::from_str::<[f32; STEMS.len()]>(&thresholds).ok() != Some(THRESHOLDS) {
        return Err(invalid("unexpected peak thresholds"));
    }
    validate_outlets(session.inputs(), &[("waveform", Float32, &[-1])], invalid)?;
    validate_outlets(
        session.outputs(),
        &[("activations", Float32, &[-1, STEMS.len() as i64])],
        invalid,
    )
}

pub(super) fn predict(
    session: &mut InferenceSession<()>,
    waveform: &[f32],
    stem: usize,
) -> Result<[Vec<usize>; STEMS.len()], Error> {
    with_activations(session, waveform, stem, |rows| pick_stem_peaks(rows, stem))
}

pub(super) fn with_activations<T>(
    session: &mut InferenceSession<()>,
    waveform: &[f32],
    stem: usize,
    read: impl Fn(&[[f32; STEMS.len()]]) -> T,
) -> Result<T, Error> {
    let input = TensorRef::from_array_view(([waveform.len()], waveform))?;
    session.run(
        stem + 1,
        STEMS.len(),
        |session| {
            let outputs = session.run(ort::inputs!["waveform" => &*input])?;
            Ok(activation_rows(&outputs, waveform.len() / HOP + 1).map(&read))
        },
        |source| Error::AdtofInference {
            stem: STEMS[stem],
            source,
        },
    )?
}

fn activation_rows<'a>(
    outputs: &'a SessionOutputs<'_>,
    frames: usize,
) -> Result<&'a [[f32; STEMS.len()]], Error> {
    let invalid = Error::InvalidAdtofOutput;
    let (shape, activations) = tensor_output::<f32>(outputs, "activations", invalid)?;
    if **shape != [frames as i64, STEMS.len() as i64] {
        return Err(invalid("unexpected activations shape"));
    }
    if activations.iter().any(|value| !(0.0..=1.0).contains(value)) {
        return Err(invalid("expected onset probabilities in 0–1"));
    }
    Ok(activations.as_chunks().0)
}

pub(super) fn pick_stem_peaks(
    rows: &[[f32; STEMS.len()]],
    stem: usize,
) -> [Vec<usize>; STEMS.len()] {
    std::array::from_fn(|class| {
        if class == stem || class == TOMS {
            let column: Vec<_> = rows.iter().map(|row| row[class]).collect();
            pick_peaks(&column, THRESHOLDS[class])
        } else {
            Vec::new()
        }
    })
}

fn pick_peaks(activations: &[f32], threshold: f32) -> Vec<usize> {
    if activations.is_empty() {
        return Vec::new();
    }
    // ADTOF subtracts an edge-padded 10-frame lookback and one-frame lookahead average.
    let last = activations.len() - 1;
    let scores: Vec<_> = activations
        .iter()
        .enumerate()
        .map(|(frame, &value)| {
            let average = (-10..=1)
                .map(|offset| activations[frame.saturating_add_signed(offset).min(last)] / 12.0)
                .sum::<f32>();
            (value - average).max(0.0)
        })
        .collect();

    let mut peaks = Vec::new();
    let mut best = None;
    let mut previous = 0;
    for (frame, &score) in scores.iter().enumerate() {
        let neighbors = &scores[frame.saturating_sub(2)..=frame.saturating_add(1).min(last)];
        if score < threshold || neighbors.iter().any(|&neighbor| neighbor > score) {
            continue;
        }
        if let Some((index, _)) = best
            && frame - previous > 2
        {
            peaks.push(index);
            best = None;
        }
        if best.is_none_or(|(_, value)| score > value) {
            best = Some((frame, score));
        }
        previous = frame;
    }
    if let Some((index, _)) = best {
        peaks.push(index);
    }
    peaks
}

pub(super) fn append_notes(
    notes: &mut Vec<DrumNote>,
    waveform: &[f32],
    peaks: [Vec<usize>; STEMS.len()],
    stem: usize,
    duration_seconds: f64,
) {
    if peaks.iter().all(Vec::is_empty) {
        return;
    }
    let energy = frame_energy(waveform);
    let loudest = energy.iter().copied().fold(ENERGY_FLOOR_DB, f64::max);
    for (class, frames) in peaks.into_iter().enumerate() {
        for (index, &frame) in frames.iter().enumerate() {
            let start = frame as f64 / FPS;
            if start >= duration_seconds {
                break;
            }
            let mut pitch = PITCHES[class];
            if matches!(class, HI_HAT | CYMBALS)
                && let Some(&next) = frames.get(index + 1)
            {
                let end = next.min(frame.saturating_add(15));
                let (quietest, strongest) = energy[frame..end].iter().fold(
                    (f64::INFINITY, 0.0_f64),
                    |(lo, hi), &sample| {
                        let level = sample - ENERGY_FLOOR_DB;
                        (lo.min(level), hi.max(level))
                    },
                );
                let sustained = quietest > 0.75 * strongest;
                pitch = match class {
                    HI_HAT if sustained => 46,
                    CYMBALS if !sustained => 51,
                    _ => pitch,
                };
            }
            notes.push(DrumNote {
                start_seconds: start,
                end_seconds: ((frame + 1) as f64 / FPS).min(duration_seconds),
                pitch,
                velocity: velocity(&energy, loudest, frame, stem < TOMS),
            });
        }
    }
}

fn frame_energy(waveform: &[f32]) -> Vec<f64> {
    const SIZE: usize = 1024;
    let mut hann_squared = [0.0; SIZE];
    for (squared, weight) in hann_squared.iter_mut().zip(apodize::hanning_iter(SIZE)) {
        *squared = weight * weight;
    }
    (0..=waveform.len() / HOP)
        .map(|frame| {
            let sum = waveform[frame * HOP..]
                .iter()
                .zip(&hann_squared)
                .map(|(&sample, &weight)| {
                    let sample = f64::from(sample);
                    weight * sample * sample
                })
                .sum::<f64>();
            (10.0 * (sum / SIZE as f64).log10()).max(ENERGY_FLOOR_DB)
        })
        .collect()
}

fn velocity(energy: &[f64], loudest: f64, frame: usize, use_log_curve: bool) -> u8 {
    if loudest <= ENERGY_FLOOR_DB {
        return 40;
    }
    let start = frame.saturating_sub(2);
    let end = (frame + 2).min(energy.len());
    let mut peak = start;
    for candidate in start + 1..end {
        if energy[candidate] > energy[peak] {
            peak = candidate;
        }
    }
    let local = energy[peak.saturating_sub(1)..(peak + 2).min(energy.len())]
        .iter()
        .copied()
        .fold(ENERGY_FLOOR_DB, f64::max);
    let normalized = (local - ENERGY_FLOOR_DB) / (loudest - ENERGY_FLOOR_DB);
    let mapped = if use_log_curve {
        normalized.clamp(0.33, 1.0).powf(1.75)
    } else {
        normalized
    };
    match (127.0 * mapped) as u8 {
        0 => 40,
        value => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtracts_baseline_and_combines_neighboring_peaks() {
        let mut activations = [0.1; 25];
        activations[2] = 0.8;
        activations[4] = 0.95;
        activations[17] = 0.9;
        assert_eq!(pick_peaks(&activations, 0.22), [4, 17]);
        assert!(pick_peaks(&[0.9; 20], 0.22).is_empty());
    }

    #[test]
    fn classifies_sustained_hi_hat_and_clips_the_final_note() {
        let waveform = vec![0.1; HOP * 30 + HOP / 2];
        let mut peaks = [const { Vec::new() }; STEMS.len()];
        peaks[HI_HAT] = vec![5, 30];
        let mut notes = Vec::new();
        append_notes(&mut notes, &waveform, peaks, HI_HAT, 0.305);
        assert_eq!(notes[0].pitch, 46);
        assert_eq!(notes[1].pitch, 42);
        assert_eq!(notes[1].end_seconds, 0.305);
        assert!(notes.iter().all(|note| (1..=127).contains(&note.velocity)));
    }
}
