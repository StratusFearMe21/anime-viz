#![cfg(feature = "cli")]

use std::{
    fs::{self, File, FileTimes},
    path::Path,
    process::{Command, Output},
    time::{Duration, SystemTime},
};

use midly::{Format, Header, MetaMessage, Smf, Timing, TrackEvent, TrackEventKind};
use oscili_process::STEM_NAMES;
use tempfile::tempdir;

fn run(root: &Path, input: &Path, extra_args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oscili-process"))
        .args([
            "process",
            "--models-dir",
            "missing-models",
            "--threads",
            "1",
        ])
        .arg(input)
        .args(extra_args)
        .current_dir(root)
        .output()
        .unwrap()
}

#[test]
fn reuses_current_stem_caches_and_preserves_the_companion_on_failure() {
    let directory = tempdir().unwrap();
    let root = directory.path();
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bumper.wav");
    let song_dir = root.join("songs/bumper");
    fs::create_dir_all(&song_dir).unwrap();
    let companion = song_dir.join("bumper.mid");
    let midi = Smf {
        header: Header::new(Format::SingleTrack, Timing::Metrical(480.into())),
        tracks: vec![vec![TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        }]],
    };
    midi.save(&companion).unwrap();
    let previous = fs::read(&companion).unwrap();

    let output = run(root, &input, &[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing-models") && stderr.contains("BS-Roformer-SW.onnx"),
        "{stderr}"
    );
    assert_eq!(
        fs::read(song_dir.join("bumper.wav")).unwrap(),
        fs::read(&input).unwrap()
    );
    assert_eq!(fs::read(&companion).unwrap(), previous);

    let stem_modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    // Populate legacy MIDI caches and the current piano transcription.
    for name in STEM_NAMES {
        let stem = song_dir.join(format!("bumper_({name})_BS-Roformer-SW.wav"));
        fs::copy(&input, &stem).unwrap();
        File::options()
            .write(true)
            .open(&stem)
            .unwrap()
            .set_times(FileTimes::new().set_modified(stem_modified))
            .unwrap();
        midi.save(stem.with_extension("mid")).unwrap();
        if !matches!(name, "piano" | "drums") {
            midi.save(stem.with_extension("velocity.mid")).unwrap();
            midi.save(stem.with_extension("with-velocity.mid")).unwrap();
        }
    }
    // A drum cache using the previous loudness calculation needs regeneration.
    let output = run(root, &input, &[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mdx23c-drumsep.onnx"), "{stderr}");
    assert_eq!(fs::read(&companion).unwrap(), previous);
    let drum_cache = song_dir.join("bumper_(drums)_BS-Roformer-SW.adtof-plus.mid");
    midi.save(&drum_cache).unwrap();

    // Current piano and drum transcriptions already carry their final velocities.
    for (name, model) in [
        ("guitar", "tsumugi-guitar_v1_5"),
        ("vocals", "tsumugi-vocal_harmony_v1_5"),
        ("other", "tsumugi-other_v1_5"),
        ("bass", "tsumugi-bass_v2"),
    ] {
        let output = run(root, &input, &[]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("{model}.onnx")), "{stderr}");
        assert_eq!(fs::read(&companion).unwrap(), previous);

        let raw = song_dir.join(format!("bumper_({name})_BS-Roformer-SW.{model}.mid"));
        midi.save(&raw).unwrap();
        let output = run(root, &input, &[]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("tsumugi-velocity.onnx"), "{stderr}");
        assert_eq!(fs::read(&companion).unwrap(), previous);

        midi.save(raw.with_extension("velocity.mid")).unwrap();
    }
    let output = run(root, &input, &["--cleanup-stems"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("beat-this-final0.onnx"), "{stderr}");
    assert_eq!(fs::read(&companion).unwrap(), previous);
    for name in STEM_NAMES {
        assert!(
            song_dir
                .join(format!("bumper_({name})_BS-Roformer-SW.wav"))
                .is_file()
        );
    }

    let guitar = song_dir.join("bumper_(guitar)_BS-Roformer-SW.tsumugi-guitar_v1_5.mid");
    for (path, model) in [
        (
            guitar.with_extension("velocity.mid"),
            "tsumugi-velocity.onnx",
        ),
        (guitar, "tsumugi-guitar_v1_5.onnx"),
        (drum_cache, "mdx23c-drumsep.onnx"),
        (
            song_dir.join("bumper_(piano)_BS-Roformer-SW.mid"),
            "transkun-2.0.onnx",
        ),
    ] {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        let output = run(root, &input, &[]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(model), "{stderr}");
    }
    assert_eq!(fs::read(companion).unwrap(), previous);
}
