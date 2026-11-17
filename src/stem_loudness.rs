//! Offline comparison of eligible stem K-weighted energy on the merged MIDI clock.

use std::{f64::consts::PI, path::Path};

use biquad::{Biquad, Coefficients, DirectForm2Transposed};
use rayon::prelude::*;
use symphonium::{DecodeConfig, DecodedAudioF32};

use crate::midi::{LoudestMoment, MERGED_PPQ, MergedTempoMap};

// Indices in process::STEM_MODELS: piano, guitar, other, bass (no drums or vocals).
// Keep original source indices so markers still target the correct MIDI tracks.
const LOUDNESS_STEM_INDICES: [usize; 4] = [0, 2, 4, 5];

struct StemEnergy {
    sums: Vec<f64>,
    sample_rate: f64,
    channels: usize,
    duration: f64,
}

/// BS.1770's shelving and RLB high-pass filters, with independent channel state.
/// Only frequency weighting is used: no logarithm, loudness gating or LUFS windows.
#[derive(Clone, Copy)]
struct KWeighting {
    shelf: DirectForm2Transposed<f64>,
    high_pass: DirectForm2Transposed<f64>,
}

impl KWeighting {
    fn new(sample_rate: f64) -> Result<Self, String> {
        // Rate-adapted design used by libebur128; at 48 kHz these reproduce the
        // coefficients in ITU-R BS.1770, Annex 1, Tables 1 and 2.
        // https://github.com/jiixyj/libebur128/blob/master/ebur128/ebur128.c
        const SHELF_HZ: f64 = 1681.974450955533;
        if !sample_rate.is_finite() || sample_rate <= 2.0 * SHELF_HZ {
            return Err("Sample rate is too low for K-weighting (minimum 3364 Hz)".into());
        }
        let k = (PI * SHELF_HZ / sample_rate).tan();
        let q = 0.7071752369554196;
        let high_gain = 10.0_f64.powf(3.999843853973347 / 20.0);
        let middle_gain = high_gain.powf(0.4996667741545416);
        let denominator = 1.0 + k / q + k * k;
        let shelf = DirectForm2Transposed::new(Coefficients {
            b0: (high_gain + middle_gain * k / q + k * k) / denominator,
            b1: 2.0 * (k * k - high_gain) / denominator,
            b2: (high_gain - middle_gain * k / q + k * k) / denominator,
            a1: 2.0 * (k * k - 1.0) / denominator,
            a2: (1.0 - k / q + k * k) / denominator,
        });
        let k = (PI * 38.13547087602444 / sample_rate).tan();
        let q = 0.5003270373238773;
        let denominator = 1.0 + k / q + k * k;
        let high_pass = DirectForm2Transposed::new(Coefficients {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: 2.0 * (k * k - 1.0) / denominator,
            a2: (1.0 - k / q + k * k) / denominator,
        });
        Ok(Self { shelf, high_pass })
    }

    fn filter(&mut self, sample: f64) -> f64 {
        self.high_pass.run(self.shelf.run(sample))
    }
}

/// Decode and summarize each eligible stem on a Rayon worker, discarding its
/// audio after analysis. Drum and vocal stems are never decoded or ranked.
pub fn analyze(
    paths: &[&Path; 6],
    tempo: &MergedTempoMap,
    interval_beats: f64,
) -> Result<Vec<LoudestMoment>, String> {
    if !interval_beats.is_finite() || interval_beats < 1.0 / f64::from(MERGED_PPQ) {
        return Err("Invalid stem loudness interval (minimum one MIDI tick)".into());
    }
    let summaries: Result<Vec<_>, String> = LOUDNESS_STEM_INDICES
        .par_iter()
        .map(|&index| {
            let path = paths[index];
            let probed = symphonium::probe_from_file(path, None)
                .map_err(|error| format!("Probe stem audio {}: {error}", path.display()))?;
            // Preserve native sample rate, gain, leading silence and channels.
            let audio = symphonium::decode_f32(
                probed,
                &DecodeConfig {
                    verify: true,
                    ..Default::default()
                },
                None,
                None,
                None,
            )
            .map_err(|error| format!("Decode stem audio {}: {error}", path.display()))?;
            summarize(&audio, tempo, interval_beats)
                .map_err(|error| format!("Analyze stem audio {}: {error}", path.display()))
        })
        .collect();
    Ok(rank_pairs(&summaries?, interval_beats, tempo))
}

fn summarize(
    audio: &DecodedAudioF32,
    tempo: &MergedTempoMap,
    interval_beats: f64,
) -> Result<StemEnergy, String> {
    let frames = audio.data.first().map_or(0, Vec::len);
    if frames == 0 || audio.data.iter().any(|channel| channel.len() != frames) {
        return Err("Empty or inconsistent audio channels".into());
    }
    let sample_rate = f64::from(audio.sample_rate.get());
    // Filter continuously from time zero; resetting at beat boundaries would
    // create artificial transients. Never share state between audio channels.
    let mut filters = vec![KWeighting::new(sample_rate)?; audio.channels()];
    let mut sums = Vec::new();
    loop {
        // Compute boundaries from absolute time instead of accumulating rounded
        // samples per beat. Include a partial last interval if it has samples.
        let start = tempo.seconds_at_beat(sums.len() as f64 * interval_beats);
        let end = tempo.seconds_at_beat((sums.len() + 1) as f64 * interval_beats);
        if (end - start) * sample_rate < 1.0 {
            return Err("Loudness interval is shorter than one audio sample".into());
        }
        let first = (start * sample_rate).round() as usize;
        if first >= frames {
            break;
        }
        let last = ((end * sample_rate).round() as usize).min(frames);
        let mut sum = 0.0;
        for (channel, filter) in audio.data.iter().zip(&mut filters) {
            for &sample in &channel[first..last] {
                if !sample.is_finite() {
                    return Err("Nonfinite audio sample".into());
                }
                let weighted = filter.filter(f64::from(sample));
                // Square each weighted channel before combining, retaining
                // stereo energy without cancellation or gain normalization.
                sum += weighted * weighted;
            }
        }
        sums.push(sum);
    }
    Ok(StemEnergy {
        sums,
        sample_rate,
        channels: audio.channels(),
        duration: frames as f64 / sample_rate,
    })
}

fn rank_pairs(
    stems: &[StemEnergy],
    interval_beats: f64,
    tempo: &MergedTempoMap,
) -> Vec<LoudestMoment> {
    let intervals = stems.iter().map(|stem| stem.sums.len()).max().unwrap_or(0);
    let duration = stems.iter().map(|stem| stem.duration).fold(0.0, f64::max);
    let mut changes = Vec::new();
    let mut previous = None;
    for index in 0..intervals {
        let start = tempo.seconds_at_beat(index as f64 * interval_beats);
        let end = tempo
            .seconds_at_beat((index + 1) as f64 * interval_beats)
            .min(duration);
        let energies: [f64; LOUDNESS_STEM_INDICES.len()] = std::array::from_fn(|i| {
            let stem = &stems[i];
            // Missing audio is silence. All stems use the full comparison
            // interval's duration, including padding and the final partial beat.
            let frames =
                ((end * stem.sample_rate).round() - (start * stem.sample_rate).round()).max(1.0);
            stem.sums.get(index).copied().unwrap_or(0.0) / (frames * stem.channels as f64)
        });
        // Compare linear K-weighted mean-square energy directly. Exact ties use
        // source stem order (piano, guitar, other, bass), including silence.
        let mut order: [usize; LOUDNESS_STEM_INDICES.len()] = std::array::from_fn(|i| i);
        order.sort_by(|&a, &b| energies[b].total_cmp(&energies[a]).then(a.cmp(&b)));
        let mut pair = [
            LOUDNESS_STEM_INDICES[order[0]],
            LOUDNESS_STEM_INDICES[order[1]],
        ];
        pair.sort_unstable();
        if previous != Some(pair) {
            changes.push(LoudestMoment {
                beat: index as f64 * interval_beats,
                stems: pair,
            });
            previous = Some(pair);
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn summarize(audio: &DecodedAudioF32, interval_seconds: f64) -> Result<StemEnergy, String> {
        super::summarize(
            audio,
            &MergedTempoMap::constant(120.0).unwrap(),
            interval_seconds * 2.0,
        )
    }

    fn rank_pairs(
        stems: &[StemEnergy],
        interval_beats: f64,
        interval_seconds: f64,
    ) -> Vec<LoudestMoment> {
        super::rank_pairs(
            stems,
            interval_beats,
            &MergedTempoMap::constant(60.0 * interval_beats / interval_seconds).unwrap(),
        )
    }

    fn audio(data: Vec<Vec<f32>>, rate: u32) -> DecodedAudioF32 {
        let rate = NonZeroU32::new(rate).unwrap();
        DecodedAudioF32::new(data, rate, rate)
    }

    fn tone(envelope: &[(f32, f64)], frequency: f64, rate: u32) -> DecodedAudioF32 {
        let samples = envelope
            .iter()
            .flat_map(|&(amplitude, seconds)| {
                std::iter::repeat_n(amplitude, (seconds * f64::from(rate)).round() as usize)
            })
            .enumerate()
            .map(|(index, amplitude)| {
                amplitude * (2.0 * PI * frequency * index as f64 / f64::from(rate)).sin() as f32
            })
            .collect();
        audio(vec![samples], rate)
    }

    fn stem(envelope: &[(f32, f64)]) -> DecodedAudioF32 {
        tone(envelope, 1000.0, 8000)
    }

    fn compare(data: [DecodedAudioF32; 6], interval_beats: f64) -> Vec<LoudestMoment> {
        let seconds = 0.5 * interval_beats;
        let summaries = LOUDNESS_STEM_INDICES
            .iter()
            .map(|&index| summarize(&data[index], seconds).unwrap())
            .collect::<Vec<_>>();
        rank_pairs(&summaries, interval_beats, seconds)
    }

    #[test]
    fn comparisons_follow_each_tracked_beat_through_tempo_changes() {
        let clock = MergedTempoMap::from_beats(&[0.0, 0.5, 0.8, 1.3]).unwrap();
        let data = [
            stem(&[(0.9, 0.8), (0.01, 0.6)]),
            stem(&[(1.0, 1.4)]),
            stem(&[(0.8, 0.5), (0.01, 0.9)]),
            stem(&[(1.0, 1.4)]),
            stem(&[(0.01, 0.5), (0.8, 0.9)]),
            stem(&[(0.01, 0.8), (0.9, 0.6)]),
        ];
        let summaries = LOUDNESS_STEM_INDICES
            .iter()
            .map(|&i| super::summarize(&data[i], &clock, 1.0).unwrap())
            .collect::<Vec<_>>();
        let changes = super::rank_pairs(&summaries, 1.0, &clock);
        assert_eq!(
            changes,
            vec![
                LoudestMoment {
                    beat: 0.0,
                    stems: [0, 2]
                },
                LoudestMoment {
                    beat: 1.0,
                    stems: [0, 4]
                },
                LoudestMoment {
                    beat: 2.0,
                    stems: [4, 5]
                },
            ]
        );
    }

    #[test]
    fn pair_changes_ignore_rank_swaps_and_include_the_partial_final_interval() {
        let amplitudes = [
            [0.8, 1.0, 0.7, 1.0, 0.1, 0.1],
            [0.7, 1.0, 0.8, 1.0, 0.1, 0.1],
            [0.7, 1.0, 0.1, 1.0, 0.8, 0.1],
            [0.1, 1.0, 0.1, 1.0, 0.8, 0.7],
        ];
        let stems = std::array::from_fn(|stem| {
            let envelope = amplitudes
                .iter()
                .zip([0.5, 0.5, 0.5, 0.1])
                .map(|(amplitudes, seconds)| (amplitudes[stem], seconds))
                .collect::<Vec<_>>();
            tone(&envelope, 1000.0, 8000)
        });
        assert_eq!(
            compare(stems, 1.0),
            [
                LoudestMoment {
                    beat: 0.0,
                    stems: [0, 2]
                },
                LoudestMoment {
                    beat: 2.0,
                    stems: [0, 4]
                },
                LoudestMoment {
                    beat: 3.0,
                    stems: [4, 5]
                },
            ]
        );
    }

    #[test]
    fn interval_is_adjustable_and_ranks_average_energy_instead_of_peaks() {
        let mut stems = std::array::from_fn(|_| stem(&[(0.0, 1.0)]));
        stems[0] = stem(&[(0.4, 1.0)]);
        stems[1] = stem(&[(1.0, 1.0)]); // Louder drums are excluded.
        stems[2] = stem(&[(0.8, 0.25), (0.0, 0.75)]);
        stems[3] = stem(&[(1.0, 1.0)]); // Louder vocals are excluded too.
        stems[4] = stem(&[(0.2, 1.0)]);
        stems[5].data[0][7999] = 1.0;
        assert_eq!(
            compare(stems.clone(), 0.5),
            [
                LoudestMoment {
                    beat: 0.0,
                    stems: [0, 2]
                },
                LoudestMoment {
                    beat: 0.5,
                    stems: [0, 4]
                },
            ]
        );
        assert_eq!(
            compare(stems, 2.0),
            [LoudestMoment {
                beat: 0.0,
                stems: [0, 2]
            }]
        );
    }

    #[test]
    fn stereo_energy_does_not_cancel_or_favor_higher_channel_counts() {
        let mut stems = std::array::from_fn(|_| stem(&[(0.0, 0.5)]));
        stems[0] = stem(&[(0.5, 0.5)]);
        let opposite = stems[0].data[0].iter().map(|&sample| -sample).collect();
        stems[0].data.push(opposite);
        stems[2] = stem(&[(0.4, 0.5)]);
        stems[4] = stem(&[(0.3, 0.5)]);
        stems[4].data.push(stems[4].data[0].clone());
        assert_eq!(
            compare(stems, 1.0),
            [LoudestMoment {
                beat: 0.0,
                stems: [0, 2]
            }]
        );
    }

    #[test]
    fn preserves_leading_silence_native_sample_rates_and_pads_short_stems() {
        let mut stems = std::array::from_fn(|_| stem(&[(0.0, 1.0)]));
        stems[0] = stem(&[(0.9, 0.5)]);
        stems[2] = stem(&[(0.4, 1.0)]);
        stems[4] = tone(&[(0.0, 0.5), (0.8, 0.5)], 1000.0, 16000);
        assert_eq!(
            compare(stems, 1.0),
            [
                LoudestMoment {
                    beat: 0.0,
                    stems: [0, 2]
                },
                LoudestMoment {
                    beat: 1.0,
                    stems: [2, 4]
                },
            ]
        );
    }

    #[test]
    fn ties_use_stem_order_and_rounded_tempo_does_not_create_an_empty_tail() {
        assert_eq!(
            compare(std::array::from_fn(|_| stem(&[(0.0, 1.0)])), 1.0),
            [LoudestMoment {
                beat: 0.0,
                stems: [0, 2]
            }]
        );
        // Four rounded-tempo beats end less than one sample before EOF.
        let stems = LOUDNESS_STEM_INDICES
            .into_iter()
            .map(|i| {
                summarize(
                    &audio(vec![vec![(i + 1) as f32 * 0.1; 24000]], 13000),
                    0.461538,
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rank_pairs(&stems, 1.0, 0.461538),
            [LoudestMoment {
                beat: 0.0,
                stems: [4, 5]
            }]
        );
    }

    #[test]
    fn drums_and_vocals_do_not_affect_analysis_or_the_comparison_duration() {
        let mut stems = std::array::from_fn(|_| stem(&[(0.0, 0.5)]));
        stems[0] = stem(&[(0.8, 0.5)]);
        stems[5] = stem(&[(0.7, 0.5)]);
        for excluded in [1, 3] {
            // A longer invalid excluded stem must neither fail analysis nor add intervals.
            let mut data = stems.clone();
            data[excluded] = audio(vec![vec![f32::NAN; 5000]], 1000);
            assert_eq!(
                compare(data, 1.0),
                [LoudestMoment {
                    beat: 0.0,
                    stems: [0, 5]
                }],
                "excluded stem {excluded}"
            );
        }
    }

    #[test]
    fn k_weighting_matches_the_itu_48khz_reference_response() {
        // Power gains calculated from BS.1770 Annex 1 Tables 1/2, independently
        // of the sample-rate adaptation above. Measure after filter settling.
        for (frequency, expected_gain) in [
            (20.0, 0.04703955675),
            (50.0, 0.40419840465),
            (100.0, 0.77028278284),
            (1000.0, 1.17427668895),
            (4000.0, 2.49344443354),
            (10000.0, 2.53622758770),
        ] {
            let summary = summarize(&tone(&[(0.5, 1.0)], frequency, 48000), 0.5).unwrap();
            let gain = summary.sums[1] / (24000.0 * 0.5_f64.powi(2) / 2.0);
            assert!(
                (gain - expected_gain).abs() < 1e-6,
                "{frequency} Hz: expected {expected_gain}, got {gain}"
            );
        }
    }

    #[test]
    fn frequency_weighting_changes_the_selected_pair_at_native_sample_rates() {
        for rate in [8000, 13000, 44100, 48000, 96000, 192000] {
            let mut stems = std::array::from_fn(|_| tone(&[(0.0, 0.5)], 1000.0, rate));
            // Raw energy would select piano and bass. K-weighting suppresses
            // the louder sub-bass and selects the two quieter midrange stems.
            stems[0] = tone(&[(0.5, 0.5)], 1000.0, rate);
            stems[2] = tone(&[(0.4, 0.5)], 1000.0, rate);
            stems[5] = tone(&[(0.9, 0.5)], 20.0, rate);
            assert_eq!(
                compare(stems, 1.0),
                [LoudestMoment {
                    beat: 0.0,
                    stems: [0, 2]
                }],
                "sample rate {rate}"
            );
        }
    }

    #[test]
    fn filtering_is_continuous_across_intervals_and_independent_per_channel() {
        let summary = summarize(&audio(vec![vec![0.5; 48000]], 48000), 0.25).unwrap();
        assert!(summary.sums[0] > 0.0); // Initial DC step produces a transient.
        assert!(summary.sums[1..].iter().all(|&sum| sum < 1e-12));

        let mono = tone(&[(0.4, 1.0)], 50.0, 48000);
        let mut stereo = mono.clone();
        stereo.data.push(mono.data[0].iter().map(|&s| -s).collect());
        let mono = summarize(&mono, 0.125).unwrap();
        let stereo = summarize(&stereo, 0.125).unwrap();
        for (mono, stereo) in mono.sums.iter().zip(&stereo.sums) {
            assert!((stereo / 2.0 - mono).abs() < 1e-10);
        }
    }

    #[test]
    fn rejects_invalid_intervals_empty_and_nonfinite_audio_and_missing_files() {
        let paths = [Path::new("/does-not-exist/oscili-stem.wav"); 6];
        for (tempo, interval) in [
            (500000, 0.0),
            (500000, -1.0),
            (500000, f64::NAN),
            (500000, f64::INFINITY),
            (500000, 0.0001),
        ] {
            assert!(
                analyze(
                    &paths,
                    &MergedTempoMap::constant(60_000_000.0 / f64::from(tempo)).unwrap(),
                    interval
                )
                .unwrap_err()
                .contains("Invalid")
            );
        }
        assert!(
            analyze(&paths, &MergedTempoMap::constant(120.0).unwrap(), 1.0)
                .unwrap_err()
                .contains("Probe stem audio")
        );
        assert!(summarize(&audio(vec![vec![]], 8000), 0.5).is_err());
        assert!(summarize(&audio(vec![vec![f32::NAN; 500]], 8000), 0.5).is_err());
        assert!(summarize(&audio(vec![vec![f32::INFINITY; 500]], 8000), 0.5).is_err());
        assert!(summarize(&audio(vec![vec![0.0; 500]], 8000), 0.0001).is_err());
        assert!(summarize(&audio(vec![vec![0.0; 500]], 1000), 0.5).is_err());
    }
}
