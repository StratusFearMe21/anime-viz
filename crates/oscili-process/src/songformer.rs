mod sections;
#[cfg(test)]
mod tests;

use std::{borrow::Cow, collections::BTreeMap, num::NonZeroUsize, path::Path};

use ort::{
    environment::Environment,
    session::{Session, SessionOutputs},
    value::{TensorElementType::Float32, TensorRef},
};

use crate::{
    Audio, Error, ProgressReporter,
    progress::with_spinner,
    session::{InferenceSession, SessionConfig, tensor_output, validate_outlets},
};

use self::sections::{Frame, decode_sections};

const SAMPLE_RATE: u32 = 24_000;
const MIN_SAMPLES: usize = 2160;
const FRAME_RATE: f64 = 8.333;
const CLASS_COUNT: usize = 128;
const LABEL_COUNT: usize = 8;

/// A labeled section on the original song timeline, in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct SongSection {
    pub start: f64,
    pub end: f64,
    pub label: String,
}

/// Analyze mono or stereo PCM with the default ONNX Runtime provider order.
/// Reports progress by completed analysis window.
pub fn analyze_song_sections(
    audio: &Audio,
    path: &Path,
    environment: &Environment,
    threads: NonZeroUsize,
    progress: &dyn ProgressReporter,
) -> Result<Vec<SongSection>, Error> {
    with_spinner(progress, "Load SongFormer", || {
        SongFormer::load(path, environment, threads)
    })?
    .analyze(audio, progress)
}

/// Reusable SongFormer inference and whole-song section decoding.
pub struct SongFormer {
    session: InferenceSession<Model>,
}

impl SongFormer {
    /// Load the graph exported by `tools/export_songformer_onnx.py` and its adjacent weights.
    /// Try CoreML on macOS, or CUDA and OpenVINO where available, before CPU.
    pub fn load(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::load(
                SessionConfig::new(path, environment, threads)?,
                Model::inspect,
            )?,
        })
    }

    /// Load the graph with the CPU execution provider.
    pub fn load_cpu(
        path: &Path,
        environment: &Environment,
        threads: NonZeroUsize,
    ) -> Result<Self, Error> {
        Self::from_session(SessionConfig::new(path, environment, threads)?.open_cpu()?)
    }

    /// Use an ONNX Runtime session with caller-selected providers and options.
    pub fn from_session(session: Session) -> Result<Self, Error> {
        Ok(Self {
            session: InferenceSession::from_session(session, Model::inspect)?,
        })
    }

    /// Return contiguous sections from time zero through the original audio duration.
    pub fn analyze(
        &mut self,
        audio: &Audio,
        progress: &dyn ProgressReporter,
    ) -> Result<Vec<SongSection>, Error> {
        let duration = audio.frames() as f64 / f64::from(audio.sample_rate());
        let audio = prepare_audio(audio)?;
        let model = self.session.model_ref();
        let class_ids = model.labels.each_ref().map(|(id, _)| *id);
        let window_samples = model.window_seconds * SAMPLE_RATE as usize;
        let hop_seconds = model.hop_seconds;
        let hop_samples = hop_seconds * SAMPLE_RATE as usize;
        let max_frames = (hop_seconds as f64 * FRAME_RATE).ceil() as usize;
        // Extend the final section over a tail that cannot produce a model frame.
        let total = audio.len().saturating_sub(MIN_SAMPLES) / hop_samples + 1;
        let mut frames = Vec::new();
        let task = progress.start("Analyze song sections with SongFormer", Some(total));
        for index in 0..total {
            let start = index * hop_samples;
            let end = start.saturating_add(window_samples).min(audio.len());
            let samples = &audio[start..end];
            let input = TensorRef::from_array_view(([1, samples.len()], samples))?;
            let start_frame = (index as f64 * hop_seconds as f64 * FRAME_RATE) as usize;
            self.session.run(
                index + 1,
                total,
                |session| {
                    let outputs = session.run(ort::inputs!["waveform" => &*input])?;
                    Ok(append_window(
                        &mut frames,
                        start_frame,
                        max_frames,
                        class_ids,
                        &outputs,
                    ))
                },
                |source| Error::SongFormerInference {
                    window: index + 1,
                    total,
                    source,
                },
            )??;
            task.inc(1);
        }
        let sections = decode_sections(&frames, duration, self.session.model_ref());
        task.finish();
        Ok(sections)
    }
}

#[derive(Eq, PartialEq)]
struct Model {
    revision: Option<String>,
    window_seconds: usize,
    hop_seconds: usize,
    labels: [(usize, String); LABEL_COUNT],
    local_maxima_radius: usize,
    edge_rules: bool,
}

impl Model {
    fn inspect(session: &Session) -> Result<Self, Error> {
        let invalid = Error::InvalidSongFormerModel;
        let metadata = session.metadata()?;
        let field = |name| metadata.custom(name).ok_or_else(|| invalid(name));
        let integer = |name| field(name)?.parse::<usize>().map_err(|_| invalid(name));
        if field("model_id")? != "ASLP-lab/SongFormer"
            || integer("sample_rate")? != SAMPLE_RATE as usize
            || integer("min_window_samples")? != MIN_SAMPLES
            || integer("local_window_seconds")? != 30
            || integer("dataset_id")? != 5
            || field("frame_rate")?.parse::<f64>().ok() != Some(FRAME_RATE)
        {
            return Err(invalid(
                "incompatible SongFormer waveform or class configuration",
            ));
        }
        let window_seconds = integer("window_seconds")?;
        let hop_seconds = integer("hop_seconds")?;
        if !(1..=420).contains(&window_seconds) || !(1..=window_seconds).contains(&hop_seconds) {
            return Err(invalid("invalid analysis window or hop duration"));
        }
        let filter = integer("local_maxima_filter_size")?;
        if filter == 0 || filter.is_multiple_of(2) {
            return Err(invalid("local maxima filter size must be positive and odd"));
        }
        let labels: BTreeMap<usize, String> =
            serde_json::from_str(&field("labels")?).map_err(Error::ParseSongFormerLabels)?;
        if labels
            .iter()
            .any(|(&id, label)| id >= CLASS_COUNT || label.trim().is_empty())
        {
            return Err(invalid("expected eight labeled output classes"));
        }
        let labels = labels
            .into_iter()
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| invalid("expected eight labeled output classes"))?;
        let edge_rules = field("rule_post_processing")?
            .parse::<bool>()
            .map_err(|_| invalid("rule_post_processing"))?;
        validate_outlets(
            session.inputs(),
            &[("waveform", Float32, &[1, -1])],
            invalid,
        )?;
        validate_outlets(
            session.outputs(),
            &[
                ("function_logits", Float32, &[1, -1, CLASS_COUNT as i64]),
                ("boundary_logits", Float32, &[1, -1]),
            ],
            invalid,
        )?;
        Ok(Self {
            revision: metadata.custom("revision"),
            window_seconds,
            hop_seconds,
            labels,
            local_maxima_radius: filter / 2,
            edge_rules,
        })
    }
}

fn prepare_audio(audio: &Audio) -> Result<Cow<'_, [f32]>, Error> {
    let mut mono = audio.mono_at_rate(SAMPLE_RATE)?;
    if mono.len() < MIN_SAMPLES {
        mono.to_mut().resize(MIN_SAMPLES, 0.0);
    }
    Ok(mono)
}

fn append_window(
    frames: &mut Vec<Frame>,
    start: usize,
    max_frames: usize,
    class_ids: [usize; LABEL_COUNT],
    outputs: &SessionOutputs<'_>,
) -> Result<(), Error> {
    let invalid = Error::InvalidSongFormerOutput;
    let (function_shape, functions) = tensor_output::<f32>(outputs, "function_logits", invalid)?;
    let (boundary_shape, boundaries) = tensor_output::<f32>(outputs, "boundary_logits", invalid)?;
    let count = boundaries.len();
    if count == 0
        || count > max_frames
        || **function_shape != [1, count as i64, CLASS_COUNT as i64]
        || **boundary_shape != [1, count as i64]
    {
        return Err(invalid("inconsistent section and boundary tensors"));
    }
    if start > frames.len() {
        return Err(invalid(
            "analysis windows leave a gap in the frame timeline",
        ));
    }
    let end = start.checked_add(count).ok_or(Error::AudioTooLarge)?;
    let additional = end.saturating_sub(frames.len());
    frames.try_reserve(additional)?;
    frames.resize_with(frames.len() + additional, Frame::default);
    for ((frame, function), &boundary) in frames[start..end]
        .iter_mut()
        .zip(functions.as_chunks::<CLASS_COUNT>().0)
        .zip(boundaries)
    {
        let scores = class_ids.map(|id| f64::from(function[id]));
        if !boundary.is_finite() || scores.iter().any(|score| !score.is_finite()) {
            return Err(invalid("nonfinite section or boundary logit"));
        }
        frame.push(scores, f64::from(boundary));
    }
    Ok(())
}
