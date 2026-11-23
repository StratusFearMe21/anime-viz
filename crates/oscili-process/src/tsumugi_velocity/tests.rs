use std::{
    env, fs,
    io::{BufWriter, Write},
    process::Command,
    sync::OnceLock,
};

use midly::{MidiMessage, SmfBytemap, TrackEventKind};

use super::*;
use crate::{NoProgress, Tsumugi, progress::tests::RecordingProgress};

const SAMPLE_RATE: u32 = 22_050;
static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();

#[test]
fn prepares_channel_major_waveforms_and_pads_short_windows() {
    assert_eq!(
        prepare_waveform(&[0.2, 0.3], 1, 3).unwrap(),
        [0.2, 0.3, 0.0, 0.2, 0.3, 0.0]
    );
    assert_eq!(
        prepare_waveform(&[0.2, -0.2, 0.3, -0.3], 2, 2).unwrap(),
        [0.2, 0.3, -0.2, -0.3]
    );
}

#[test]
#[ignore = "requires the other_v1_5 and velocity ONNX exports and the upstream velocity checkpoint"]
fn matches_upstream_with_other_transcription() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream("other_v1_5", "other", "bumper_other.wav", false)
}

#[test]
#[ignore = "requires the bass_v2 and velocity ONNX exports and the upstream velocity checkpoint"]
fn matches_upstream_with_bass_transcription() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream("bass_v2", "bass", "bumper_bass.wav", false)
}

#[test]
#[ignore = "requires the guitar_v1_5 and velocity ONNX exports and the upstream velocity checkpoint"]
fn matches_upstream_with_guitar_transcription() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream("guitar_v1_5", "guitar", "bumper_guitar.wav", true)
}

#[test]
#[ignore = "requires the vocal_harmony_v1_5 and velocity ONNX exports and the upstream velocity checkpoint"]
fn matches_upstream_with_vocal_harmony_transcription() -> Result<(), Box<dyn std::error::Error>> {
    compare_with_upstream("vocal_harmony_v1_5", "vocals", "bumper.wav", false)
}

fn compare_with_upstream(
    variant: &str,
    stem: &str,
    fixture_name: &str,
    repeat: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tests = crate_dir.join("tests");
    let tools = crate_dir.join("../../tools");
    let tsumugi = tools.join("tsumugi");
    let onnx_dir = env::var_os("OSCILI_TSUMUGI_ONNX_DIR")
        .map(Into::into)
        .unwrap_or_else(|| tools.join("checkpoints"));
    let velocity_onnx = env::var_os("OSCILI_TSUMUGI_VELOCITY_ONNX")
        .map(Into::into)
        .unwrap_or_else(|| onnx_dir.join("tsumugi-velocity.onnx"));
    let environment = ENVIRONMENT.get_or_init(|| {
        ort::init()
            .with_name("oscili-tsumugi-velocity-parity")
            .with_telemetry(false)
            .build()
            .expect("initialize ONNX Runtime for velocity parity tests")
    });
    let threads = NonZeroUsize::new(4).unwrap();
    let mut transcriber = Tsumugi::load_cpu(
        &onnx_dir.join(format!("tsumugi-{variant}.onnx")),
        environment,
        threads,
    )?;
    assert_eq!(transcriber.model_type(), variant);
    let mut predictor = TsumugiVelocity::load_cpu(&velocity_onnx, environment, threads)?;

    let fixture = Audio::open(&tests.join("fixtures").join(fixture_name))?;
    let mut samples = resample(
        fixture.samples(),
        fixture.channels(),
        fixture.sample_rate(),
        SAMPLE_RATE,
        None,
    )?;
    if repeat {
        let fixture_samples = samples.len();
        // Start the second copy at the velocity window boundary so its notes
        // land inside the short final window.
        samples.resize(
            8 * SAMPLE_RATE as usize * usize::from(fixture.channels()),
            0.0,
        );
        samples.extend_from_within(..fixture_samples);
    }
    let audio = Audio::new(samples, SAMPLE_RATE, fixture.channels())?;
    let transcription = transcriber.transcribe(&audio, &NoProgress)?;
    let windows = if repeat { 2 } else { 1 };
    if repeat {
        assert!(
            transcription
                .notes()
                .iter()
                .any(|note| note.start_seconds >= 8.0)
        );
    }
    let mut template = Vec::new();
    transcription.write_midi(&mut template)?;
    let template_notes = note_ons(&template)?;
    assert!(
        template_notes.len() >= 5,
        "{variant} must produce several notes"
    );

    // Give the library and upstream the same transcription and model-rate PCM.
    let work = tempfile::tempdir()?;
    let midi = work.path().join("transcription.mid");
    fs::write(&midi, &template)?;
    let pcm = work.path().join("stem.f32");
    let mut writer = BufWriter::new(fs::File::create(&pcm)?);
    for sample in audio.samples() {
        writer.write_all(&sample.to_le_bytes())?;
    }
    writer.into_inner()?;

    let reference = work.path().join("upstream.mid");
    let mut python = if let Some(interpreter) = env::var_os("OSCILI_TSUMUGI_PYTHON") {
        Command::new(interpreter)
    } else {
        let mut command = Command::new("uv");
        command.args(["run", "--locked", "--no-sync", "python"]);
        command
    };
    let process = python
        .current_dir(&tsumugi)
        .arg(tests.join("tsumugi_velocity_reference.py"))
        .arg(tsumugi.join("checkpoints/best_velocity_model.pth"))
        .arg(&pcm)
        .arg(audio.channels().to_string())
        .arg(stem)
        .arg(&midi)
        .arg(&reference)
        .arg(threads.to_string())
        .output()?;
    assert!(
        process.status.success(),
        "upstream Tsumugi velocity on {variant} exited with {}\n{}\n{}",
        process.status,
        String::from_utf8_lossy(&process.stdout),
        String::from_utf8_lossy(&process.stderr),
    );

    let reference_notes = note_ons(&fs::read(reference)?)?;
    assert_eq!(
        reference_notes.len(),
        template_notes.len(),
        "{variant} note count"
    );
    let progress = RecordingProgress::default();
    let actual = predictor.predict(&audio, &template, stem, &progress)?;
    let tasks = progress.0.borrow();
    let task = &tasks[0];
    assert_eq!(task.length, Some(windows));
    assert_eq!(task.increments, vec![1; windows]);
    assert!(task.finished);
    assert_eq!(actual.len(), template.len(), "{variant} MIDI size");

    // Upstream also rewrites CC7/CC11. Apply its velocity bytes to the original template.
    let mut expected = template;
    let mut changed = 0;
    for (original, reference) in template_notes.iter().zip(reference_notes) {
        assert_eq!(
            original.location, reference.location,
            "{variant} note identity"
        );
        assert_eq!(
            actual[original.offset], reference.velocity,
            "{variant} velocity at {:?}",
            original.location,
        );
        expected[original.offset] = reference.velocity;
        changed += usize::from(original.velocity != reference.velocity);
    }
    assert!(changed > 0, "{variant} must update note velocities");
    if let Some(offset) = actual
        .iter()
        .zip(&expected)
        .position(|(got, want)| got != want)
    {
        panic!("{variant} changed other MIDI data at byte {offset}");
    }
    println!(
        "{variant} on {fixture_name}: {} velocities matched over {windows} windows ({changed} updates)",
        template_notes.len()
    );
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
struct NoteLocation {
    track: usize,
    tick: u64,
    channel: u8,
    pitch: u8,
}

struct NoteOn {
    location: NoteLocation,
    offset: usize,
    velocity: u8,
}

fn note_ons(midi: &[u8]) -> Result<Vec<NoteOn>, midly::Error> {
    let mut notes = Vec::new();
    for (track, events) in SmfBytemap::parse(midi)?.tracks.iter().enumerate() {
        let mut tick = 0;
        for (bytes, event) in events {
            tick += u64::from(event.delta.as_int());
            if let TrackEventKind::Midi {
                channel,
                message: MidiMessage::NoteOn { key, vel },
            } = event.kind
                && vel.as_int() > 0
            {
                notes.push(NoteOn {
                    location: NoteLocation {
                        track,
                        tick,
                        channel: channel.as_int(),
                        pitch: key.as_int(),
                    },
                    offset: bytes.as_ptr().addr() - midi.as_ptr().addr() + bytes.len() - 1,
                    velocity: vel.as_int(),
                });
            }
        }
    }
    Ok(notes)
}
