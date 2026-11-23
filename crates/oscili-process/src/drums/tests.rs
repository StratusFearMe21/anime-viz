use std::{
    collections::HashMap,
    env, fs,
    io::{BufWriter, Write},
    num::NonZeroUsize,
    path::PathBuf,
    process::Command,
};

use midly::{MetaMessage, MidiMessage, Smf, TrackEventKind};

use super::*;
use crate::{NoProgress, progress::tests::RecordingProgress};

#[test]
#[ignore = "requires both ONNX exports, the DrumSep checkpoint, upstream Python models and Essentia"]
fn matches_upstream_drum_models_on_bumper() -> Result<(), Box<dyn std::error::Error>> {
    let drumsep = env::var_os("OSCILI_DRUMSEP_ONNX").ok_or("set OSCILI_DRUMSEP_ONNX")?;
    let adtof = env::var_os("OSCILI_ADTOF_ONNX").ok_or("set OSCILI_ADTOF_ONNX")?;
    let model_dir =
        env::var_os("OSCILI_DRUMSEP_MODEL_DIR").ok_or("set OSCILI_DRUMSEP_MODEL_DIR")?;
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let audio = Audio::open(&tests.join("fixtures/bumper_drums.wav"))?;
    assert_eq!((audio.sample_rate(), audio.channels()), (SAMPLE_RATE, 2));

    let threads = std::thread::available_parallelism()
        .unwrap_or(NonZeroUsize::MIN)
        .min(NonZeroUsize::new(8).unwrap());
    let environment = ort::init()
        .with_name("oscili-drums-parity")
        .with_telemetry(false)
        .build()?;
    let mut model = DrumTranscriber::load_cpu(
        Path::new(&drumsep),
        Path::new(&adtof),
        &environment,
        threads,
    )?;
    let progress = RecordingProgress::default();
    let stems = drumsep::separate(&mut model.drumsep, &audio, &progress)?;
    let chunks = progress.0.borrow()[0].increments.len();
    assert!(chunks > 1, "drum fixture must exercise overlap blending");

    let work = tempfile::tempdir()?;
    // Both DrumSep implementations receive the same Rodio-decoded input.
    write_pcm(&work.path().join("input.f32"), audio.samples())?;
    for (name, pcm) in STEMS.into_iter().zip(&stems) {
        assert_eq!(pcm.len(), audio.frames(), "{name} stem length");
        write_pcm(&work.path().join(format!("native_{name}.f32")), pcm)?;
    }
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_DRUMS_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command.args(["run", "--python", "3.12", "--script"]);
        command
    };
    let output = python
        .arg(tests.join("drums_reference.py"))
        .arg(model_dir)
        .arg(work.path())
        .arg(threads.to_string())
        .env("NUMBA_CACHE_DIR", work.path().join("numba"))
        .output()?;
    assert!(
        output.status.success(),
        "upstream drum models exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let peaks: HashMap<String, [Vec<usize>; STEMS.len()]> =
        serde_json::from_slice(&fs::read(work.path().join("peaks.json"))?)?;
    let reference_notes: HashMap<String, Vec<(usize, u8, u8)>> =
        serde_json::from_slice(&fs::read(work.path().join("notes.json"))?)?;
    let mut hit_count = 0;
    let mut note_count = 0;
    let mut pitch_differences = 0;
    let mut velocity_differences = 0;
    let mut total_velocity_error = 0;
    let mut max_velocity_error = 0;
    for (index, (name, pcm)) in STEMS.into_iter().zip(stems).enumerate() {
        let reference = read_pcm(&work.path().join(format!("reference_{name}.f32")))?;
        compare_stem(name, &pcm, &reference);

        let reference = read_pcm(&work.path().join(format!("{name}_loudness.f32")))?;
        let levels = loudness::frame_decibels(&pcm);
        assert_eq!(levels.len(), reference.len(), "{name} Essentia frame count");
        let max_error = levels
            .iter()
            .zip(reference)
            .map(|(&actual, expected)| (actual - f64::from(expected)).abs())
            .fold(0.0_f64, f64::max);
        println!("{name} Essentia loudness max abs {max_error:.3e} dB");
        assert!(max_error <= 1e-3, "{name} Essentia loudness differs");

        let reference = read_pcm(&work.path().join(format!("{name}_activations.f32")))?;
        let picked = onsets::with_activations(&mut model.adtof, &pcm, index, |actual| {
            compare_activations(name, actual.as_flattened(), &reference);
            onsets::pick_stem_peaks(actual, index)
        })?;
        assert_eq!(Some(&picked), peaks.get(name), "{name} ADTOF onset frames");
        hit_count += picked.iter().map(Vec::len).sum::<usize>();
        let mut notes = Vec::new();
        let duration = pcm.len() as f64 / f64::from(SAMPLE_RATE);
        onsets::append_notes(&mut notes, &pcm, picked, index, duration);
        let expected = &reference_notes[name];
        assert_eq!(notes.len(), expected.len(), "{name} drum note count");
        for (actual, &(frame, pitch, velocity)) in notes.iter().zip(expected) {
            assert_eq!(actual.start_seconds, frame as f64 / 100.0, "{name} onset");
            let velocity_error = actual.velocity.abs_diff(velocity);
            pitch_differences += usize::from(actual.pitch != pitch);
            velocity_differences += usize::from(velocity_error != 0);
            total_velocity_error += usize::from(velocity_error);
            max_velocity_error = max_velocity_error.max(velocity_error);
        }
        note_count += notes.len();
    }
    assert!(
        hit_count >= 8,
        "fixture must produce a nontrivial transcription"
    );
    println!("Matched {hit_count} retained ADTOF onsets across all five stems.");
    assert!(note_count >= 8);
    let mean_velocity_error = total_velocity_error as f64 / note_count as f64;
    println!(
        "{note_count} notes compared with Essentia: {pitch_differences} pitch differences, {velocity_differences} velocity differences (mean {mean_velocity_error:.3}, max {max_velocity_error})"
    );
    assert_eq!((pitch_differences, velocity_differences), (0, 0));
    Ok(())
}

fn write_pcm(path: &Path, samples: &[f32]) -> std::io::Result<()> {
    let mut writer = BufWriter::new(fs::File::create(path)?);
    for sample in samples {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.flush()
}

fn read_pcm(path: &Path) -> std::io::Result<Vec<f32>> {
    let bytes = fs::read(path)?;
    let (samples, remainder) = bytes.as_chunks::<4>();
    assert!(remainder.is_empty(), "{} has a partial f32", path.display());
    Ok(samples.iter().copied().map(f32::from_le_bytes).collect())
}

fn compare_stem(name: &str, actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "{name} DrumSep sample count");
    let mut max_error = 0.0_f64;
    let mut squared_error = 0.0;
    let mut squared_reference = 0.0;
    for (&actual, &expected) in actual.iter().zip(expected) {
        let reference = f64::from(expected);
        let error = f64::from(actual) - reference;
        max_error = max_error.max(error.abs());
        squared_error += error * error;
        squared_reference += reference * reference;
    }
    assert!(
        squared_reference > 0.0,
        "{name} reference stem is silent or nonfinite"
    );
    let relative_rms = (squared_error / squared_reference).sqrt();
    println!("{name} DrumSep mono PCM max abs {max_error:.3e}, relative RMS {relative_rms:.3e}");
    assert!(
        max_error <= 1e-4 && relative_rms <= 1e-3,
        "{name} DrumSep waveform differs from upstream"
    );
}

fn compare_activations(name: &str, actual: &[f32], expected: &[f32]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{name} ADTOF activation count"
    );
    let mut max_error = 0.0_f32;
    for (index, (&actual, &reference)) in actual.iter().zip(expected).enumerate() {
        let error = (actual - reference).abs();
        assert!(
            error <= 2e-5 + 1e-4 * reference.abs(),
            "{name} ADTOF frame {}, class {} expected {reference:.6e}, got {actual:.6e}",
            index / STEMS.len(),
            index % STEMS.len(),
        );
        max_error = max_error.max(error);
    }
    println!("{name} ADTOF activations max abs {max_error:.3e}");
}

#[test]
fn writes_one_percussion_track_with_release_before_retrigger() {
    let make_note = |start_seconds, end_seconds, velocity| DrumNote {
        start_seconds,
        end_seconds,
        pitch: 47,
        velocity,
    };
    let transcription = DrumTranscription {
        notes: vec![make_note(0.02, 0.03, 80), make_note(0.03, 0.04, 100)],
        duration_seconds: 0.5,
    };
    let mut bytes = Vec::new();
    transcription.write_midi(&mut bytes).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(smf.tracks.len(), 1);
    let mut tick = 0;
    let mut hits = Vec::new();
    for event in &smf.tracks[0] {
        tick += event.delta.as_int();
        match event.kind {
            TrackEventKind::Midi { channel, message } => {
                assert_eq!(channel.as_int(), 9);
                hits.push((tick, message));
            }
            TrackEventKind::Meta(MetaMessage::EndOfTrack) => assert_eq!(tick, 960),
            _ => {}
        }
    }
    assert_eq!(
        hits,
        [
            (
                38,
                MidiMessage::NoteOn {
                    key: 47.into(),
                    vel: 80.into()
                }
            ),
            (
                58,
                MidiMessage::NoteOff {
                    key: 47.into(),
                    vel: 0.into()
                }
            ),
            (
                58,
                MidiMessage::NoteOn {
                    key: 47.into(),
                    vel: 100.into()
                }
            ),
            (
                77,
                MidiMessage::NoteOff {
                    key: 47.into(),
                    vel: 0.into()
                }
            ),
        ]
    );
}

#[test]
#[ignore = "requires the MDX23C DrumSep and ADTOF ONNX exports"]
fn transcribes_drum_fixture_with_both_models() -> Result<(), Box<dyn std::error::Error>> {
    let drumsep =
        PathBuf::from(std::env::var_os("OSCILI_DRUMSEP_ONNX").ok_or("set OSCILI_DRUMSEP_ONNX")?);
    let adtof =
        PathBuf::from(std::env::var_os("OSCILI_ADTOF_ONNX").ok_or("set OSCILI_ADTOF_ONNX")?);
    let audio = Audio::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bumper_drums.wav"),
    )?;
    let environment = ort::init().with_telemetry(false).build()?;
    let mut model = DrumTranscriber::load_cpu(
        &drumsep,
        &adtof,
        &environment,
        NonZeroUsize::new(8).unwrap(),
    )?;
    let progress = RecordingProgress::default();
    let transcription = model.transcribe(&audio, &progress)?;
    let tasks = progress.0.borrow();
    let [separation, transcription_progress] = tasks.as_slice() else {
        panic!("expected DrumSep and ADTOF progress bars");
    };
    assert!(separation.description.contains("DrumSep"));
    assert!(separation.finished && !separation.increments.is_empty());
    assert_eq!(separation.length, Some(separation.increments.len()));
    assert!(transcription_progress.description.contains("ADTOF"));
    assert!(transcription_progress.finished);
    assert_eq!(transcription_progress.increments, [1; STEMS.len()]);
    assert_eq!(transcription_progress.length, Some(STEMS.len()));
    assert!(!transcription.notes().is_empty());
    assert!(transcription.notes().iter().all(|note| {
        (1..=127).contains(&note.velocity)
            && (0.0..note.end_seconds).contains(&note.start_seconds)
            && note.end_seconds <= transcription.duration_seconds()
    }));
    let mut bytes = Vec::new();
    transcription.write_midi(&mut bytes)?;
    assert_eq!(Smf::parse(&bytes)?.tracks.len(), 1);

    let silence = Audio::new(vec![0.0; 4800], 48_000, 1)?;
    let transcription = model.transcribe(&silence, &NoProgress)?;
    assert!(transcription.notes().is_empty());
    assert_eq!(transcription.duration_seconds(), 0.1);
    Ok(())
}
