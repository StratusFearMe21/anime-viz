"""Run the native Process CLI with deterministic stand-ins for model subprocesses.

Set OSCILI_PROCESS_BINARY to a freshly built executable to enable these tests.
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import mido


FAKE_UV = r'''
import json, os, sys
from pathlib import Path
import mido
args = sys.argv[1:]
root = Path(os.environ["OSCILI_TEST_ROOT"])
with (root / "calls.jsonl").open("a") as f:
    f.write(json.dumps({"args": args, "cwd": str(Path.cwd())}) + "\n")
names = ["piano", "drums", "guitar", "vocals", "other", "bass"]
def value(flag):
    return args[args.index(flag) + 1]
stage = value("--stage") if "--stage" in args else None
if stage is not None:
    assert any(arg.endswith("run_inference.py") for arg in args)
    assert "--no-project" in args
def write_midi(path, name):
    i = names.index(name)
    midi = mido.MidiFile()
    midi.tracks.append(mido.MidiTrack([
        mido.MetaMessage("time_signature", numerator=4, denominator=4),
        mido.Message("note_on", note=60+i, velocity=70+i, time=480),
        mido.Message("note_off", note=60+i, time=480),
        mido.MetaMessage("end_of_track"),
    ]))
    midi.save(path)
if args == ["sync", "--locked"]:
    assert Path.cwd().name == "tsumugi"
elif stage == "beats":
    assert Path(args[-1]) == root / "songs" / "Song with bass" / "Song with bass.wav"
    if os.environ.get("OSCILI_TEST_FAIL_BEATS"):
        sys.exit(3)
    print(os.environ.get("OSCILI_TEST_BEATS_OUTPUT", '{"beats":[0.0,0.461538,0.923076,1.384614,1.846152],"device":"cuda"}'))
elif stage == "sections":
    assert "--json" in args
    print(json.dumps([{"start": 0, "end": 1, "label": "intro"},
                      {"start": 1, "end": 3, "label": "verse"}]))
elif stage == "separate":
    import array, math, wave
    directory = Path(value("--output_dir"))
    # Drums and vocals are loudest throughout, but neither is eligible.
    amplitudes = [[.8, 1, .7, 1, .1, .1], [.7, 1, .8, 1, .1, .1],
                  [.7, 1, .1, 1, .8, .1], [.1, 1, .1, 1, .8, .7]]
    for i, name in enumerate(names):
        # A common carrier preserves amplitude rankings through K-weighting;
        # DC-only fixtures would be removed by the high-pass filter.
        envelope = (levels[i] for levels, frames in zip(amplitudes, [6000, 6000, 6000, 3000])
                    for _ in range(frames))
        samples = array.array("h", (int(level * 32767 * math.sin(2 * math.pi * 1000 * frame / 13000))
                                   for frame, level in enumerate(envelope)))
        if sys.byteorder != "little":
            samples.byteswap()
        with wave.open(str(directory / f"Song with bass_({name})_BS-Roformer-SW.wav"), "wb") as audio:
            audio.setparams((1, 2, 13000, 0, "NONE", "not compressed"))
            audio.writeframes(samples.tobytes())
elif stage == "piano":
    assert "--device" not in args, "The helper must select the piano device"
    write_midi(args[args.index("--")+2], "piano")
elif stage == "drums":
    write_midi(value("--output_path"), "drums")
elif stage in names[2:]:
    model = value("--type")
    name = {"guitar_v1_5": "guitar", "vocal_harmony_v1_5": "vocals",
            "other_v1_5": "other", "bass_v2": "bass"}[model]
    assert f"_({name})_" in value("--audio")
    write_midi(value("--output-midi"), name)
elif stage == "velocity":
    name = value("--stem-name")
    assert name in names[2:], "Piano/drum velocities must be preserved"
    assert f"_({name})_" in value("--audio")
    if name == os.environ.get("OSCILI_TEST_FAIL_STEM"):
        Path(value("--output-midi")).write_bytes(b"partial invalid output")
        sys.exit(3)
    midi = mido.MidiFile(value("--midi"))
    for track in midi.tracks:
        for msg in track:
            if msg.type == "note_on" and msg.velocity:
                msg.velocity = 30+names.index(name)
    midi.save(value("--output-midi"))
else:
    raise AssertionError(args)
'''


@unittest.skipUnless(os.environ.get("OSCILI_PROCESS_BINARY"), "Set OSCILI_PROCESS_BINARY to test the native pipeline")
class ProcessPipelineTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="oscili-process-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.binary = Path(os.environ["OSCILI_PROCESS_BINARY"]).resolve()
        self.song = self.root / "Song with bass.wav"
        self.song.write_bytes(b"audio fixture")
        self.song_dir = self.root / "songs" / self.song.stem
        self.output = self.song_dir / "Song with bass.mid"
        bindir = self.root / "bin"
        bindir.mkdir()
        for name in ("uv", "uvx"):
            executable = bindir / name
            executable.write_text(f"#!{sys.executable}\n" + FAKE_UV)
            executable.chmod(0o755)
        self.env = dict(os.environ, OSCILI_TEST_ROOT=str(self.root))
        self.env["PATH"] = str(bindir) + os.pathsep + self.env.get("PATH", "")
        rust_libraries = subprocess.check_output(["rustc", "+nightly", "--print", "target-libdir"], text=True).strip()
        library_variable = "DYLD_LIBRARY_PATH" if sys.platform == "darwin" else "LD_LIBRARY_PATH"
        self.env[library_variable] = os.pathsep.join([
            str(self.binary.parent), str(self.binary.parent / "deps"), rust_libraries,
            self.env.get(library_variable, ""),
        ])

    def run_process(self, **environment):
        return subprocess.run([str(self.binary), "process", str(self.song)], cwd=self.root,
                              env=dict(self.env, **environment), capture_output=True, text=True)

    def calls(self):
        return [json.loads(line)["args"] for line in (self.root / "calls.jsonl").read_text().splitlines()]

    def test_all_stems_are_merged_and_piano_drums_keep_their_velocities(self):
        result = self.run_process()
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        self.assertEqual(midi.ticks_per_beat, 1920)
        tempo = next(msg.tempo for track in midi.tracks for msg in track if msg.type == "set_tempo")
        half_tick = tempo / 1_000_000 / midi.ticks_per_beat / 2 + 1e-9
        seconds, notes, markers = 0, [], []
        for msg in midi:
            seconds += msg.time
            if msg.type == "note_on":
                notes.append((msg.note, msg.velocity, msg.channel, seconds))
            elif msg.type == "marker":
                markers.append((seconds, msg.text))
        self.assertEqual(len(notes), 6)
        self.assertEqual(sorted((key, velocity) for key, velocity, _, _ in notes),
                         [(60, 70), (61, 71), (62, 32), (63, 33), (64, 34), (65, 35)])
        self.assertTrue(all(abs(seconds - 0.5) <= half_tick for _, _, _, seconds in notes))
        self.assertEqual(len({channel for _, _, channel, _ in notes}), 6)
        self.assertEqual(next(channel for key, _, channel, _ in notes if key == 61), 9)
        instrument_tracks = [track for track in midi.tracks if any(msg.type == "note_on" for msg in track)]
        self.assertEqual([track.name for track in instrument_tracks],
                         ["Piano", "Drums", "Electric Guitar (clean)", "Vocal Harmony",
                          "Lead 1 (square)", "Synth Bass 1"])
        self.assertEqual(len(midi.tracks), 8)  # Six stems plus tempo and sections.
        tracks_by_name = {track.name: track for track in instrument_tracks}
        for name, key, program in [("Synth Bass 1", 65, 38), ("Lead 1 (square)", 64, 80),
                                   ("Electric Guitar (clean)", 62, 27), ("Vocal Harmony", 63, 52)]:
            track = tracks_by_name[name]
            programs = [msg for msg in track if msg.type == "program_change"]
            self.assertEqual(len(programs), 1)
            self.assertEqual(programs[0].program, program)
            self.assertEqual([msg.note for msg in track if msg.type == "note_on"], [key])
            self.assertTrue(all(msg.channel == programs[0].channel for msg in track if not msg.is_meta))
        sections = [(seconds, text) for seconds, text in markers if text != "loudest"]
        self.assertEqual([label for _, label in sections], ["intro", "verse"])
        for (seconds, _), expected in zip(sections, [0, 1]):
            self.assertAlmostEqual(seconds, expected, delta=half_tick)
        # Each membership change marks BOTH selected musical tracks, even when
        # piano remains selected. Rank swaps on beat one produce no markers.
        loudest = []
        for track in midi.tracks:
            key = next((msg.note for msg in track if msg.type == "note_on"), None)
            tick = 0
            for msg in track:
                tick += msg.time
                if msg.type == "marker" and msg.text == "loudest":
                    loudest.append((tick, key))
            self.assertEqual(track[-1].type, "end_of_track")
        self.assertEqual(sorted(loudest), [(0, 60), (0, 62), (3840, 60), (3840, 64),
                                           (5760, 64), (5760, 65)])
        tempos = [msg for track in midi.tracks for msg in track if msg.type == "set_tempo"]
        self.assertEqual(len(tempos), 1)
        self.assertAlmostEqual(mido.tempo2bpm(tempos[0].tempo), 130, delta=0.001)
        self.assertEqual(midi.tracks[0][0].type, "set_tempo")
        self.assertEqual(midi.tracks[0][0].time, 0)
        signatures = [(i, msg) for i, track in enumerate(midi.tracks)
                      for msg in track if msg.type == "time_signature"]
        self.assertEqual(len(signatures), 1)
        self.assertEqual(signatures[0][0], 0)
        self.assertEqual(signatures[0][1].numerator, 4)
        self.assertEqual(signatures[0][1].denominator, 4)
        self.assertEqual(signatures[0][1].time, 0)
        self.assertEqual(sum("--type" in call for call in self.calls()), 4)
        self.assertEqual(sum("--stem-name" in call for call in self.calls()), 4)

    def test_multitrack_stems_collapse_to_six_instrument_tracks_with_correct_markers(self):
        self.assertEqual(self.run_process().returncode, 0)
        names = ["piano", "drums", "guitar", "vocals", "other", "bass"]
        for i, name in enumerate(names):
            suffix = "mid" if i < 2 else "velocity.mid"
            stem = self.song_dir / f"Song with bass_({name})_BS-Roformer-SW.{suffix}"
            midi = mido.MidiFile(stem)
            midi.tracks.append(mido.MidiTrack([
                mido.MetaMessage("track_name", name="Source instrument"),
                mido.MetaMessage("instrument_name", name="Source instrument"),
                mido.Message("control_change", channel=3, control=0, value=72),
                mido.Message("control_change", channel=3, control=32, value=5),
                mido.Message("program_change", channel=3, program=5),
                mido.Message("note_on", channel=3, note=72+i, velocity=40+i, time=240),
                mido.MetaMessage("marker", text=f"source {name}"),
                mido.Message("note_off", channel=3, note=72+i, time=480),
                mido.MetaMessage("end_of_track", time=240),
            ]))
            midi.save(stem)
        result = self.run_process()
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        instruments = [track for track in midi.tracks if any(msg.type == "note_on" for msg in track)]
        self.assertEqual(len(instruments), 6)
        self.assertEqual(len(midi.tracks), 8)
        tempo = next(msg.tempo for msg in midi.tracks[0] if msg.type == "set_tempo")
        half_tick = mido.tick2second(.5, midi.ticks_per_beat, tempo) + 1e-9
        for i, (name, track) in enumerate(zip(names, instruments)):
            self.assertEqual(sorted(msg.note for msg in track if msg.type == "note_on"), [60+i, 72+i])
            self.assertEqual([msg.text for msg in track if msg.type == "marker" and msg.text.startswith("source")],
                             [f"source {name}"])
            self.assertEqual(sum(msg.type == "track_name" for msg in track), 1)
            self.assertEqual(sum(msg.type == "end_of_track" for msg in track), 1)
            self.assertEqual(track[-1].type, "end_of_track")
            tick = 0
            for msg in track:
                tick += msg.time
                if msg.type == "note_on" and msg.note == 72+i:
                    self.assertEqual(msg.velocity, 40+i)
                    self.assertAlmostEqual(mido.tick2second(tick, midi.ticks_per_beat, tempo),
                                           .25, delta=half_tick)
            if i >= 2:
                self.assertEqual(len({msg.channel for msg in track if not msg.is_meta}), 1)
                programs = [msg.program for msg in track if msg.type == "program_change"]
                self.assertEqual(programs, [[27, 52, 80, 38][i-2]])
                self.assertEqual([msg.value for msg in track if msg.type == "control_change"
                                  and msg.control in (0, 32)], [0, 0])
                self.assertFalse(any(msg.type == "instrument_name" for msg in track))
            else:
                self.assertEqual([msg.program for msg in track if msg.type == "program_change"], [5])
                self.assertEqual([msg.value for msg in track if msg.type == "control_change"
                                  and msg.control in (0, 32)], [72, 5])
                self.assertTrue(any(msg.type == "instrument_name" for msg in track))
        self.assertTrue(all(msg.channel == 9 for msg in instruments[1] if not msg.is_meta))
        # Every loudness marker now belongs to the same track as ALL notes of
        # that stem, even though the source MIDI split them over multiple tracks.
        selected = []
        for i, track in enumerate(instruments):
            tick = 0
            for msg in track:
                tick += msg.time
                if msg.type == "marker" and msg.text == "loudest":
                    selected.append((tick, names[i]))
        self.assertEqual(sorted(selected), sorted([(0, "piano"), (0, "guitar"),
                         (3840, "piano"), (3840, "other"), (5760, "other"), (5760, "bass")]))

    def test_cached_outputs_skip_models_but_sync_and_analysis_still_run(self):
        self.assertEqual(self.run_process().returncode, 0)
        (self.root / "calls.jsonl").write_text("")
        result = self.run_process()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.calls()), 3)
        self.assertEqual(self.calls()[0], ["sync", "--locked"])
        self.assertIn("beats", self.calls()[1])
        self.assertIn("--json", self.calls()[2])

    def test_cached_merge_uses_fresh_beats_and_tracking_failures_keep_previous_midi(self):
        self.assertEqual(self.run_process().returncode, 0)
        previous = self.output.read_bytes()
        failure = self.run_process(OSCILI_TEST_FAIL_BEATS="1")
        self.assertNotEqual(failure.returncode, 0)
        self.assertIn("Beat This! tracking exited", failure.stderr)
        self.assertEqual(self.output.read_bytes(), previous)
        for malformed in ["invalid JSON", "{}", '{"beats":[]}', '{"beats":[0]}', '{"beats":[0,0]}', '{"beats":[1,0]}', '{"beats":[-1,0]}', '{"beats":[0,1]}', '{"beats":[0,0.6]}', '{"beats":[0,0.58]}', '{"beats":[0,null]}']:
            with self.subTest(output=malformed):
                failure = self.run_process(OSCILI_TEST_BEATS_OUTPUT=malformed)
                self.assertNotEqual(failure.returncode, 0)
                self.assertEqual(self.output.read_bytes(), previous)
        result = self.run_process(OSCILI_TEST_BEATS_OUTPUT=json.dumps({"beats": [i * 60 / 105 for i in range(4)]}))
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        tempo = next(msg.tempo for track in midi.tracks for msg in track if msg.type == "set_tempo")
        self.assertAlmostEqual(mido.tempo2bpm(tempo), 105, delta=0.001)

    def test_variable_beat_map_preserves_audio_times_and_drives_loudness_boundaries(self):
        result = self.run_process(OSCILI_TEST_BEATS_OUTPUT='{"beats":[0,0.4,0.9,1.2,1.7,2.1]}')
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        tick, seconds, tempo = 0, 0.0, 500000
        changes, notes, sections, loudest = [], [], [], []
        for msg in mido.merge_tracks(midi.tracks):
            seconds += mido.tick2second(msg.time, midi.ticks_per_beat, tempo)
            tick += msg.time
            if msg.type == "set_tempo":
                tempo = msg.tempo
                changes.append((tick, seconds, tempo))
            elif msg.type in ("note_on", "note_off"):
                notes.append((msg.type, msg.velocity, seconds))
            elif msg.type == "marker":
                (loudest if msg.text == "loudest" else sections).append(seconds)
        self.assertEqual([t for t, _, _ in changes], [0, 1920, 3840, 5760, 7680])
        for (_, seconds, tempo), expected in zip(changes, [0, .4, .9, 1.2, 1.7]):
            self.assertAlmostEqual(seconds, expected, places=6)
            self.assertGreaterEqual(mido.tempo2bpm(tempo), 105 - .001)
        for kind, velocity, seconds in notes:
            self.assertAlmostEqual(seconds, .5 if kind == "note_on" and velocity else 1.0,
                                   delta=.00016)
        self.assertEqual(len(notes), 12)
        self.assertEqual(len(sections), 2)
        self.assertAlmostEqual(sections[1], 1.0, delta=.00016)
        self.assertEqual(len(loudest), 6)
        for actual, expected in zip(loudest, [0, 0, .9, .9, 1.2, 1.2]):
            self.assertAlmostEqual(actual, expected, places=6)

    def test_first_detected_beat_keeps_leading_audio_and_aligns_to_a_quarter_note(self):
        result = self.run_process(OSCILI_TEST_BEATS_OUTPUT='{"beats":[0.2,0.7,1.0,1.55]}')
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        seconds, tick, tempo = 0.0, 0, 500000
        changes, notes = [], []
        for msg in mido.merge_tracks(midi.tracks):
            seconds += mido.tick2second(msg.time, midi.ticks_per_beat, tempo)
            tick += msg.time
            if msg.type == "set_tempo":
                tempo = msg.tempo
                changes.append((tick, seconds))
            elif msg.type == "note_on" and msg.velocity:
                notes.append(seconds)
        self.assertEqual([tick for tick, _ in changes], [0, 1920, 3840, 5760])
        for (_, seconds), expected in zip(changes, [0, .2, .7, 1.0]):
            self.assertAlmostEqual(seconds, expected, places=6)
        self.assertEqual(len(notes), 6)
        self.assertTrue(all(abs(seconds - .5) < .00016 for seconds in notes))

    def test_velocity_failure_preserves_previous_merge_and_cleans_partial_output(self):
        self.assertEqual(self.run_process().returncode, 0)
        previous = self.output.read_bytes()
        (self.song_dir / "Song with bass_(other)_BS-Roformer-SW.velocity.mid").unlink()
        failed = self.run_process(OSCILI_TEST_FAIL_STEM="other")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("Predict other velocity failed", failed.stderr)
        self.assertEqual(self.output.read_bytes(), previous)
        self.assertEqual(list(self.song_dir.glob("*pending*.mid")), [])
        self.assertEqual(self.run_process().returncode, 0)

    def test_loudness_failures_preserve_previous_merge(self):
        self.assertEqual(self.run_process().returncode, 0)
        previous = self.output.read_bytes()
        stem = self.song_dir / "Song with bass_(guitar)_BS-Roformer-SW.wav"
        original_audio = stem.read_bytes()
        stem.write_bytes(b"invalid audio")
        failure = self.run_process()
        self.assertNotEqual(failure.returncode, 0)
        self.assertIn("Probe stem audio", failure.stderr)
        self.assertEqual(self.output.read_bytes(), previous)
        stem.write_bytes(original_audio)
        self.assertEqual(self.run_process().returncode, 0)

    def test_cached_drum_and_vocal_audio_is_not_decoded_for_loudness(self):
        self.assertEqual(self.run_process().returncode, 0)
        previous = self.output.read_bytes()
        for name in ("drums", "vocals"):
            with self.subTest(stem=name):
                stem = self.song_dir / f"Song with bass_({name})_BS-Roformer-SW.wav"
                stem.write_bytes(b"invalid excluded audio must not affect loudness analysis")
                result = self.run_process()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.output.read_bytes(), previous)

    def test_k_weighting_selects_midrange_over_higher_energy_sub_bass(self):
        import array
        import math
        import wave

        self.assertEqual(self.run_process().returncode, 0)
        for name, amplitude, frequency in [
            ("piano", .5, 1000), ("guitar", .4, 1000), ("bass", .9, 20),
            ("vocals", 0, 1000), ("other", 0, 1000),
        ]:
            samples = array.array("h", (int(amplitude * 32767 * math.sin(2 * math.pi * frequency * i / 48000))
                                       for i in range(48000)))
            if sys.byteorder != "little":
                samples.byteswap()
            path = self.song_dir / f"Song with bass_({name})_BS-Roformer-SW.wav"
            with wave.open(str(path), "wb") as audio:
                audio.setparams((1, 2, 48000, 0, "NONE", "not compressed"))
                audio.writeframes(samples.tobytes())
        result = self.run_process()
        self.assertEqual(result.returncode, 0, result.stderr)
        midi = mido.MidiFile(self.output)
        selected = []
        for track in midi.tracks:
            tick = 0
            for msg in track:
                tick += msg.time
                if msg.type == "marker" and msg.text == "loudest":
                    selected.append((tick, track.name))
        self.assertEqual(sorted(selected), [(0, "Electric Guitar (clean)"), (0, "Piano")])

    def test_conflicting_stem_time_signatures_preserve_previous_merge(self):
        self.assertEqual(self.run_process().returncode, 0)
        previous = self.output.read_bytes()
        stem = self.song_dir / "Song with bass_(guitar)_BS-Roformer-SW.velocity.mid"
        midi = mido.MidiFile(stem)
        next(msg for track in midi.tracks for msg in track if msg.type == "time_signature").numerator = 3
        midi.save(stem)
        result = self.run_process()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Conflicting stem time signatures", result.stderr)
        self.assertEqual(self.output.read_bytes(), previous)


if __name__ == "__main__":
    unittest.main()
