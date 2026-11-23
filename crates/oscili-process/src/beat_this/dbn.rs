use crate::Error;

use super::BeatLogits;

/// Settings for Beat This!'s joint beat and downbeat DBN.
#[derive(Clone, Debug, PartialEq)]
pub struct BeatDbnOptions {
    /// Candidate bar lengths. Earlier entries win ties between meters.
    pub beats_per_bar: Vec<usize>,
    /// Tempo floor. Round the longest beat interval down to keep this bound.
    pub min_bpm: f64,
    /// Fastest tempo used to construct the frame-quantized state space.
    pub max_bpm: f64,
    /// Use logarithmically spaced intervals when the linear grid has more entries.
    pub num_tempi: usize,
    /// Larger values penalize tempo changes more heavily at beat boundaries.
    pub transition_lambda: f64,
    /// The first fraction `1 / observation_lambda` of each beat observes a peak.
    pub observation_lambda: usize,
    /// Trim leading and trailing activations below this value. Zero retains all frames.
    pub threshold: f64,
    /// Snap a beat to the strongest activation within its predicted beat region.
    pub correct: bool,
}

impl Default for BeatDbnOptions {
    fn default() -> Self {
        Self {
            beats_per_bar: vec![3, 4],
            min_bpm: 105.0,
            max_bpm: 215.0,
            num_tempi: 60,
            transition_lambda: 100.0,
            observation_lambda: 16,
            threshold: 0.0,
            correct: false,
        }
    }
}

/// Beat and downbeat timestamps in seconds from the start of the input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BeatTimes {
    pub beats: Vec<f64>,
    pub downbeats: Vec<f64>,
}

pub(super) fn decode(logits: &BeatLogits, options: &BeatDbnOptions) -> Result<BeatTimes, Error> {
    if logits.frame_rate == 0
        || logits.beat_logits.len() != logits.downbeat_logits.len()
        || logits
            .beat_logits
            .iter()
            .chain(&logits.downbeat_logits)
            .any(|logit| !logit.is_finite())
    {
        return Err(Error::InvalidBeatDbnLogits);
    }
    let fps = f64::from(logits.frame_rate);
    let intervals = intervals(options, fps)?;
    let activations: Vec<_> = logits
        .beat_logits
        .iter()
        .zip(&logits.downbeat_logits)
        .map(|(&beat, &downbeat)| activations(beat, downbeat))
        .collect();
    let (first, activations) = if options.threshold == 0.0 {
        (0, activations.as_slice())
    } else {
        let reaches_threshold = |frame: &[f64; 2]| frame[0].max(frame[1]) >= options.threshold;
        let last = activations.iter().rposition(reaches_threshold);
        // A threshold hit only at frame zero also gives an empty segment in madmom.
        let Some(last) = last.filter(|&last| last > 0) else {
            return Ok(BeatTimes::default());
        };
        let first = activations.iter().position(reaches_threshold).unwrap();
        (first, &activations[first..=last])
    };
    if activations.is_empty() {
        return Ok(BeatTimes::default());
    }
    let nonbeat_parts = (options.observation_lambda - 1) as f64;
    let observations: Vec<_> = activations
        .iter()
        .map(|&[beat, downbeat]| {
            [
                ((1.0 - (beat + downbeat)).max(0.0) / nonbeat_parts).ln(),
                beat.ln(),
                downbeat.ln(),
            ]
        })
        .collect();

    let grid = TempoGrid::new(&intervals, options.transition_lambda)?;
    let mut best = None;
    for &meter in &options.beats_per_bar {
        let emissions = grid.emissions(meter, options.observation_lambda)?;
        if let Some((score, path)) = grid.viterbi(&observations, meter, &emissions)?
            && best
                .as_ref()
                .is_none_or(|&(best_score, _, _)| score > best_score)
        {
            best = Some((score, path, emissions));
        }
    }
    Ok(
        best.map_or_else(BeatTimes::default, |(_, path, emissions)| {
            beat_times(
                &path,
                grid.states_per_beat(),
                &emissions,
                activations,
                first,
                fps,
                options.correct,
            )
        }),
    )
}

fn intervals(options: &BeatDbnOptions, fps: f64) -> Result<Vec<usize>, Error> {
    let invalid = Error::InvalidBeatDbnOptions;
    if options.beats_per_bar.is_empty() || options.beats_per_bar.contains(&0) {
        return Err(invalid("beats per bar must contain a positive bar length"));
    }
    if !options.min_bpm.is_finite()
        || !options.max_bpm.is_finite()
        || options.min_bpm <= 0.0
        || options.min_bpm > options.max_bpm
    {
        return Err(invalid("tempo bounds must satisfy 0 < min BPM <= max BPM"));
    }
    if options.num_tempi == 0 || options.observation_lambda < 2 {
        return Err(invalid(
            "num tempi must be positive and observation lambda must be at least 2",
        ));
    }
    if !options.transition_lambda.is_finite() || options.transition_lambda < 0.0 {
        return Err(invalid("transition lambda must be finite and nonnegative"));
    }
    if !(0.0..=1.0).contains(&options.threshold) {
        return Err(invalid("threshold must be in 0–1"));
    }
    let min = 60.0 * fps / options.max_bpm;
    let max = (60.0 * fps / options.min_bpm).floor();
    let min_frame = min.round_ties_even();
    if min_frame < 1.0 || min_frame > max {
        return Err(invalid(
            "tempo bounds must admit positive whole-frame beat intervals",
        ));
    }
    if max > f64::from(u32::MAX) {
        return Err(Error::BeatDbnTooLarge);
    }
    let (lo, hi) = (min_frame as usize, max as usize);
    let mut intervals = Vec::new();
    if hi - lo < options.num_tempi {
        intervals
            .try_reserve_exact(hi - lo + 1)
            .map_err(Error::AllocateBeatDbn)?;
        intervals.extend(lo..=hi);
        return Ok(intervals);
    }

    // Increase the spacing resolution until quantization leaves enough distinct tempi.
    let (start, end) = (min.log2(), max.log2());
    let mut count = options.num_tempi;
    intervals
        .try_reserve_exact(count)
        .map_err(Error::AllocateBeatDbn)?;
    while intervals.len() < options.num_tempi {
        intervals.clear();
        let step = (end - start) / count.saturating_sub(1).max(1) as f64;
        for index in 0..count {
            let power = if index > 0 && index == count - 1 {
                end
            } else {
                start + index as f64 * step
            };
            let interval = power.exp2().round_ties_even().clamp(min_frame, max) as usize;
            if intervals.last() != Some(&interval) {
                intervals.push(interval);
            }
        }
        count = count.checked_add(1).ok_or(Error::BeatDbnTooLarge)?;
    }
    Ok(intervals)
}

fn activations(beat: f32, downbeat: f32) -> [f64; 2] {
    const EPSILON: f64 = 1e-5;
    let probability = |logit: f32| {
        let sigmoid = 1.0 / (1.0 + (-f64::from(logit)).exp());
        sigmoid * (1.0 - EPSILON) + EPSILON / 2.0
    };
    let (beat, downbeat) = (probability(beat), probability(downbeat));
    [(beat - downbeat).max(EPSILON / 2.0), downbeat]
}

struct TempoGrid {
    offsets: Vec<usize>,
    // Incoming transitions at a beat boundary, indexed by destination tempo.
    incoming: Vec<Vec<(usize, f64)>>,
}

impl TempoGrid {
    fn new(intervals: &[usize], lambda: f64) -> Result<Self, Error> {
        let mut offsets = Vec::with_capacity(intervals.len() + 1);
        offsets.push(0_usize);
        for &interval in intervals {
            let end = offsets
                .last()
                .unwrap()
                .checked_add(interval)
                .ok_or(Error::BeatDbnTooLarge)?;
            if u32::try_from(end).is_err() {
                return Err(Error::BeatDbnTooLarge);
            }
            offsets.push(end);
        }
        let mut incoming = vec![Vec::new(); intervals.len()];
        let mut weights = vec![0.0; intervals.len()];
        for (from, &source) in intervals.iter().enumerate() {
            for (weight, &dest) in weights.iter_mut().zip(intervals) {
                *weight = (-lambda * (dest as f64 / source as f64 - 1.0).abs()).exp();
                if *weight <= f64::EPSILON {
                    *weight = 0.0;
                }
            }
            let total: f64 = weights.iter().sum();
            for (dest, &weight) in incoming.iter_mut().zip(&weights) {
                if weight > 0.0 {
                    dest.push((from, (weight / total).ln()));
                }
            }
        }
        Ok(Self { offsets, incoming })
    }

    fn states_per_beat(&self) -> usize {
        *self.offsets.last().unwrap()
    }

    fn emissions(&self, beats: usize, observation_lambda: usize) -> Result<Vec<usize>, Error> {
        let count = self
            .states_per_beat()
            .checked_mul(beats)
            .filter(|&count| u32::try_from(count).is_ok())
            .ok_or(Error::BeatDbnTooLarge)?;
        let mut emissions = filled(count, 0)?;
        let border = 1.0 / observation_lambda as f64;
        for (beat, states) in emissions
            .chunks_exact_mut(self.states_per_beat())
            .enumerate()
        {
            for bounds in self.offsets.windows(2) {
                let phases = &mut states[bounds[0]..bounds[1]];
                let step = 1.0 / phases.len() as f64;
                for (phase, emission) in phases.iter_mut().enumerate() {
                    let position = beat as f64 + phase as f64 * step;
                    if position.fract() < border {
                        *emission = if beat == 0 { 2 } else { 1 };
                    }
                }
            }
        }
        Ok(emissions)
    }

    fn viterbi(
        &self,
        observations: &[[f64; 3]],
        beats: usize,
        emissions: &[usize],
    ) -> Result<Option<(f64, Vec<usize>)>, Error> {
        let states = emissions.len();
        let stride = self.states_per_beat();
        let tempi = self.incoming.len();
        let boundaries = beats * tempi;
        // Only beat boundaries can have multiple predecessors.
        let mut links = filled(
            observations
                .len()
                .checked_mul(boundaries)
                .ok_or(Error::BeatDbnTooLarge)?,
            0_u32,
        )?;
        let mut previous = filled(states, (1.0 / states as f64).ln())?;
        let mut current = filled(states, f64::NEG_INFINITY)?;
        for (observation, frame_links) in
            observations.iter().zip(links.chunks_exact_mut(boundaries))
        {
            for (beat, beat_links) in frame_links.chunks_exact_mut(tempi).enumerate() {
                let base = beat * stride;
                let prev_base = beat.checked_sub(1).unwrap_or(beats - 1) * stride;
                for (tempo, link) in beat_links.iter_mut().enumerate() {
                    let start = base + self.offsets[tempo];
                    let end = base + self.offsets[tempo + 1];
                    let density = observation[emissions[start]];
                    let mut best = f64::NEG_INFINITY;
                    for &(from, weight) in &self.incoming[tempo] {
                        let source = prev_base + self.offsets[from + 1] - 1;
                        let score = previous[source] + weight + density;
                        if score > best {
                            best = score;
                            *link = source as u32;
                        }
                    }
                    current[start] = best;
                    for state in start + 1..end {
                        current[state] = previous[state - 1] + observation[emissions[state]];
                    }
                }
            }
            std::mem::swap(&mut current, &mut previous);
        }
        let mut state = 0;
        for (candidate, &score) in previous.iter().enumerate().skip(1) {
            if score > previous[state] {
                state = candidate;
            }
        }
        let score = previous[state];
        if !score.is_finite() {
            return Ok(None);
        }
        let mut path = filled(observations.len(), 0_usize)?;
        for (slot, frame_links) in path.iter_mut().zip(links.chunks_exact(boundaries)).rev() {
            *slot = state;
            let within_beat = state % stride;
            state = match self.offsets.binary_search(&within_beat) {
                Ok(tempo) => frame_links[state / stride * tempi + tempo] as usize,
                Err(_) => state - 1,
            };
        }
        Ok(Some((score, path)))
    }
}

fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, Error> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(len).map_err(Error::AllocateBeatDbn)?;
    vec.resize(len, value);
    Ok(vec)
}

fn beat_times(
    path: &[usize],
    stride: usize,
    emissions: &[usize],
    activations: &[[f64; 2]],
    first: usize,
    fps: f64,
    correct: bool,
) -> BeatTimes {
    let mut times = BeatTimes::default();
    let mut push = |frame: usize| {
        let seconds = (first + frame) as f64 / fps;
        times.beats.push(seconds);
        if path[frame] / stride == 0 {
            times.downbeats.push(seconds);
        }
    };
    if correct {
        let mut peak = None;
        for (frame, (&state, &[beat, downbeat])) in path.iter().zip(activations).enumerate() {
            if emissions[state] == 0 {
                if let Some((index, _)) = peak.take() {
                    push(index);
                }
            } else {
                let value = beat.max(downbeat);
                if peak.is_none_or(|(_, best)| value > best) {
                    peak = Some((frame, value));
                }
            }
        }
        if let Some((index, _)) = peak {
            push(index);
        }
    } else {
        for (index, pair) in path.windows(2).enumerate() {
            if pair[0] / stride != pair[1] / stride {
                push(index + 1);
            }
        }
    }
    times
}
