//! Equal-loudness envelope for ADTOF Plus drum velocities and cymbal classes.

use super::HOP;

const FRAME_SIZE: usize = 1024;
pub(super) const SILENCE_DB: f64 = -90.0;

// ReplayGain's 44.1 kHz coefficients as used by Essentia's EqualLoudness.
// https://github.com/MTG/essentia/blob/master/src/algorithms/filters/equalloudness.cpp
const YULEWALK_B: [f32; 11] = [
    0.054_186_564,
    -0.029_110_078,
    -0.008_487_094,
    -0.008_511_657,
    -0.008_349_909,
    0.022_452_932,
    -0.025_963_385,
    0.016_248_649,
    -0.002_408_790_4,
    0.006_746_137,
    -0.001_877_637_8,
];
const YULEWALK_A: [f32; 11] = [
    1.0,
    -3.478_459_6,
    6.363_178,
    -8.547_515,
    9.476_936,
    -8.814_987,
    6.854_015_4,
    -4.394_71,
    2.196_117,
    -0.751_043,
    0.131_493_18,
];
const HIGHPASS_B: [f32; 3] = [0.985_001_74, -1.970_003_5, 0.985_001_74];
const HIGHPASS_A: [f32; 3] = [1.0, -1.969_778_5, 0.970_228_5];

pub(super) fn frame_decibels(waveform: &[f32]) -> Vec<f64> {
    if waveform.is_empty() {
        return Vec::new();
    }

    // EqloudLoader adds a 6 dB preamp to the requested -3 dB ReplayGain.
    let gain = 10.0_f32.powf(3.0 / 20.0);
    let mut filtered: Vec<_> = waveform
        .iter()
        .map(|&sample| (sample * gain).clamp(-1.0, 1.0))
        .collect();
    filter(&mut filtered, &YULEWALK_B, &YULEWALK_A);
    filter(&mut filtered, &HIGHPASS_B, &HIGHPASS_A);

    let mut window = [0.0; FRAME_SIZE];
    for (coefficient, weight) in window.iter_mut().zip(apodize::hanning_iter(FRAME_SIZE)) {
        *coefficient = weight as f32;
    }
    let scale = 2.0 / window.iter().sum::<f32>();
    for weight in &mut window {
        *weight *= scale;
    }

    // FrameGenerator stops after the first frame that reaches the end.
    let frames = 1 + filtered.len().saturating_sub(FRAME_SIZE).div_ceil(HOP);
    (0..frames)
        .map(|frame| {
            let start = frame * HOP;
            let samples = &filtered[start..(start + FRAME_SIZE).min(filtered.len())];
            // Essentia's zero-phase Hann puts the second half first.
            let middle = samples.len().min(FRAME_SIZE / 2);
            let energy = samples[middle..]
                .iter()
                .zip(&window[middle..])
                .chain(samples[..middle].iter().zip(&window[..middle]))
                .map(|(&sample, &weight)| {
                    let windowed = sample * weight;
                    windowed * windowed
                })
                .sum::<f32>();
            let loudness = energy.powf(0.67);
            if loudness > 0.0 {
                10.0 * f64::from(loudness).log10()
            } else {
                SILENCE_DB
            }
        })
        .collect()
}

// Direct Form II transposed with normalized coefficients and one state per stem.
fn filter<const N: usize>(samples: &mut [f32], feedforward: &[f32; N], feedback: &[f32; N]) {
    let mut state = [0.0; N];
    for sample in samples {
        let input = *sample;
        let output = feedforward[0] * input + state[0];
        for i in 1..N {
            let next = (feedforward[i] * input - feedback[i] * output) + state[i];
            state[i - 1] = if next.is_subnormal() { 0.0 } else { next };
        }
        *sample = output;
    }
}
