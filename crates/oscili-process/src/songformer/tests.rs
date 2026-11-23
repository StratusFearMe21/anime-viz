use std::{
    env, fs,
    io::{BufWriter, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::Command,
};

use super::{FRAME_RATE, SAMPLE_RATE, SongFormer, prepare_audio};
use crate::{Audio, NoProgress};

#[test]
#[ignore = "requires the SongFormer ONNX export and upstream Python model"]
fn matches_upstream_songformer_on_earth() -> Result<(), Box<dyn std::error::Error>> {
    const MAX_BOUNDARY_ERROR: f64 = 1e-6;

    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tools = crate_dir.join("../../tools");
    let tests = crate_dir.join("tests");
    let model = env::var_os("OSCILI_SONGFORMER_ONNX")
        .map_or_else(|| tools.join("checkpoints/songformer.onnx"), PathBuf::from);
    assert!(
        model.is_file(),
        "missing SongFormer export {}",
        model.display()
    );

    let fixture = Audio::open(&tests.join("fixtures/earth.wav"))?;
    let audio = Audio::new(prepare_audio(&fixture)?.into_owned(), SAMPLE_RATE, 1)?;
    let duration = audio.frames() as f64 / f64::from(SAMPLE_RATE);
    assert!(
        duration > 30.0,
        "fixture must cross the 30-second local encoding split"
    );

    // Share the exact waveform with upstream so decoder and resampler choices
    // do not affect the comparison of inference and section decoding.
    let work = tempfile::tempdir()?;
    let pcm = work.path().join("earth-mono.f32");
    let mut writer = BufWriter::new(fs::File::create(&pcm)?);
    for sample in audio.samples() {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.into_inner()?;

    let threads = NonZeroUsize::new(4).unwrap();
    let reference = work.path().join("sections.json");
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_SONGFORMER_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command
            .args(["run", "--project"])
            .arg(&tools)
            .args(["--locked", "--group", "models", "python"]);
        command
    };
    let output = python
        .arg(tests.join("songformer_reference.py"))
        .arg(&pcm)
        .arg(&reference)
        .arg(threads.to_string())
        .output()?;
    assert!(
        output.status.success(),
        "upstream SongFormer exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let expected: Vec<(f64, f64, String)> = serde_json::from_slice(&fs::read(reference)?)?;
    assert!(
        expected.len() >= 3,
        "fixture must produce at least three upstream sections"
    );

    let environment = ort::init()
        .with_name("oscili-songformer-parity")
        .with_telemetry(false)
        .build()?;
    let mut songformer = SongFormer::load_cpu(&model, &environment, threads)?;
    let actual = songformer.analyze(&audio, &NoProgress)?;
    assert_eq!(
        actual.len(),
        expected.len(),
        "section count differs from upstream"
    );
    let mut max_boundary_error = 0.0_f64;
    for (index, (section, (start, end, label))) in actual.iter().zip(expected).enumerate() {
        assert_eq!(section.label, label, "section {index} label");
        let start_error = (section.start - start).abs();
        assert!(
            start_error <= MAX_BOUNDARY_ERROR,
            "section {index} ({label}) starts at {:.9} s, upstream at {start:.9} s",
            section.start,
        );
        max_boundary_error = max_boundary_error.max(start_error);

        if index + 1 < actual.len() {
            let end_error = (section.end - end).abs();
            assert!(
                end_error <= MAX_BOUNDARY_ERROR,
                "section {index} ({label}) ends at {:.9} s, upstream at {end:.9} s",
                section.end,
            );
            max_boundary_error = max_boundary_error.max(end_error);
        } else {
            // Upstream ends on its frame grid. The library ends at the audio duration.
            assert_eq!(section.end, duration);
            assert!((end - duration).abs() <= 1.0 / FRAME_RATE);
        }
    }
    println!(
        "{} sections match upstream SongFormer. Maximum boundary error {max_boundary_error:.3e} s. \
         Native final end {duration:.6} s.",
        actual.len(),
    );
    Ok(())
}
