use std::{
    env, fs,
    io::{BufWriter, Write},
    process::Command,
};

use super::*;
use crate::progress::tests::RecordingProgress;

#[test]
#[ignore = "requires a default Transkun V2 ONNX export and upstream Python Transkun"]
fn matches_upstream_transkun() -> Result<(), Box<dyn std::error::Error>> {
    let onnx = env::var_os("OSCILI_TRANSKUN_ONNX").ok_or("set OSCILI_TRANSKUN_ONNX")?;
    let environment = ort::init()
        .with_name("oscili-transkun-parity")
        .with_telemetry(false)
        .build()?;
    let threads = NonZeroUsize::new(4).unwrap();
    let mut model = Transkun::load_cpu(Path::new(&onnx), &environment, threads)?;
    let window = model.session.model();
    assert_eq!(
        (
            window.sample_rate,
            window.chunk_samples,
            window.step_samples
        ),
        (44_100, 705_600, 353_280),
        "use the default Transkun V2 export for comparison with upstream's default windows",
    );

    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let audio = Audio::open(&tests.join("fixtures/piano.wav"))?;
    assert_eq!(audio.sample_rate(), window.sample_rate);

    let work = tempfile::tempdir()?;
    let pcm = work.path().join("piano.f32");
    let mut writer = BufWriter::new(fs::File::create(&pcm)?);
    // Feed the same Rodio-decoded samples into both implementations.
    for sample in audio.samples() {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.into_inner()?;

    let reference = work.path().join("events.json");
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_TRANSKUN_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command.args(["run", "--python", "3.12", "--script"]);
        command
    };
    let output = python
        .arg(tests.join("transkun_reference.py"))
        .arg(&pcm)
        .arg(audio.channels().to_string())
        .arg(&reference)
        .arg(threads.to_string())
        .output()?;
    assert!(
        output.status.success(),
        "upstream Transkun exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let progress = RecordingProgress::default();
    let transcription = model.transcribe(&audio, &progress)?;
    let chunks = progress.0.borrow()[0].increments.len();
    assert!(
        chunks >= 4,
        "fixture must exercise several overlapping windows"
    );

    let rows = fs::read(reference)?;
    let mut expected: Vec<(i8, u8, f64, f64)> = serde_json::from_slice(&rows)?;
    let note_count = expected.iter().filter(|event| event.0 > 0).count();
    assert!(
        note_count >= 8,
        "fixture must produce a nontrivial transcription"
    );
    let mut seams = (2..chunks).map(|index| {
        (index * window.step_samples - window.padding) as f64 / f64::from(window.sample_rate)
    });
    assert!(
        seams.any(|seam| expected
            .iter()
            .any(|&(pitch, _, start, end)| { pitch > 0 && start < seam && seam < end })),
        "fixture must produce a note spanning an overlapping window's start",
    );

    // Keep the chronological order within each pitch. Nearly simultaneous
    // predictions for different pitches can swap order within the tolerance.
    expected.sort_by_key(|event| event.0);
    let mut actual = transcription.events().to_vec();
    actual.sort_by_key(|event| event.pitch);
    assert_eq!(
        actual.len(),
        expected.len(),
        "event count differs from upstream"
    );
    let mut max_onset_error = 0.0_f64;
    let mut max_offset_error = 0.0_f64;
    for (index, (actual, (pitch, velocity, start, end))) in actual.iter().zip(expected).enumerate()
    {
        assert_eq!(
            (actual.pitch, actual.velocity),
            (pitch, velocity),
            "event {index} pitch/pedal ID or velocity"
        );
        let onset_error = (actual.start_seconds - start).abs();
        let offset_error = (actual.end_seconds - end).abs();
        assert!(
            onset_error <= 0.00025 && offset_error <= 0.00025,
            "event {index} pitch {pitch}: expected {start:.6}–{end:.6} s, got {:.6}–{:.6} s",
            actual.start_seconds,
            actual.end_seconds,
        );
        max_onset_error = max_onset_error.max(onset_error);
        max_offset_error = max_offset_error.max(offset_error);
    }
    println!(
        "{note_count} notes and {} pedal events across {chunks} chunks match upstream Transkun. \
         Maximum onset error {:.4} ms and offset error {:.4} ms.",
        actual.len() - note_count,
        max_onset_error * 1000.0,
        max_offset_error * 1000.0,
    );
    Ok(())
}

#[test]
#[ignore = "requires the local Transkun ONNX export"]
fn transcribes_silence_with_no_events() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var_os("OSCILI_TRANSKUN_ONNX").ok_or("set OSCILI_TRANSKUN_ONNX")?;
    let environment = ort::init().with_telemetry(false).build()?;
    let audio = Audio::new(vec![0.0; 4_800], 48_000, 1)?;
    let progress = RecordingProgress::default();
    let transcription = transcribe_piano(
        &audio,
        Path::new(&model),
        &environment,
        NonZeroUsize::new(4).unwrap(),
        &progress,
    )?;
    assert!(transcription.events().is_empty());
    assert_eq!(transcription.duration_seconds(), 0.1);
    let tasks = progress.0.borrow();
    let [load, inference] = tasks.as_slice() else {
        panic!("expected a loading spinner and an inference bar");
    };
    assert!(load.finished && inference.finished);
    assert_eq!(load.length, None);
    assert!(!inference.increments.is_empty());
    assert_eq!(inference.length, Some(inference.increments.len()));
    Ok(())
}
