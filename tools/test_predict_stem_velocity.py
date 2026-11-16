"""Verify explicit stem pairing without model downloads or accelerator access."""

import contextlib
import io
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import mido

import predict_stem_velocity as tool


class StemVelocityTests(unittest.TestCase):
    def test_vocals_are_paired_explicitly_and_template_timing_is_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio, midi, output = root / "bass in title_(vocals).flac", root / "vocal.mid", root / "velocity.mid"
            audio.touch()
            template = mido.MidiFile()
            template.tracks.append(mido.MidiTrack([
                mido.MetaMessage("track_name", name="melody"),
                mido.MetaMessage("set_tempo", tempo=750_000),
                mido.Message("note_on", note=60, velocity=80, time=480),
                mido.Message("note_off", note=60, time=960),
                mido.MetaMessage("end_of_track"),
            ]))
            template.save(midi)

            def predict(**kwargs):
                self.assertEqual(kwargs["stem_midis"], {"vocals": midi})
                self.assertEqual(kwargs["stem_audios"], {"vocals": audio})
                self.assertEqual(kwargs["template_midi_path"], midi)
                self.assertFalse(kwargs["apply_stem_gain_to_cc7"])
                result = mido.MidiFile(kwargs["template_midi_path"])
                result.tracks[0][2].velocity = 47
                result.save(kwargs["output_midi_path"])

            mock = Mock(side_effect=predict)
            module = SimpleNamespace(predict_velocity_for_stem_midis=mock)
            with patch.dict(sys.modules, {"instrument_agnostic_amt.velocity.cli.infer_velocity": module}):
                with patch.object(sys, "path", sys.path.copy()):
                    tool.main(["--stem-name", "vocals", "--audio", str(audio), "--midi", str(midi),
                               "--output-midi", str(output)])
            mock.assert_called_once()
            result = mido.MidiFile(output)
            self.assertEqual(result.tracks[0][2].velocity, 47)
            self.assertEqual([msg.time for msg in result.tracks[0]], [msg.time for msg in template.tracks[0]])
            self.assertEqual(mido.MidiFile(midi).tracks, template.tracks)

    def test_empty_midi_is_copied_without_loading_model(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            audio, midi, output = root / "silent.flac", root / "empty.mid", root / "velocity.mid"
            audio.touch()
            template = mido.MidiFile()
            template.tracks.append(mido.MidiTrack([mido.MetaMessage("end_of_track", time=960)]))
            template.save(midi)
            tool.predict("other", audio, midi, output, "cpu")
            self.assertEqual(output.read_bytes(), midi.read_bytes())

    def test_missing_audio_fails_without_writing_output(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "velocity.mid"
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                tool.main(["--stem-name", "bass", "--audio", "missing.flac", "--midi", "missing.mid",
                           "--output-midi", str(output)])
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
