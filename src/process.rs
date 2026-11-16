//! Offline stem transcription, velocity prediction, and companion MIDI creation.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{
    midi::{self, SongSection, StemRouting, Transcription},
    stem_loudness,
};

/// Length of each offline stem loudness comparison, in quarter-note beats.
const LOUDNESS_INTERVAL_BEATS: f64 = 1.0;

const STEM_MODELS: [(&str, Option<&str>); 6] = [
    ("piano", None),
    ("drums", None),
    ("guitar", Some("guitar_v1_5")),
    ("vocals", Some("vocal_harmony_v1_5")),
    ("other", Some("other_v1_5")),
    ("bass", Some("bass_v2")),
];

struct Stem {
    name: &'static str,
    model: Option<&'static str>,
    audio: PathBuf,
}

impl Stem {
    fn midi(&self) -> PathBuf {
        self.audio.with_extension("mid")
    }

    fn velocity_midi(&self) -> PathBuf {
        self.audio.with_extension("velocity.mid")
    }

    fn merge_midi(&self) -> PathBuf {
        if self.model.is_some() {
            self.velocity_midi()
        } else {
            self.midi()
        }
    }
}

pub fn process_song(file: &Path) -> Result<(), String> {
    let file = file
        .canonicalize()
        .map_err(|error| format!("Input song: {error}"))?;
    let file_stem = file.file_stem().ok_or("The song has no filename")?;
    let extension = file.extension().ok_or("The song has no file extension")?;
    let song_dir = Path::new("songs").join(file_stem);
    fs::create_dir_all(&song_dir).map_err(|error| error.to_string())?;
    let song_dir = song_dir.canonicalize().map_err(|error| error.to_string())?;
    let song = song_dir.join(file.file_name().ok_or("The song has no filename")?);
    if !song.exists() {
        fs::copy(&file, &song).map_err(|error| format!("Copy song: {error}"))?;
    }
    let stems: Vec<_> = STEM_MODELS
        .iter()
        .map(|&(name, model)| {
            let mut filename = OsString::from(file_stem);
            filename.push(format!("_({name})_BS-Roformer-SW."));
            filename.push(extension);
            Stem {
                name,
                model,
                audio: song_dir.join(filename),
            }
        })
        .collect();
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    let tsumugi = tools.join("tsumugi");
    if !tsumugi.join("pyproject.toml").is_file() {
        return Err(
            "Tsumugi is missing; run GIT_LFS_SKIP_SMUDGE=1 git submodule update --init --recursive"
                .into(),
        );
    }
    run_checked(
        Command::new("uv")
            .current_dir(&tsumugi)
            .args(["sync", "--locked"]),
        "Sync Tsumugi",
    )?;

    if stems.iter().any(|stem| !stem.audio.is_file()) {
        run_checked(
            Command::new("uvx")
                .args([
                    "--with",
                    "audioread",
                    "--from",
                    "audio-separator[gpu]",
                    "audio-separator",
                ])
                .arg(&song)
                .args(["--model_filename", "BS-Roformer-SW.ckpt", "--output_dir"])
                .arg(&song_dir),
            "Separate song stems",
        )?;
    }
    for stem in &stems {
        if !stem.audio.is_file() {
            return Err(format!(
                "Stem separation did not produce {}",
                stem.audio.display()
            ));
        }
        let needs_transcription = !stem.midi().is_file();
        if needs_transcription {
            let mut command = if let Some(model) = stem.model {
                let mut command = tsumugi_command(&tsumugi);
                command
                    .args([
                        "-m",
                        "instrument_agnostic_amt.amt.cli.infer",
                        "--type",
                        model,
                        "--audio",
                    ])
                    .arg(&stem.audio);
                command
            } else if stem.name == "piano" {
                let mut command = Command::new("uvx");
                command
                    .args([
                        "--with",
                        "setuptools==81.0.0",
                        "--python",
                        "3.11",
                        "transkun",
                    ])
                    .arg(&stem.audio);
                command
            } else {
                let mut command = Command::new("uvx");
                command
                    .args([
                        "--python",
                        "3.11",
                        "--torch-backend",
                        "auto",
                        "--prerelease",
                        "allow",
                        "--from",
                        "git+https://github.com/xavriley/adtof_plus_drum_transcription",
                        "adtof-transcribe",
                        "--audio_path",
                    ])
                    .arg(&stem.audio)
                    .arg("--no-input_is_mix");
                command
            };
            let output_flag = match stem.name {
                "piano" => None,
                "drums" => Some("--output_path"),
                _ => Some("--output-midi"),
            };
            produce_midi(
                &mut command,
                &stem.midi(),
                output_flag,
                &format!("Transcribe {}", stem.name),
            )?;
        }
        if stem.model.is_some() && (needs_transcription || !stem.velocity_midi().is_file()) {
            let mut command = tsumugi_command(&tsumugi);
            command
                .arg(tools.join("predict_stem_velocity.py"))
                .arg("--stem-name")
                .arg(stem.name)
                .arg("--audio")
                .arg(&stem.audio)
                .arg("--midi")
                .arg(stem.midi());
            produce_midi(
                &mut command,
                &stem.velocity_midi(),
                Some("--output-midi"),
                &format!("Predict {} velocity", stem.name),
            )?;
        }
    }
    let bytes: Vec<_> = stems
        .iter()
        .map(|stem| {
            fs::read(stem.merge_midi()).map_err(|error| format!("Read {} MIDI: {error}", stem.name))
        })
        .collect::<Result<_, _>>()?;
    let transcriptions: Vec<_> = stems
        .iter()
        .zip(&bytes)
        .map(|(stem, bytes)| Transcription {
            bytes,
            routing: match stem.name {
                "piano" => StemRouting::Piano,
                "drums" => StemRouting::Drums,
                "guitar" => StemRouting::ElectricGuitar,
                "vocals" => StemRouting::VocalHarmony,
                "bass" => StemRouting::SynthBass,
                "other" => StemRouting::SynthLead,
                _ => StemRouting::Preserve,
            },
        })
        .collect();
    let bpm = estimate_song_bpm(&tools, &song)?;
    let sections = analyze_song_sections(&tools, &song)?;
    println!(
        "Analyze piano, guitar, other and bass K-weighted energy ({LOUDNESS_INTERVAL_BEATS} beat intervals)..."
    );
    let paths: [&Path; 6] = std::array::from_fn(|i| stems[i].audio.as_path());
    let loudest =
        stem_loudness::analyze(&paths, midi::tempo_micros(bpm)?, LOUDNESS_INTERVAL_BEATS)?;
    let merged = midi::merge_transcriptions(&transcriptions, &sections, bpm, &loudest)?;
    let destination = song.with_extension("mid");
    fs::write(&destination, merged).map_err(|error| format!("Write merged MIDI: {error}"))?;
    println!("Merged MIDI: {}", destination.display());
    Ok(())
}

fn tsumugi_command(project: &Path) -> Command {
    let mut command = Command::new("uv");
    // Tsumugi is not an installed package; its modules and checkpoint cache use cwd.
    command
        .current_dir(project)
        .args(["run", "--locked", "--no-sync", "python"]);
    command
}

fn run_checked(command: &mut Command, operation: &str) -> Result<(), String> {
    println!("{operation}...");
    let status = command
        .status()
        .map_err(|error| format!("{operation}: {error}"))?;
    if !status.success() {
        return Err(format!("{operation} failed: {status}"));
    }
    Ok(())
}

fn produce_midi(
    command: &mut Command,
    destination: &Path,
    output_flag: Option<&str>,
    operation: &str,
) -> Result<(), String> {
    let temporary = destination.with_extension(format!("pending-{}.mid", std::process::id()));
    if let Some(flag) = output_flag {
        command.arg(flag);
    }
    command.arg(&temporary);
    if output_flag.is_none() {
        command.args(["--device", "cuda"]);
    }
    let result = (|| {
        run_checked(command, operation)?;
        let bytes = fs::read(&temporary)
            .map_err(|error| format!("{operation} produced no MIDI: {error}"))?;
        midly::Smf::parse(&bytes)
            .map_err(|error| format!("{operation} produced invalid MIDI: {error}"))?;
        fs::rename(&temporary, destination).map_err(|error| format!("Save {operation}: {error}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn analyze_song_sections(tools: &Path, song: &Path) -> Result<Vec<SongSection>, String> {
    let output = Command::new("uv")
        .arg("run")
        .arg("--project")
        .arg(tools)
        .args(["--extra", "xpu", "--locked", "python"])
        .arg(tools.join("mark_song_segments.py"))
        .arg(song)
        .arg("--json")
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("Failed to run SongFormer: {error}"))?;
    if !output.status.success() {
        return Err(format!("SongFormer exited with {}", output.status));
    }
    let sections: Vec<SongSection> = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("Invalid SongFormer JSON: {error}"))?;
    if sections.is_empty() {
        return Err("SongFormer returned no song sections".into());
    }
    Ok(sections)
}

fn estimate_song_bpm(tools: &Path, song: &Path) -> Result<f64, String> {
    let output = Command::new("uv")
        .arg("run")
        .arg("--project")
        .arg(tools)
        .args(["--extra", "xpu", "--locked", "python"])
        .arg(tools.join("estimate_bpm.py"))
        .arg(song)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("Failed to run Essentia: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Essentia BPM estimation exited with {}",
            output.status
        ));
    }
    #[derive(serde::Deserialize)]
    struct SongTempo {
        bpm: f64,
    }
    let tempo: SongTempo = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("Invalid Essentia BPM JSON: {error}"))?;
    if !tempo.bpm.is_finite() || tempo.bpm <= 0.0 {
        return Err("Essentia returned an invalid BPM".into());
    }
    println!("Essentia BPM: {:.3}", tempo.bpm);
    Ok(tempo.bpm)
}
