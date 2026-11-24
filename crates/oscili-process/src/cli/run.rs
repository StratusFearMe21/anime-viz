use std::{
    ffi::OsString,
    fs,
    io::{BufWriter, ErrorKind, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    slice,
    sync::Mutex,
    thread,
};

use crate::{
    Audio, BeatDbnOptions, BsRoformer, ProgressReporter, STEM_NAMES, analyze_song_sections,
    cli::{
        BeatsArgs, Command, PredictVelocityArgs, SectionsArgs, SeparateArgs, TranscribeArgs,
        TranscribeDrumsArgs,
    },
    infer_beats, predict_tsumugi_velocity,
    process::process_song,
    progress::with_spinner,
    session::pre_cuda_model_path,
    track_beats, transcribe_drums, transcribe_piano, transcribe_tsumugi,
};
use eyre::{OptionExt, Result, WrapErr, ensure};
use indicatif::MultiProgress;
use ort::environment::Environment;
use tempfile::NamedTempFile;
use tracing_subscriber::{Layer, filter::filter_fn, layer::SubscriberExt};

enum TranscriptionEngine {
    Transkun,
    Tsumugi,
}

/// Run a parsed processing command with diagnostics on stderr.
pub fn run(command: Command) -> Result<()> {
    let progress = MultiProgress::new();
    let diagnostic_progress = progress.clone();
    let diagnostics = tracing_subscriber::fmt::layer()
        .without_time()
        .with_target(false)
        .with_writer(move || ProgressWriter(diagnostic_progress.clone()))
        .with_filter(filter_fn(|metadata| {
            metadata.target().starts_with("oscili_process::")
        }));
    let subscriber = tracing_subscriber::registry().with(diagnostics);
    tracing::subscriber::with_default(subscriber, || match command {
        Command::Process(args) => {
            let destination = process_song(args, &progress)?;
            println!("Merged MIDI: {}", destination.display());
            Ok(())
        }
        Command::Transcribe(args) => transcribe(args, TranscriptionEngine::Transkun, &progress),
        Command::TranscribeTsumugi(args) => {
            transcribe(args, TranscriptionEngine::Tsumugi, &progress)
        }
        Command::PredictVelocity(args) => predict_velocity(args, &progress),
        Command::TranscribeDrums(args) => transcribe_drum_kit(args, &progress),
        Command::Sections(args) => sections(args, &progress),
        Command::Beats(args) => beats(args, &progress),
        Command::Separate(args) => separate(args, &progress),
    })
}

struct ProgressWriter(MultiProgress);

impl Write for ProgressWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.suspend(|| std::io::stderr().write(bytes))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

fn separate(args: SeparateArgs, progress: &dyn ProgressReporter) -> Result<()> {
    let basename = args
        .input
        .file_stem()
        .ok_or_eyre("input has no file stem")?;
    let input = args
        .input
        .canonicalize()
        .wrap_err_with(|| format!("resolve audio {}", args.input.display()))?;
    let destinations = STEM_NAMES.map(|name| {
        let mut filename = OsString::from(basename);
        filename.push(format!("_({name})_BS-Roformer-SW.wav"));
        args.output_dir.join(filename)
    });
    validate_inference_outputs(&destinations, &[&input], &[&args.model])?;

    let audio = Audio::open(&input)?;
    let environment = open_environment()?;
    let mut separator = with_spinner(progress, "Load BS-Roformer-SW", || {
        BsRoformer::load(
            &args.model,
            &environment,
            args.threads.unwrap_or_else(default_threads),
        )
    })?;
    let stems = separator.separate(&audio, progress)?;

    fs::create_dir_all(&args.output_dir)
        .wrap_err_with(|| format!("create output directory {}", args.output_dir.display()))?;
    let files = stems
        .iter()
        .zip(&destinations)
        .map(|(stem, path)| {
            stage_wav(&args.output_dir, &stem.audio)
                .wrap_err_with(|| format!("write {}", path.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    for (file, path) in files.into_iter().zip(destinations) {
        file.persist(&path)
            .wrap_err_with(|| format!("publish {}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}

fn transcribe(
    args: TranscribeArgs,
    engine: TranscriptionEngine,
    progress: &dyn ProgressReporter,
) -> Result<()> {
    let input = args
        .input
        .canonicalize()
        .wrap_err_with(|| format!("resolve audio {}", args.input.display()))?;
    validate_inference_outputs(slice::from_ref(&args.output), &[&input], &[&args.model])?;

    let audio = Audio::open(&input)?;
    let threads = args.threads.unwrap_or_else(default_threads);
    let environment = open_environment()?;
    match engine {
        TranscriptionEngine::Transkun => {
            let transcription =
                transcribe_piano(&audio, &args.model, &environment, threads, progress)?;
            publish_midi(&args.output, |writer| transcription.write_midi(writer))?;
        }
        TranscriptionEngine::Tsumugi => {
            let transcription =
                transcribe_tsumugi(&audio, &args.model, &environment, threads, progress)?;
            publish_midi(&args.output, |writer| transcription.write_midi(writer))?;
        }
    }
    Ok(())
}

fn transcribe_drum_kit(args: TranscribeDrumsArgs, progress: &dyn ProgressReporter) -> Result<()> {
    let input = args
        .input
        .canonicalize()
        .wrap_err_with(|| format!("resolve audio {}", args.input.display()))?;
    validate_inference_outputs(
        slice::from_ref(&args.output),
        &[&input],
        &[&args.drumsep_model, &args.adtof_model],
    )?;
    let audio = Audio::open(&input)?;
    let environment = open_environment()?;
    let transcription = transcribe_drums(
        &audio,
        &args.drumsep_model,
        &args.adtof_model,
        &environment,
        args.threads.unwrap_or_else(default_threads),
        progress,
    )?;
    publish_midi(&args.output, |writer| transcription.write_midi(writer))
}

fn predict_velocity(args: PredictVelocityArgs, progress: &dyn ProgressReporter) -> Result<()> {
    let input = args
        .input
        .canonicalize()
        .wrap_err_with(|| format!("resolve audio {}", args.input.display()))?;
    let midi = args
        .midi
        .canonicalize()
        .wrap_err_with(|| format!("resolve MIDI template {}", args.midi.display()))?;
    validate_inference_outputs(
        slice::from_ref(&args.output),
        &[&input, &midi],
        &[&args.model],
    )?;

    let audio = Audio::open(&input)?;
    let template =
        fs::read(&midi).wrap_err_with(|| format!("read MIDI template {}", midi.display()))?;
    let environment = open_environment()?;
    let updated = predict_tsumugi_velocity(
        &audio,
        &template,
        &args.stem,
        &args.model,
        &environment,
        args.threads.unwrap_or_else(default_threads),
        progress,
    )?;
    publish_midi(&args.output, |writer| {
        writer
            .write_all(&updated)
            .map_err(crate::Error::WriteVelocityMidi)
    })
}

fn sections(args: SectionsArgs, progress: &dyn ProgressReporter) -> Result<()> {
    let audio = Audio::open(&args.input)?;
    let environment = open_environment()?;
    let sections = analyze_song_sections(
        &audio,
        &args.model,
        &environment,
        args.threads.unwrap_or_else(default_threads),
        progress,
    )?;
    let value: Vec<_> = sections
        .into_iter()
        .map(|section| {
            serde_json::json!({
                "start": section.start,
                "end": section.end,
                "label": section.label,
            })
        })
        .collect();
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &value)?;
    writeln!(stdout)?;
    Ok(())
}

fn beats(args: BeatsArgs, progress: &dyn ProgressReporter) -> Result<()> {
    let audio = Audio::open(&args.input)?;
    let environment = open_environment()?;
    let threads = args.threads.unwrap_or_else(default_threads);
    let value = if args.logits {
        let logits = infer_beats(&audio, &args.model, &environment, threads, progress)?;
        serde_json::json!({
            "frame_rate": logits.frame_rate,
            "beat_logits": logits.beat_logits,
            "downbeat_logits": logits.downbeat_logits,
        })
    } else {
        let options = BeatDbnOptions {
            beats_per_bar: args.beats_per_bar,
            min_bpm: args.min_bpm,
            max_bpm: args.max_bpm,
            num_tempi: args.num_tempi,
            transition_lambda: args.transition_lambda,
            observation_lambda: args.observation_lambda,
            threshold: args.threshold,
            correct: args.correct,
        };
        let times = track_beats(
            &audio,
            &args.model,
            &environment,
            threads,
            &options,
            progress,
        )?;
        serde_json::json!({ "beats": times.beats, "downbeats": times.downbeats })
    };
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &value)?;
    writeln!(stdout)?;
    Ok(())
}

fn publish_midi(
    output: &Path,
    write: impl FnOnce(&mut BufWriter<&mut fs::File>) -> Result<(), crate::Error>,
) -> Result<()> {
    let directory = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(directory)
        .wrap_err_with(|| format!("create output directory {}", directory.display()))?;
    let mut file = NamedTempFile::new_in(directory)?;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        write(&mut writer)?;
        writer.flush()?;
    }
    file.persist(output)
        .wrap_err_with(|| format!("publish {}", output.display()))?;
    println!("{}", output.display());
    Ok(())
}

pub(crate) fn open_environment() -> Result<Environment> {
    // ort permits only one initialization, even after all job-local handles are dropped.
    static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = ENVIRONMENT
        .lock()
        .map_err(|_| eyre::eyre!("ONNX Runtime environment lock is poisoned"))?;
    if let Some(environment) = shared.as_ref() {
        return Ok(environment.clone());
    }

    let environment = ort::init()
        .with_name("oscili-process")
        .with_telemetry(false)
        .build()
        .wrap_err("initialize ONNX Runtime environment")?;
    *shared = Some(environment.clone());
    Ok(environment)
}

pub(crate) fn default_threads() -> NonZeroUsize {
    thread::available_parallelism()
        .unwrap_or(NonZeroUsize::MIN)
        .min(NonZeroUsize::new(8).unwrap())
}

fn validate_inference_outputs(
    outputs: &[PathBuf],
    inputs: &[&Path],
    models: &[&Path],
) -> Result<()> {
    // Discover each pair through the requested path before resolving symlinks.
    let mut model_inputs = Vec::new();
    for &model in models {
        let baseline = pre_cuda_model_path(model);
        match model.canonicalize() {
            Ok(path) => model_inputs.push(path),
            Err(error) if error.kind() == ErrorKind::NotFound && baseline.is_some() => {}
            Err(error) => {
                return Err(error).wrap_err_with(|| format!("resolve model {}", model.display()));
            }
        }
        if let Some(baseline) = baseline {
            model_inputs.push(
                baseline
                    .canonicalize()
                    .wrap_err_with(|| format!("resolve model {}", baseline.display()))?,
            );
        }
    }
    let mut protected = inputs.to_vec();
    protected.extend(model_inputs.iter().map(PathBuf::as_path));
    for output in outputs {
        validate_output(output, &protected)?;
    }
    Ok(())
}

pub(crate) fn validate_output(path: &Path, protected: &[&Path]) -> Result<()> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).wrap_err_with(|| format!("inspect {}", path.display())),
    };
    ensure!(
        metadata.is_file(),
        "output is not a regular file: {}",
        path.display()
    );
    let existing = path.canonicalize()?;
    ensure!(
        !protected.contains(&existing.as_path()),
        "output would overwrite an input: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn stage_wav(directory: &Path, audio: &Audio) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(directory)?;
    let mut writer = hound::WavWriter::new(
        BufWriter::new(file.as_file_mut()),
        hound::WavSpec {
            channels: audio.channels(),
            sample_rate: audio.sample_rate(),
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )?;
    for &sample in audio.samples() {
        writer.write_sample(sample)?;
    }
    writer.finalize()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use ort::AsPointer;

    use super::*;

    #[test]
    fn reuses_environment_after_a_worker_exits() -> Result<()> {
        let first = thread::spawn(open_environment).join().unwrap()?;
        let pointer = first.ptr();
        drop(first);

        let second = thread::spawn(open_environment).join().unwrap()?;
        assert_eq!(second.ptr(), pointer);
        Ok(())
    }
}
