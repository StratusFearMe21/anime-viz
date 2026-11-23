use std::{
    env, fs,
    io::{BufWriter, Write},
    path::PathBuf,
    process::Command,
    sync::OnceLock,
};

use super::*;
use crate::NoProgress;

const TIMING_TOLERANCE_SECONDS: f64 = 0.00025;
// ONNX Runtime permits one environment per process.
static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();

#[test]
#[ignore = "requires the standalone other_v1_5 Tsumugi export and upstream checkpoint"]
fn matches_upstream_other() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream(
        "other_v1_5",
        "bumper_other.wav",
        "best_model_other_v1_5.pth",
        false,
    )
}

#[test]
#[ignore = "requires the standalone bass_v2 Tsumugi export and upstream checkpoint"]
fn matches_upstream_bass() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream(
        "bass_v2",
        "bumper_bass.wav",
        "best_model_bass_v2.pth",
        false,
    )
}

#[test]
#[ignore = "requires the standalone guitar_v1_5 Tsumugi export and upstream checkpoint"]
fn matches_upstream_guitar() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream(
        "guitar_v1_5",
        "bumper_guitar.wav",
        "best_model_guitar_v1_5.pth",
        false,
    )
}

#[test]
#[ignore = "requires the standalone guitar_v1_5 Tsumugi export and upstream checkpoint"]
fn matches_upstream_guitar_across_windows() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream(
        "guitar_v1_5",
        "bumper_guitar.wav",
        "best_model_guitar_v1_5.pth",
        true,
    )
}

#[test]
#[ignore = "requires the standalone vocal_harmony_v1_5 Tsumugi export and upstream checkpoint"]
fn matches_upstream_vocal_harmony() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream(
        "vocal_harmony_v1_5",
        "bumper.wav",
        "best_model_vocal_harmony_v1_5.pth",
        false,
    )
}

fn compare_with_upstream(
    variant: &str,
    fixture: &str,
    checkpoint: &str,
    repeat: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests = crate_dir.join("tests");
    let tools = crate_dir.join("../../tools");
    let tsumugi = tools.join("tsumugi");
    let onnx_dir = env::var_os("OSCILI_TSUMUGI_ONNX_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| tools.join("checkpoints"));
    let onnx = onnx_dir.join(format!("tsumugi-{variant}.onnx"));
    let environment = ENVIRONMENT.get_or_init(|| {
        ort::init()
            .with_name("oscili-tsumugi-parity")
            .with_telemetry(false)
            .build()
            .expect("initialize ONNX Runtime for Tsumugi parity tests")
    });
    let threads = NonZeroUsize::new(4).unwrap();
    let mut model = Tsumugi::load_cpu(&onnx, environment, threads)?;
    assert_eq!(model.model_type(), variant);
    let metadata = model.session.model_ref();
    let window = metadata.window;
    assert_eq!(metadata.checkpoint, checkpoint);
    assert!(
        metadata.velocity.is_none(),
        "use the transcription-only export"
    );
    assert_eq!(
        (window.sample_rate, window.chunk_samples, window.hop_samples),
        (22_050, 176_400, 512),
        "use the standard eight-second Tsumugi export",
    );

    let fixture_audio = Audio::open(&tests.join("fixtures").join(fixture))?;
    // Isolate inference from source decoding and resampling differences.
    let channels = fixture_audio.channels();
    let mut samples = resample(
        fixture_audio.samples(),
        channels,
        fixture_audio.sample_rate(),
        window.sample_rate,
        None,
    )?;
    if repeat {
        let fixture_samples = samples.len();
        // Force transcription across multiple overlapping windows.
        samples.resize(window.chunk_samples * usize::from(channels), 0.0);
        samples.extend_from_within(..fixture_samples);
    }
    let audio = Audio::new(samples, window.sample_rate, channels)?;
    let work = tempfile::tempdir()?;
    let pcm = work.path().join("stem.f32");
    let mut writer = BufWriter::new(fs::File::create(&pcm)?);
    for sample in audio.samples() {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.into_inner()?;

    let reference = work.path().join("notes.json");
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_TSUMUGI_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command.args(["run", "--locked", "--no-sync", "python"]);
        command
    };
    let output = python
        .current_dir(&tsumugi)
        .arg(tests.join("tsumugi_reference.py"))
        .arg(tsumugi.join("checkpoints").join(checkpoint))
        .arg(&pcm)
        .arg(audio.channels().to_string())
        .arg(&reference)
        .arg(threads.to_string())
        .output()?;
    assert!(
        output.status.success(),
        "upstream Tsumugi {variant} exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    type ReferenceNote = (u8, usize, String, u8, f64, f64);
    let mut expected: Vec<ReferenceNote> = serde_json::from_slice(&fs::read(reference)?)?;
    assert!(expected.len() >= 5, "{fixture} must produce several notes");
    let transcription = model.transcribe(&audio, &NoProgress)?;
    if repeat {
        assert!(
            transcription
                .notes()
                .iter()
                .any(|note| note.start_seconds >= 8.0)
        );
    }
    assert_eq!(
        transcription.duration_seconds(),
        audio.frames() as f64 / f64::from(audio.sample_rate()),
    );
    let mut actual = transcription.notes().to_vec();
    assert_eq!(
        actual.len(),
        expected.len(),
        "{variant} on {fixture}: note count"
    );
    // Preserve chronological order within each pitch and slot while allowing simultaneous pitches to swap.
    expected.sort_by_key(|note| (note.0, note.1));
    actual.sort_by_key(|note| (note.pitch, note.slot));
    let mut max_onset = 0.0_f64;
    let mut max_offset = 0.0_f64;
    for (index, (got, (pitch, slot, class, program, start, end))) in
        actual.iter().zip(&expected).enumerate()
    {
        assert_eq!(
            (
                got.pitch,
                got.slot,
                got.instrument.name,
                got.instrument.program,
            ),
            (*pitch, *slot, class.as_str(), *program),
            "{variant} on {fixture}: note {index} identity",
        );
        let onset = (got.start_seconds - start).abs();
        let offset = (got.end_seconds - end).abs();
        assert!(
            onset <= TIMING_TOLERANCE_SECONDS && offset <= TIMING_TOLERANCE_SECONDS,
            "{variant} on {fixture}: note {index} pitch {pitch}, expected {start:.6}–{end:.6} s, got {:.6}–{:.6} s",
            got.start_seconds,
            got.end_seconds,
        );
        max_onset = max_onset.max(onset);
        max_offset = max_offset.max(offset);
        assert_eq!(got.velocity, DEFAULT_VELOCITY);
    }
    println!(
        "{variant} on {fixture}: {} notes matched, maximum onset/offset error {:.4}/{:.4} ms",
        actual.len(),
        1000.0 * max_onset,
        1000.0 * max_offset,
    );
    Ok(())
}
