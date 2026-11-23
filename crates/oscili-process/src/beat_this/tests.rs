use std::{
    env, fs,
    io::{BufWriter, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{Audio, BeatDbnOptions, BeatLogits, BeatThis, NoProgress, audio::resample};

#[test]
fn default_dbn_does_not_admit_29_frame_beats() -> Result<(), crate::Error> {
    let mut logits = BeatLogits {
        frame_rate: 50,
        beat_logits: vec![-8.0; 600],
        downbeat_logits: vec![-8.0; 600],
    };
    for frame in (0..600).step_by(29) {
        logits.beat_logits[frame] = 8.0;
    }
    for frame in (0..600).step_by(116) {
        logits.downbeat_logits[frame] = 8.0;
    }
    let times = logits.decode(&BeatDbnOptions::default())?;
    assert!(times.beats.len() > 12);
    assert!(times.beats.windows(2).all(|pair| {
        let interval = ((pair[1] - pair[0]) * 50.0).round();
        (14.0..=28.0).contains(&interval)
    }));
    assert!(!times.downbeats.is_empty());
    assert!(
        times
            .downbeats
            .iter()
            .all(|time| times.beats.contains(time))
    );
    Ok(())
}

#[test]
#[ignore = "requires the Beat This! final0 ONNX export and the Python Beat This!/madmom environment"]
fn matches_upstream_beat_this_on_piano() -> Result<(), Box<dyn std::error::Error>> {
    const SAMPLE_RATE: u32 = 22_050;
    const HOP_SAMPLES: usize = 441;
    const MAX_LOGIT_ERROR: f32 = 1e-4;

    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests = crate_dir.join("tests");
    let model = env::var_os("OSCILI_BEAT_THIS_ONNX").map_or_else(
        || crate_dir.join("../../tools/checkpoints/beat-this-final0.onnx"),
        PathBuf::from,
    );
    let audio = Audio::open(&tests.join("fixtures/piano.wav"))?;
    assert_eq!(audio.channels(), 2, "expected the stereo piano fixture");
    let mono: Vec<_> = audio
        .samples()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[left, right]| 0.5 * left + 0.5 * right)
        .collect();
    let waveform = resample(&mono, 1, audio.sample_rate(), SAMPLE_RATE, None)?;
    let frame_count = waveform.len() / HOP_SAMPLES + 1;

    // Share the prepared waveform so this measures model parity on identical samples.
    let work = tempfile::tempdir()?;
    let pcm = work.path().join("piano-mono.f32");
    let mut writer = BufWriter::new(fs::File::create(&pcm)?);
    for sample in &waveform {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.into_inner()?;

    let threads = NonZeroUsize::new(4).unwrap();
    let reference = work.path().join("beats.json");
    let custom = BeatDbnOptions {
        beats_per_bar: vec![4],
        min_bpm: 60.0,
        max_bpm: 190.0,
        num_tempi: 12,
        transition_lambda: 40.0,
        observation_lambda: 8,
        threshold: 0.1,
        correct: true,
    };
    let custom_dbn = serde_json::json!({
        "beats_per_bar": custom.beats_per_bar,
        "min_bpm": custom.min_bpm,
        "max_bpm": custom.max_bpm,
        "num_tempi": custom.num_tempi,
        "transition_lambda": custom.transition_lambda,
        "observation_lambda": custom.observation_lambda,
        "threshold": custom.threshold,
        "correct": custom.correct,
    });
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_BEAT_THIS_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command
            .args(["run", "--locked", "--group", "models", "--project"])
            .arg(crate_dir.join("../../tools"))
            .arg("python");
        command
    };
    let output = python
        .arg(tests.join("beat_this_reference.py"))
        .arg(&pcm)
        .arg(&reference)
        .arg(threads.to_string())
        .arg(custom_dbn.to_string())
        .output()?;
    assert!(
        output.status.success(),
        "upstream Beat This! exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    type Reference = ([Vec<f32>; 2], [Vec<f64>; 2], [Vec<f64>; 2]);
    let (expected, default_times, custom_times): Reference =
        serde_json::from_slice(&fs::read(reference)?)?;

    let environment = ort::init()
        .with_name("oscili-beat-this-parity")
        .with_telemetry(false)
        .build()?;
    let actual = BeatThis::load_cpu(&model, &environment, threads)?.infer(&audio, &NoProgress)?;
    assert_eq!(actual.frame_rate, 50);
    let outputs = [
        ("beat_logits", &actual.beat_logits),
        ("downbeat_logits", &actual.downbeat_logits),
    ];
    for ((name, actual), expected) in outputs.into_iter().zip(expected) {
        assert_eq!(actual.len(), frame_count, "{name} output length");
        assert_eq!(expected.len(), frame_count, "{name} reference length");

        let mut max_error = 0.0_f32;
        for (frame, (&actual, expected)) in actual.iter().zip(expected).enumerate() {
            let error = (actual - expected).abs();
            assert!(
                error <= MAX_LOGIT_ERROR,
                "{name} frame {frame}: expected {expected}, got {actual} (absolute error {error})",
            );
            max_error = max_error.max(error);
        }
        println!("{name}: {frame_count} frames match, maximum absolute error {max_error:.3e}");
    }
    for (name, options, [beats, downbeats]) in [
        ("default", BeatDbnOptions::default(), default_times),
        ("custom", custom, custom_times),
    ] {
        let times = actual.decode(&options)?;
        assert!(
            beats.len() >= 2 && !downbeats.is_empty(),
            "{name} DBN must produce timestamps"
        );
        assert_eq!(times.beats, beats, "{name} DBN beats");
        assert_eq!(times.downbeats, downbeats, "{name} DBN downbeats");
        println!(
            "{name} DBN: {} beats and {} downbeats match exactly",
            beats.len(),
            downbeats.len()
        );
    }
    Ok(())
}
