//! CassetteMu's attack, pitch-change, overtone and isolated-vocal evidence.
use super::Event;
use crate::audio_decode::decode_file;
use bevy::math::Vec3A;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use serde::Deserialize;
use std::{collections::HashMap, f64::consts::TAU, path::Path, sync::Arc};

pub(super) struct Recording {
    mono: Vec<f32>,
    rate: f64,
    short: Vec<f32>,
    bass: Vec<f32>,
}

fn hann(count: usize) -> Vec<f32> {
    (0..count)
        .map(|i| (0.5 - 0.5 * (TAU * i as f64 / (count - 1) as f64).cos()) as f32)
        .collect()
}
fn frequency(pitch: u8) -> f64 {
    440. * 2f64.powf((f64::from(pitch) - 69.) / 12.)
}

impl Recording {
    pub fn load(path: &Path) -> Result<Self, String> {
        let pcm = decode_file(path)?;
        let rate = pcm.sample_rate.get() as usize;
        let step = (rate / 14000).max(1);
        let mut mono = Vec::with_capacity(pcm.data[0].len().div_ceil(step));
        for start in (0..pcm.data[0].len()).step_by(step) {
            let end = (start + step).min(pcm.data[0].len());
            let total: f32 = pcm.data.iter().flat_map(|c| &c[start..end]).sum();
            mono.push(total / ((end - start) * pcm.channels()) as f32);
        }
        let rate = rate as f64 / step as f64;
        Ok(Self {
            mono,
            rate,
            short: hann(((rate * 0.068) as usize).max(4)),
            bass: hann(((rate * 0.15) as usize).max(4)),
        })
    }
    pub fn duration(&self) -> f64 {
        self.mono.len() as f64 / self.rate
    }
    fn window(&self, pitch: u8) -> &[f32] {
        if frequency(pitch) < 155. {
            &self.bass
        } else {
            &self.short
        }
    }
    // Goertzel at the proposed fundamental and the neighboring bands.
    fn measure(&self, pitch: u8, at: f64) -> (f32, f32, f32) {
        let window = self.window(pitch);
        let f = frequency(pitch);
        let d = (f * 0.062).max(2.1 * self.rate / window.len() as f64);
        if f + d >= self.rate / 2. {
            return (0., 0., 0.);
        }
        let coeff = Vec3A::from_array(
            [f, (f - d).max(1.), f + d].map(|hz| (2. * (TAU * hz / self.rate).cos()) as f32),
        );
        let offset = (at * self.rate).round() as isize - (window.len() / 2) as isize;
        let mut prior = Vec3A::ZERO;
        let mut older = prior;
        let mut energy = 0.;
        for (i, w) in window.iter().enumerate() {
            let sample = self
                .mono
                .get((offset + i as isize) as usize)
                .copied()
                .unwrap_or(0.)
                * w;
            let next = Vec3A::splat(sample) + coeff * prior - older;
            older = prior;
            prior = next;
            energy += sample * sample;
        }
        let power = (prior * prior + older * older - coeff * prior * older).max(Vec3A::ZERO);
        let n = (window.len() - 1) as f32;
        (
            power.x.sqrt() * 4. / n,
            power.y.max(power.z).sqrt() * 4. / n,
            (energy / (0.375 * n)).sqrt(),
        )
    }
    pub fn attack(&self, n: &Event) -> bool {
        let (p, neighbor, rms) =
            self.measure(n.pitch, n.start + 0.055f64.min((n.end - n.start) * 0.5));
        if p < 0.00045 || p < rms * 0.25 || p < neighbor * 1.20 {
            return false;
        }
        p >= self
            .measure(
                n.pitch,
                n.start - self.window(n.pitch).len() as f64 / self.rate * 0.60,
            )
            .0
            * 1.45
    }
    // A missing kit hit needs a local transient in the relevant band. Compare
    // three short pre-hit windows against the strongest window around the attack.
    pub fn drum_attack(&self, pitch: u8, start: f64) -> bool {
        let kick = matches!(pitch, 35 | 36);
        let cutoff = match pitch {
            35 | 36 => 165.,
            42 | 44 | 46 | 49 | 51..=53 | 55 | 57 | 59 => 2200.,
            _ => 220.,
        };
        let alpha = (1. - (-TAU * cutoff / self.rate).exp()) as f32;
        let hop = (0.012 * self.rate).round().max(1.) as usize;
        let first = (start * self.rate).round() as isize - 6 * hop as isize;
        let mut low = 0.;
        let mut energy = [0.0f32; 10];
        for (bin, power) in energy.iter_mut().enumerate() {
            for i in 0..hop {
                let index = first + (bin * hop + i) as isize;
                let sample = self.mono.get(index as usize).copied().unwrap_or_default();
                low += alpha * (sample - low);
                let band = if kick { low } else { sample - low };
                *power += band * band;
            }
            *power /= hop as f32;
        }
        let before = (energy[1] + energy[2] + energy[3]) / 3.;
        let peak = energy[5..].iter().copied().fold(0., f32::max);
        peak > before * 1.65 + 0.000002
    }

    pub fn change(&self, a: &Event, b: &Event) -> bool {
        let end = a.end.min(b.start);
        let before = end - 0.075f64.min((end - a.start) * 0.5);
        let after = b.start + 0.075f64.min((b.end - b.start) * 0.5);
        let old = self.measure(a.pitch, before);
        let new = self.measure(b.pitch, after);
        [old, new]
            .iter()
            .all(|&(p, n, r)| p > 0.00045f32.max(r * 0.19) && p > n * 1.08)
            && old.0 > self.measure(b.pitch, before).0 * 1.25
            && new.0 > self.measure(a.pitch, after).0 * 1.25
    }
}

#[derive(Deserialize)]
pub(super) struct Contour {
    pub source_sha256: String,
    pub duration: f64,
    pub start: f64,
    pub rate: f64,
    pub energy_rate: f64,
    pub midi: Vec<f32>,
    pub energy: Vec<f32>,
}
impl Contour {
    pub fn valid(&self, hash: &str) -> bool {
        self.source_sha256 == hash
            && self.start == 0.
            && (1. ..=500.).contains(&self.rate)
            && (1. ..=500.).contains(&self.energy_rate)
            && self.duration > 0.
            && !self.midi.is_empty()
            && !self.energy.is_empty()
            && (self.midi.len() as f64 / self.rate - self.duration).abs() < 0.1
            && (self.energy.len() as f64 / self.energy_rate - self.duration).abs() < 0.1
            && self.midi.iter().all(|x| (0. ..128.).contains(x))
            && self.energy.iter().all(|&x| x.is_finite() && x >= 0.)
    }
    pub fn supports(&self, n: &Event) -> bool {
        [0.28, 0.68].into_iter().all(|phase| {
            let t = n.start + phase * (n.end - n.start);
            let idx = t * self.rate;
            let i = idx as usize;
            let Some(&a) = self.midi.get(i) else {
                return false;
            };
            let b = self.midi.get(i + 1).copied().unwrap_or(a);
            let pitch = if b > 0. && (a - b).abs() < 7. {
                a + (b - a) * idx.fract() as f32
            } else {
                a
            };
            let e = t * self.energy_rate;
            let j = e as usize;
            let left = self.energy.get(j).copied().unwrap_or(0.);
            let level =
                left + (self.energy.get(j + 1).copied().unwrap_or(left) - left) * e.fract() as f32;
            a > 0. && (pitch - n.pitch as f32).abs() <= 0.8 && level >= 0.12 * 0.12
        })
    }
}

pub(super) struct Harmonics<'a> {
    audio: &'a Recording,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    cache: HashMap<i64, Spectrum>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
}
const FFT_SIZE: usize = 4096;
impl<'a> Harmonics<'a> {
    pub fn new(audio: &'a Recording) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_SIZE);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self {
            audio,
            fft,
            window: hann(((audio.rate * 0.125) as usize).clamp(4, FFT_SIZE)),
            cache: HashMap::new(),
            buffer: vec![Complex32::default(); FFT_SIZE],
            scratch,
        }
    }
    fn spectrum(&mut self, t: f64) -> &Spectrum {
        let key = (t * 100.).round() as i64;
        if self.cache.len() >= 256 && !self.cache.contains_key(&key) {
            self.cache.clear();
        }
        self.cache.entry(key).or_insert_with(|| {
            let start =
                (key as f64 * self.audio.rate / 100.) as isize - (self.window.len() / 2) as isize;
            self.buffer.fill(Complex32::default());
            let mut energy = 0.;
            for (i, &w) in self.window.iter().enumerate() {
                let s = self
                    .audio
                    .mono
                    .get((start + i as isize) as usize)
                    .copied()
                    .unwrap_or(0.)
                    * w;
                self.buffer[i].re = s;
                energy += s * s;
            }
            self.fft
                .process_with_scratch(&mut self.buffer, &mut self.scratch);
            let n = (self.window.len() - 1) as f32;
            Spectrum {
                bins: self.buffer[..FFT_SIZE / 2]
                    .iter()
                    .map(|v| v.norm() * 4. / n)
                    .collect(),
                width: self.audio.rate / FFT_SIZE as f64,
                floor: 0.00045f32.max((energy / (0.375 * n)).sqrt() * 0.065),
            }
        })
    }
    pub fn supports(&mut self, n: &Event) -> bool {
        if n.end - n.start < 0.10 {
            return false;
        }
        let f = frequency(n.pitch);
        [0.22, 0.50, 0.78]
            .into_iter()
            .filter(|&phase| {
                let s = self.spectrum(n.start + phase * (n.end - n.start));
                let score = s.fit(f);
                score > 0.
                    && score > s.fit(f / 1.059463).max(s.fit(f * 1.059463)) * 1.12
                    && score > s.fit(f / 2.) * 0.85
            })
            .take(2)
            .count()
            == 2
    }
}
struct Spectrum {
    bins: Vec<f32>,
    width: f64,
    floor: f32,
}
impl Spectrum {
    fn amp(&self, hz: f64) -> f32 {
        let x = hz / self.width;
        let i = x as usize;
        if i + 1 >= self.bins.len() {
            return 0.;
        }
        self.bins[i] + (self.bins[i + 1] - self.bins[i]) * x.fract() as f32
    }
    fn fit(&self, hz: f64) -> f32 {
        [0.98, 1., 1.0204]
            .into_iter()
            .map(|tuning| {
                let f = hz * tuning;
                let mut score = 0.;
                let mut peaks = 0;
                let mut parity = 0u8;
                let mut low = false;
                for order in 1..=9 {
                    let center = f * order as f64;
                    let peak = self.amp(center);
                    let between = self.amp(center - 0.43 * f).max(self.amp(center + 0.43 * f));
                    if peak > self.floor && peak > between * 1.55 {
                        score += (peak - between) / (order as f32).sqrt();
                        peaks += 1;
                        parity |= 1 << (order % 2);
                        low |= order <= 3;
                    }
                }
                if peaks >= 3 && parity == 3 && low {
                    score
                } else {
                    0.
                }
            })
            .fold(0., f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn recording(f: impl Fn(f64) -> f64) -> Recording {
        let rate = 14700.;
        Recording {
            mono: (0..14700).map(|i| f(i as f64 / rate) as f32).collect(),
            rate,
            short: hann((rate * 0.068) as usize),
            bass: hann((rate * 0.15) as usize),
        }
    }
    fn note(pitch: u8, start: f64) -> Event {
        Event {
            pitch,
            start,
            end: start + 0.15,
            velocity: 100,
            instrument: "synth".into(),
        }
    }
    #[test]
    fn both_phrase_mixes_keep_a_sounding_run_but_only_adaptive_keeps_a_lone_attack() {
        use super::super::{Events, MixStrategy, SmartMixSettings, fuse};
        let sounding = [0.12, 0.28, 0.44, 0.80];
        let audio = recording(|t| {
            if sounding.iter().any(|s| (*s..*s + 0.105).contains(&t)) {
                0.15 * (TAU * 440. * t).sin()
            } else {
                0.
            }
        });
        let mut notes: Vec<_> = sounding.iter().map(|&t| note(69, t)).collect();
        notes[3].instrument = "piano".into();
        let mut silent = note(55, 0.62);
        silent.instrument = "bass".into();
        notes.insert(3, silent);
        let src = Events {
            notes,
            drums: vec![],
        };
        for (strategy, expected) in [(MixStrategy::Adaptive, 4), (MixStrategy::RiffFocus, 3)] {
            let result = fuse(
                &[(0, &src)],
                false,
                SmartMixSettings {
                    strategy,
                    ..Default::default()
                },
                Some(&audio),
                None,
            );
            assert_eq!(result.matched, 0);
            let starts: Vec<_> = result.notes.iter().map(|n| n.start).collect();
            assert_eq!(starts, sounding[..expected]);
            assert!(
                result
                    .notes
                    .iter()
                    .all(|n| n.pitch == 69 && &*n.instrument != "unclassified")
            );
        }
    }

    #[test]
    fn drum_fill_needs_two_other_families_a_missing_hit_and_a_transient() {
        use super::super::{Events, phrase};
        let audio = recording(|t| {
            if [0.1, 0.45, 0.7]
                .iter()
                .any(|s| (*s..*s + 0.065).contains(&t))
            {
                0.15 * (TAU * 80. * t).sin()
            } else {
                0.
            }
        });
        let kit = |hits: &[(u8, f64)]| Events {
            drums: hits.iter().map(|&(p, t)| note(p, t)).collect(),
            notes: vec![],
        };
        let primary = kit(&[(36, 0.1)]);
        let related = kit(&[(35, 0.7)]);
        let a = kit(&[(35, 0.105), (35, 0.45), (35, 0.7), (38, 0.84)]);
        let b = kit(&[(36, 0.108), (36, 0.46), (38, 0.845)]);
        let hits = phrase::drums(
            (3, &primary),
            &[(0, &a), (1, &b), (2, &related), (3, &primary)],
            &audio,
        );
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].pitch, hits[0].start), (36, 0.1));
        assert!((hits[1].start - 0.455).abs() < 1e-6);
        assert!(matches!(hits[1].pitch, 35 | 36));
    }

    #[test]
    fn pitched_attack_legato_change_and_missing_fundamental_have_distinct_evidence() {
        let tone = recording(|t| {
            if t < 0.25 {
                0.
            } else {
                0.02 * (TAU * t * if t < 0.5 { 440. } else { 523.25 }).sin()
            }
        });
        assert!(tone.attack(&note(69, 0.25)));
        assert!(!tone.attack(&note(69, 0.4)));
        assert!(tone.change(&note(69, 0.35), &note(72, 0.50)));
        let overtones = recording(|t| {
            [2, 3, 4, 7]
                .iter()
                .map(|h| 0.02 * (TAU * 220. * t * f64::from(*h)).sin())
                .sum()
        });
        let mut spectrum = Harmonics::new(&overtones);
        assert!(spectrum.supports(&note(57, 0.3)));
        assert!(!spectrum.supports(&note(58, 0.3)));
        assert!(!spectrum.supports(&note(45, 0.3)));
    }
}
