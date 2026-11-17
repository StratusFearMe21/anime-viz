"""MIDI integration regressions; run without installing SongFormer or Torch."""

import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

import mido

import mark_song_segments as tool


class DeviceSelectionTests(unittest.TestCase):
    def torch(self, cuda=False, xpu=False, mps=False, free=10 * 1024 ** 3):
        def device(name):
            kind, _, index = name.partition(":")
            return SimpleNamespace(type=kind, index=int(index) if index else None)

        return SimpleNamespace(
            cuda=SimpleNamespace(is_available=lambda: cuda, device_count=lambda: 1,
                                 mem_get_info=lambda index: (free, 12 * 1024 ** 3),
                                 set_device=lambda index: None, synchronize=lambda index: None),
            xpu=SimpleNamespace(is_available=lambda: xpu, device_count=lambda: 2,
                                set_device=lambda index: None, synchronize=lambda index: None),
            backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: mps)),
            zeros=lambda *args, **kwargs: None,
            device=device,
        )

    def test_auto_prefers_cuda_then_xpu_then_cpu(self):
        for cuda, xpu, expected in [(True, True, "cuda:0"), (False, True, "xpu:0"),
                                    (False, False, "cpu")]:
            self.assertEqual(tool.select_device("auto", self.torch(cuda, xpu)), expected)

    def test_songformer_skips_cuda_at_or_below_eight_gib_even_when_forced(self):
        for free in (4 * 1024 ** 3, 8 * 1024 ** 3):
            torch = self.torch(cuda=True, xpu=True, free=free)
            self.assertEqual(tool.select_device("auto", torch), "xpu:0")
            with self.assertRaisesRegex(ValueError, "strictly more than 8 GiB"):
                tool.select_device("cuda", torch)
        torch = self.torch(cuda=True, free=8 * 1024 ** 3 + 1)
        self.assertEqual(tool.select_device("auto", torch), "cuda:0")
        self.assertEqual(tool.select_device("cuda:0", torch), "cuda:0")

    def test_auto_can_use_mps(self):
        self.assertEqual(tool.select_device("auto", self.torch(mps=True)), "mps")

    def test_explicit_xpu_and_index(self):
        torch = self.torch(xpu=True)
        self.assertEqual(tool.select_device("xpu", torch), "xpu:0")
        self.assertEqual(tool.select_device("xpu:1", torch), "xpu:1")
        with self.assertRaisesRegex(ValueError, "index 2"):
            tool.select_device("xpu:2", torch)

    def test_unavailable_xpu_has_install_instructions(self):
        with self.assertRaisesRegex(ValueError, "--extra xpu"):
            tool.select_device("xpu", self.torch())

    def test_torch_without_xpu_backend(self):
        torch = self.torch()
        del torch.xpu
        self.assertEqual(tool.select_device("auto", torch), "cpu")
        with self.assertRaisesRegex(ValueError, "XPU is unavailable"):
            tool.select_device("xpu", torch)


class SegmentMarkerTests(unittest.TestCase):
    def test_json_mode_needs_only_audio_and_reserves_stdout_for_json(self):
        predictions = [
            {"start": 0, "end": 2.5, "label": "intro"},
            {"start": 2.5, "end": 5, "label": "verse"},
        ]

        def predict(*args):
            print("model progress")
            return predictions

        with tempfile.TemporaryDirectory() as directory:
            song = Path(directory) / "song.wav"
            song.touch()
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(tool, "predict_segments", side_effect=predict):
                with patch.object(tool, "add_markers") as add, patch.object(tool, "save_atomic") as save:
                    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                        self.assertEqual(tool.main([str(song), "--json"]), 0)
                    add.assert_not_called()
                    save.assert_not_called()
            self.assertEqual(json.loads(stdout.getvalue()), predictions)
            self.assertIn("model progress", stderr.getvalue())
            self.assertEqual(list(Path(directory).iterdir()), [song])

    def test_json_mode_rejects_midi_arguments_and_invalid_predictions(self):
        for args in [["song.wav"], ["song.wav", "song.mid", "--json"],
                     ["song.wav", "--json", "--output", "song.mid"]]:
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                tool.main(args)
        with tempfile.TemporaryDirectory() as directory:
            song = Path(directory) / "song.wav"
            song.touch()
            stdout = io.StringIO()
            with patch.object(tool, "predict_segments", return_value=[]):
                with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit):
                        tool.main([str(song), "--json"])
            self.assertEqual(stdout.getvalue(), "")

    def midi(self):
        midi = mido.MidiFile(type=1, ticks_per_beat=480)
        midi.tracks = [
            mido.MidiTrack([
                mido.MetaMessage("set_tempo", tempo=500_000),
                mido.MetaMessage("set_tempo", tempo=1_000_000, time=960),
                mido.MetaMessage("end_of_track", time=960),
            ]),
            mido.MidiTrack([
                mido.MetaMessage("marker", text="user cue", time=240),
                mido.Message("note_on", note=60, velocity=80, time=240),
                mido.Message("note_off", note=60, time=960),
                mido.MetaMessage("end_of_track"),
            ]),
        ]
        return midi

    def test_tempo_map_roundtrip_preserves_original_tracks_and_user_markers(self):
        midi = self.midi()
        original = [[msg.copy() for msg in track] for track in midi.tracks]
        segments = [(0.0, "intro"), (1.0, "verse"), (2.0, "chorus"), (5.0, "outro")]
        tool.add_markers(midi, segments)
        self.assertEqual(midi.tracks[:2], original)
        ticks, current = [], 0
        for msg in midi.tracks[-1]:
            current += msg.time
            if msg.type == "marker":
                ticks.append(current)
        self.assertEqual(ticks, [0, 960, 1440, 2880])
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "song.mid"
            tool.save_atomic(midi, output)
            loaded = mido.MidiFile(output)
        elapsed, markers = 0, []
        for msg in loaded:
            elapsed += msg.time
            if msg.type == "marker" and msg.text != "user cue":
                markers.append((elapsed, msg.text))
        self.assertEqual(markers, segments)
        self.assertEqual(loaded.tracks[:2], original)

    def test_rerun_replaces_own_track(self):
        midi = self.midi()
        tool.add_markers(midi, [(0, "intro"), (1, "verse")])
        tool.add_markers(midi, [(0, "chorus")])
        self.assertEqual(len(midi.tracks), 3)
        self.assertEqual([msg.text for msg in midi.tracks[-1] if msg.type == "marker"], ["chorus"])

    def test_type_zero_converts_without_changing_original_events(self):
        midi = mido.MidiFile(type=0)
        track = mido.MidiTrack([mido.Message("note_on", time=480)])
        midi.tracks = [track]
        tool.add_markers(midi, [(0.5, "verse")])
        self.assertEqual(midi.type, 1)
        self.assertIs(midi.tracks[0], track)
        self.assertEqual(midi.tracks[-1][1].time, 480)

    def test_smpte_including_drop_frame(self):
        for code, fps in [(-24, 24), (-25, 25), (-29, 30000 / 1001), (-30, 30)]:
            midi = mido.MidiFile(ticks_per_beat=code * 256 + 80)
            self.assertEqual(tool.seconds_to_tick(midi)(10), round(10 * fps * 80))

    def test_type_two_rejected(self):
        with self.assertRaisesRegex(ValueError, "Type 2"):
            tool.add_markers(mido.MidiFile(type=2), [(0, "intro")])

    def test_invalid_predictions_rejected(self):
        for result in [[], [{"start": -1, "end": 2, "label": "verse"}],
                       [{"start": 0, "end": float("nan"), "label": "verse"}],
                       [{"start": 0, "end": 1, "label": ""}],
                       [{"start": 0, "end": 2, "label": "verse"},
                        {"start": 1, "end": 3, "label": "chorus"}]]:
            with self.subTest(result=result), self.assertRaises(ValueError):
                tool.validate_segments(result)

    def test_cli_in_place_output_and_failed_inference(self):
        with tempfile.TemporaryDirectory() as directory:
            song = Path(directory) / "song.wav"
            source = Path(directory) / "song.mid"
            output = Path(directory) / "copy.mid"
            song.touch()
            self.midi().save(source)
            original = source.read_bytes()
            predictions = [{"start": 0, "end": 2, "label": "intro"}]
            with patch.object(tool, "predict_segments", return_value=predictions) as predict:
                with contextlib.redirect_stdout(io.StringIO()):
                    tool.main([str(song), str(source), "--output", str(output)])
                    self.assertEqual(source.read_bytes(), original)
                    tool.main([str(song), str(source)])
                self.assertEqual(predict.call_count, 2)
            self.assertEqual(source.read_bytes(), output.read_bytes())
            modified = source.read_bytes()
            with patch.object(tool, "predict_segments", side_effect=RuntimeError("inference failed")):
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                    tool.main([str(song), str(source)])
            self.assertEqual(source.read_bytes(), modified)

    def test_failed_serialization_leaves_original_and_no_temp_files(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "song.mid"
            output.write_bytes(b"original")
            midi = self.midi()
            with patch.object(midi, "save", side_effect=OSError("disk full")):
                with self.assertRaises(OSError):
                    tool.save_atomic(midi, output)
            self.assertEqual(output.read_bytes(), b"original")
            self.assertEqual(list(Path(directory).iterdir()), [output])


if __name__ == "__main__":
    unittest.main()
