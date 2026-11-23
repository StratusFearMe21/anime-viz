use std::{env, path::PathBuf, process::Command};

use super::*;
use crate::progress::tests::RecordingProgress;

#[test]
#[ignore = "requires local BS-Roformer-SW models and python-audio-separator"]
fn matches_python_audio_separator_on_bumper() -> Result<(), Box<dyn std::error::Error>> {
    let onnx = PathBuf::from(
        env::var_os("OSCILI_BS_ROFORMER_ONNX")
            .expect("set OSCILI_BS_ROFORMER_ONNX to the exported ONNX model"),
    );
    let model_dir = PathBuf::from(
        env::var_os("OSCILI_BS_ROFORMER_MODEL_DIR")
            .expect("set OSCILI_BS_ROFORMER_MODEL_DIR to the checkpoint and YAML directory"),
    );
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let fixture = tests.join("fixtures/bumper.wav");
    let work = tempfile::tempdir()?;

    let threads = thread_count();
    let environment = ort::init()
        .with_name("oscili-process-parity")
        .with_telemetry(false)
        .build()?;
    let mut separator = BsRoformer::load_cpu(&onnx, &environment, threads)?;
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_SEPARATOR_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command.args(["run", "--python", "3.12", "--script"]);
        command
    };
    let output = python
        .arg(tests.join("bs_roformer_reference.py"))
        .arg(&fixture)
        .arg(&model_dir)
        .arg(work.path())
        .arg(separator.session.model().to_string())
        .arg(threads.to_string())
        .env_remove("AUDIO_SEPARATOR_MODEL_DIR")
        .env("NUMBA_CACHE_DIR", work.path().join("numba"))
        .output()?;
    assert!(
        output.status.success(),
        "python-audio-separator failed with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    for (case, input_path) in [
        ("bumper", fixture),
        ("overlap", work.path().join("overlap.wav")),
    ] {
        let input = Audio::open(&input_path)?;
        assert_eq!(
            (input.sample_rate(), input.channels()),
            (MODEL_SAMPLE_RATE, 2)
        );
        let progress = RecordingProgress::default();
        let stems = separator.separate(&input, &progress)?;
        let tasks = progress.0.borrow();
        let task = &tasks[0];
        let chunk_count = task.increments.len();
        assert_eq!(task.length, Some(chunk_count));
        assert!(task.finished);
        if case == "overlap" {
            assert!(
                chunk_count > 1,
                "overlap input must exercise chunk blending"
            );
        }

        for (stem, expected_name) in stems.into_iter().zip(STEM_NAMES) {
            assert_eq!(stem.name, expected_name);
            let reference = Audio::open(&work.path().join(format!("{case}_{expected_name}.wav")))?;
            assert_eq!(reference.sample_rate(), input.sample_rate());
            assert_eq!(reference.channels(), input.channels());
            assert_eq!(
                reference.frames(),
                input.frames().max(separator.session.model())
            );
            assert_eq!(stem.audio.sample_rate(), input.sample_rate());
            assert_eq!(stem.audio.channels(), input.channels());
            assert_eq!(stem.audio.frames(), input.frames());
            compare_waveforms(
                case,
                expected_name,
                stem.audio.samples(),
                reference.samples(),
            );
        }
    }
    Ok(())
}

fn thread_count() -> NonZeroUsize {
    std::thread::available_parallelism()
        .unwrap_or(NonZeroUsize::MIN)
        .min(NonZeroUsize::new(8).unwrap())
}

fn compare_waveforms(case: &str, stem: &str, actual: &[f32], padded_reference: &[f32]) {
    let reference = &padded_reference[..actual.len()];
    for channel in 0..2 {
        let mut max_error = 0.0_f64;
        let mut squared_error = 0.0;
        let mut squared_reference = 0.0;
        for (&actual, &reference) in actual.iter().zip(reference).skip(channel).step_by(2) {
            let reference = f64::from(reference);
            let error = f64::from(actual) - reference;
            max_error = max_error.max(error.abs());
            squared_error += error * error;
            squared_reference += reference * reference;
        }
        assert!(
            squared_reference > 0.0,
            "{case} {stem} channel {channel} reference is silent"
        );
        let relative_rms = (squared_error / squared_reference).sqrt();
        println!(
            "{case} {stem} channel {channel}: max abs {max_error:.3e}, relative RMS {relative_rms:.3e}"
        );
        assert!(
            max_error <= 1e-4 && relative_rms <= 1e-3,
            "{case} {stem} channel {channel} differs from python-audio-separator"
        );
    }
}
