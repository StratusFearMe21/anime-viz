#![cfg(feature = "cli")]

use std::{
    fs::{self, File, FileTimes},
    path::Path,
    process::{Command, Output},
    time::SystemTime,
};

use midly::{Format, Header, MetaMessage, Smf, Timing, TrackEvent, TrackEventKind};
use oscili_process::STEM_NAMES;
use tempfile::tempdir;

fn run(root: &Path, input: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oscili-process"))
        .args([
            "process",
            "--models-dir",
            "missing-models",
            "--threads",
            "1",
        ])
        .arg(input)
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

    let output = run(root, &input);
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

    // Any stage that attempts to recompute a cached result would fail before beat tracking.
    for name in STEM_NAMES {
        let stem = song_dir.join(format!("bumper_({name})_BS-Roformer-SW.wav"));
        fs::copy(&input, &stem).unwrap();
        File::options()
            .write(true)
            .open(&stem)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        midi.save(stem.with_extension("mid")).unwrap();
        if !matches!(name, "piano" | "drums") {
            midi.save(stem.with_extension("velocity.mid")).unwrap();
        }
    }
    let output = run(root, &input);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("beat-this-final0.onnx"), "{stderr}");
    assert_eq!(fs::read(&companion).unwrap(), previous);

    let velocity = song_dir.join("bumper_(guitar)_BS-Roformer-SW.velocity.mid");
    File::options()
        .write(true)
        .open(velocity)
        .unwrap()
        .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
        .unwrap();
    let output = run(root, &input);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tsumugi-velocity.onnx"), "{stderr}");
    assert_eq!(fs::read(companion).unwrap(), previous);
}
