//! Native six-stem processing and companion MIDI creation.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, ErrorKind, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use eyre::{OptionExt, Result, WrapErr, ensure};
use ort::environment::Environment;
use tempfile::NamedTempFile;

use crate::{
    Audio, BeatDbnOptions, BsRoformer, ProgressReporter, ProgressTask, Tsumugi, TsumugiVelocity,
    analyze_song_sections,
    cli::{
        ProcessArgs,
        run::{default_threads, open_environment, stage_wav, validate_output},
    },
    midi::{MergedTempoMap, StemRouting, Transcription, merge_transcriptions},
    progress::with_spinner,
    session::pre_cuda_model_path,
    stem_loudness, track_beats, transcribe_drums, transcribe_piano,
};

/// Length of each offline stem loudness comparison, in quarter-note beats.
const LOUDNESS_INTERVAL_BEATS: f64 = 1.0;

#[derive(Clone, Copy)]
enum Transcriber {
    Piano,
    Drums,
    Tsumugi(&'static str),
}

const STEMS: [(&str, StemRouting, Transcriber); 6] = [
    ("piano", StemRouting::Piano, Transcriber::Piano),
    ("drums", StemRouting::Drums, Transcriber::Drums),
    (
        "guitar",
        StemRouting::ElectricGuitar,
        Transcriber::Tsumugi("tsumugi-guitar_v1_5.onnx"),
    ),
    (
        "vocals",
        StemRouting::VocalHarmony,
        Transcriber::Tsumugi("tsumugi-vocal_harmony_v1_5.onnx"),
    ),
    (
        "other",
        StemRouting::SynthLead,
        Transcriber::Tsumugi("tsumugi-other_v1_5.onnx"),
    ),
    (
        "bass",
        StemRouting::SynthBass,
        Transcriber::Tsumugi("tsumugi-bass_v2.onnx"),
    ),
];

struct Stem {
    name: &'static str,
    routing: StemRouting,
    transcriber: Transcriber,
    audio: PathBuf,
    raw_midi: PathBuf,
    velocity_midi: Option<PathBuf>,
}

/// Run the full song processing workflow and return the path to the published MIDI companion.
pub fn process_song(args: ProcessArgs, progress: &dyn ProgressReporter) -> Result<PathBuf> {
    let name = args.file.file_name().unwrap_or(args.file.as_os_str());
    // Preparation, separation, each stem, beats, sections, loudness, MIDI output, and optional cleanup.
    let total = progress.start(
        &format!("Process {}", name.to_string_lossy()),
        Some(STEMS.len() + 6 + usize::from(args.cleanup_stems)),
    );
    let preparation = progress.start("Prepare song audio", None);
    let input = args
        .file
        .canonicalize()
        .wrap_err_with(|| format!("resolve input song {}", args.file.display()))?;
    let basename = input.file_stem().ok_or_eyre("the song has no basename")?;
    let filename = input.file_name().ok_or_eyre("the song has no filename")?;
    let extension = input.extension().ok_or_eyre("the song has no extension")?;
    let directory = Path::new("songs").join(basename);
    fs::create_dir_all(&directory)?;
    let directory = directory.canonicalize()?;
    // Keep two invocations from reading or updating the same song's caches at once.
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(".process.lock"))?;
    lock.lock()?;

    let song = directory.join(filename);
    if !song.try_exists()? {
        let mut temporary = NamedTempFile::new_in(&directory)?;
        io::copy(&mut File::open(&input)?, &mut temporary)
            .wrap_err_with(|| format!("copy song to {}", song.display()))?;
        temporary.persist_noclobber(&song)?;
    }
    let destination = song.with_extension("mid");
    validate_output(&destination, &[&input, &song.canonicalize()?])?;

    let stems = song_stems(&directory, basename, extension);
    let audio = Audio::open(&song).wrap_err_with(|| format!("decode song {}", song.display()))?;
    let pipeline = Pipeline {
        models: &args.models_dir,
        environment: open_environment()?,
        threads: args.threads.unwrap_or_else(default_threads),
        progress,
    };
    preparation.finish();
    total.inc(1);
    pipeline.separate(&audio, &stems, &directory)?;
    total.inc(1);
    let bytes = pipeline.transcribe(&stems, &directory, &*total)?;

    let beats = track_beats(
        &audio,
        &pipeline.model("beat-this-final0.onnx")?,
        &pipeline.environment,
        pipeline.threads,
        &BeatDbnOptions::default(),
        progress,
    )?;
    let tempo = MergedTempoMap::from_beats(&beats.beats).map_err(eyre::Report::msg)?;
    total.inc(1);
    let sections = analyze_song_sections(
        &audio,
        &pipeline.model("songformer.onnx")?,
        &pipeline.environment,
        pipeline.threads,
        progress,
    )?;
    ensure!(!sections.is_empty(), "SongFormer returned no song sections");
    drop(audio);
    total.inc(1);

    let paths = stems.each_ref().map(|stem| stem.audio.as_path());
    let loudest = with_spinner(progress, "Measure stem loudness", || {
        stem_loudness::analyze(&paths, &tempo, LOUDNESS_INTERVAL_BEATS).map_err(eyre::Report::msg)
    })?;
    total.inc(1);
    with_spinner(progress, "Merge and write companion MIDI", || {
        let transcriptions: [_; STEMS.len()] = std::array::from_fn(|index| Transcription {
            bytes: &bytes[index],
            routing: stems[index].routing,
        });
        let merged = merge_transcriptions(&transcriptions, &sections, &tempo, &loudest)
            .map_err(eyre::Report::msg)?;
        save_midi(&directory, &destination, &merged)
    })?;
    total.inc(1);
    if args.cleanup_stems {
        with_spinner(progress, "Clean up stem caches", || {
            remove_stem_caches(&stems)
        })
        .wrap_err("stem cache cleanup failed after publishing the companion MIDI")?;
        total.inc(1);
    }
    total.finish();
    Ok(destination)
}

fn song_stems(directory: &Path, basename: &OsStr, extension: &OsStr) -> [Stem; STEMS.len()] {
    STEMS.map(|(name, routing, transcriber)| {
        let mut filename = OsString::from(basename);
        filename.push(format!("_({name})_BS-Roformer-SW.wav"));
        let wav = directory.join(filename);
        let legacy = wav.with_extension(extension);
        let audio = if !wav.is_file() && legacy.is_file() {
            legacy
        } else {
            wav
        };
        let raw_midi = match transcriber {
            Transcriber::Tsumugi(filename) => {
                // Include the checkpoint name so MIDI from previous variants stays out of this pass.
                let model = filename.trim_end_matches(".onnx");
                audio.with_extension(format!("{model}.mid"))
            }
            Transcriber::Piano => audio.with_extension("mid"),
            Transcriber::Drums => audio.with_extension("adtof-plus.mid"),
        };
        let velocity_midi = matches!(transcriber, Transcriber::Tsumugi(_))
            .then(|| raw_midi.with_extension("velocity.mid"));
        Stem {
            name,
            routing,
            transcriber,
            audio,
            raw_midi,
            velocity_midi,
        }
    })
}

fn remove_stem_caches(stems: &[Stem]) -> Result<()> {
    for stem in stems {
        // Remove derived caches before their sources so an interrupted cleanup can be retried.
        for path in stem
            .velocity_midi
            .iter()
            .chain([&stem.raw_midi, &stem.audio])
        {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .wrap_err_with(|| format!("delete stem cache {}", path.display()));
                }
            }
        }
    }
    Ok(())
}

struct Pipeline<'a> {
    models: &'a Path,
    environment: Environment,
    threads: NonZeroUsize,
    progress: &'a dyn ProgressReporter,
}

impl Pipeline<'_> {
    fn model(&self, filename: &str) -> Result<PathBuf> {
        let path = self.models.join(filename);
        ensure!(
            path.is_file() || pre_cuda_model_path(&path).is_some(),
            "missing ONNX model {}",
            path.display()
        );
        Ok(path)
    }

    fn separate(&self, audio: &Audio, stems: &[Stem; 6], directory: &Path) -> Result<()> {
        let missing: Vec<_> = stems.iter().filter(|stem| !stem.audio.is_file()).collect();
        if missing.is_empty() {
            return Ok(());
        }
        let model = self.model("BS-Roformer-SW.onnx")?;
        let mut separator = with_spinner(self.progress, "Load BS-Roformer-SW", || {
            BsRoformer::load(&model, &self.environment, self.threads)
        })?;
        let separated = separator.separate(audio, self.progress)?;
        let mut staged = Vec::new();
        for stem in separated {
            if let Some(destination) = missing.iter().find(|target| target.name == stem.name) {
                let file = stage_wav(directory, &stem.audio)
                    .wrap_err_with(|| format!("write stem {}", destination.audio.display()))?;
                staged.push((file, &destination.audio));
            }
        }
        for (file, path) in staged {
            file.persist_noclobber(path)
                .wrap_err_with(|| format!("publish stem {}", path.display()))?;
        }
        Ok(())
    }

    fn transcribe(
        &self,
        stems: &[Stem; 6],
        directory: &Path,
        total: &dyn ProgressTask,
    ) -> Result<[Vec<u8>; 6]> {
        let mut velocity_model = None;
        let mut transcriptions = std::array::from_fn(|_| Vec::new());
        for (stem, bytes) in stems.iter().zip(&mut transcriptions) {
            *bytes = self
                .transcribe_stem(stem, directory, &mut velocity_model)
                .wrap_err_with(|| format!("process {} stem", stem.name))?;
            total.inc(1);
        }
        Ok(transcriptions)
    }

    fn transcribe_stem(
        &self,
        stem: &Stem,
        directory: &Path,
        velocity_model: &mut Option<TsumugiVelocity>,
    ) -> Result<Vec<u8>> {
        let raw_midi = &stem.raw_midi;
        let velocity_midi = &stem.velocity_midi;
        let needs_transcription = !cache_is_current(raw_midi, &stem.audio)?;
        if !needs_transcription {
            match velocity_midi {
                None => return read_midi(raw_midi),
                Some(midi) if cache_is_current(midi, raw_midi)? => return read_midi(midi),
                Some(_) => {}
            }
        }

        let audio = Audio::open(&stem.audio)?;
        let raw = if needs_transcription {
            let raw = self.infer_midi(stem.transcriber, &audio)?;
            save_midi(directory, raw_midi, &raw)?;
            raw
        } else {
            read_midi(raw_midi)?
        };

        let Some(velocity_midi) = velocity_midi else {
            return Ok(raw);
        };

        if velocity_model.is_none() {
            let model = self.model("tsumugi-velocity.onnx")?;
            *velocity_model = Some(with_spinner(
                self.progress,
                "Load Tsumugi velocity model",
                || TsumugiVelocity::load(&model, &self.environment, self.threads),
            )?);
        }
        // Resolve the source stem class through the velocity model's metadata.
        let predicted = velocity_model
            .as_mut()
            .expect("velocity model loaded")
            .predict(&audio, &raw, stem.name, self.progress)?;
        save_midi(directory, velocity_midi, &predicted)?;
        Ok(predicted)
    }

    fn infer_midi(&self, transcriber: Transcriber, audio: &Audio) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        match transcriber {
            Transcriber::Piano => transcribe_piano(
                audio,
                &self.model("transkun-2.0.onnx")?,
                &self.environment,
                self.threads,
                self.progress,
            )?
            .write_midi(&mut bytes)?,
            Transcriber::Drums => transcribe_drums(
                audio,
                &self.model("mdx23c-drumsep.onnx")?,
                &self.model("adtof-plus.onnx")?,
                &self.environment,
                self.threads,
                self.progress,
            )?
            .write_midi(&mut bytes)?,
            Transcriber::Tsumugi(model) => {
                let path = self.model(model)?;
                let mut tsumugi = with_spinner(self.progress, "Load Tsumugi", || {
                    Tsumugi::load(&path, &self.environment, self.threads)
                })?;
                ensure!(
                    !tsumugi.predicts_velocity(),
                    "{} must be a transcription-only Tsumugi model",
                    path.display(),
                );
                tsumugi
                    .transcribe(audio, self.progress)?
                    .write_midi(&mut bytes)?;
            }
        }
        Ok(bytes)
    }
}

fn cache_is_current(cached: &Path, source: &Path) -> Result<bool> {
    match cached.metadata() {
        Ok(metadata) => {
            Ok(metadata.is_file() && metadata.modified()? >= source.metadata()?.modified()?)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).wrap_err_with(|| format!("inspect MIDI cache {}", cached.display()))
        }
    }
}

fn read_midi(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).wrap_err_with(|| format!("read MIDI {}", path.display()))
}

fn save_midi(directory: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    validate_output(path, &[])?;
    midly::Smf::parse(bytes).wrap_err_with(|| format!("validate MIDI {}", path.display()))?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary
        .persist(path)
        .wrap_err_with(|| format!("publish MIDI {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_the_stem_caches_used_by_the_pipeline() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path();
        let legacy_audio = directory.join("song.demo_(piano)_BS-Roformer-SW.flac");
        fs::write(&legacy_audio, b"legacy stem").unwrap();
        let stems = song_stems(directory, OsStr::new("song.demo"), OsStr::new("flac"));
        assert_eq!(stems[0].audio, legacy_audio);

        let mut caches = Vec::new();
        for stem in &stems {
            caches.extend([&stem.audio, &stem.raw_midi]);
            caches.extend(stem.velocity_midi.iter());
        }
        for path in &caches {
            fs::write(path, b"cache").unwrap();
        }
        let kept = [
            directory.join("song.demo.flac"),
            directory.join("song.demo.mid"),
            directory.join("song.demo_(piano)_BS-Roformer-SW.notes.mid"),
        ];
        for path in &kept {
            fs::write(path, b"keep").unwrap();
        }

        remove_stem_caches(&stems).unwrap();
        remove_stem_caches(&stems).unwrap();

        assert!(caches.iter().all(|path| !path.try_exists().unwrap()));
        for path in kept {
            assert_eq!(fs::read(path).unwrap(), b"keep");
        }
    }
}
