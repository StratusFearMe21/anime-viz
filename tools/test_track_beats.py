"""Beat tracking regressions; no checkpoints or audio downloads."""

import contextlib
import io
import json
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

import track_beats as tool


class BeatTrackingTests(unittest.TestCase):
    def test_requires_ordered_finite_beats_at_least_105_bpm(self):
        for beats in ([], [0], [0, 0], [1, 0], [-1, 0], [0, float("nan")],
                      [0, float("inf")], [0, .6], [0, .58], [0, 60 / 104.9]):
            with self.subTest(beats=beats), self.assertRaises(ValueError):
                tool.validate_beats(beats)
        self.assertEqual(tool.validate_beats([.2, .75, 1.1]), [.2, .75, 1.1])
        self.assertEqual(tool.validate_beats([0, 60 / 105]), [0, 60 / 105])

    def test_real_dbn_uses_105_bpm_floor_without_peak_correction(self):
        import torch
        processor = tool.postprocessor()
        beat = torch.full((600,), -8.0)
        downbeat = beat.clone()
        # A 29-frame grid is about 103.4 BPM and must be decoded faster.
        beat[::29] = 8.0
        downbeat[::116] = 8.0
        beats, downbeats = processor(beat, downbeat)
        tool.validate_beats(beats)
        self.assertGreater(len(beats), 12)
        self.assertTrue(np.all(np.diff(beats) <= 60 / 105 + 1e-9))
        self.assertTrue(set(downbeats).issubset(beats))
        self.assertFalse(processor.dbn.correct)

    def test_inference_preserves_untrimmed_waveform_and_decodes_logits_on_cpu(self):
        waveform = np.array([0, 0, .5, -.5], dtype=np.float32)
        logits = (Mock(), Mock())
        tracker = SimpleNamespace(signal2spect=Mock(return_value="spectrogram"),
                                  spect2frames=Mock(return_value=logits))
        processor = Mock(return_value=(np.array([.2, .7, 1.1]), np.array([.2])))
        import beat_this.inference as inference
        with patch.object(inference, "load_audio", return_value=(waveform, 22050)), \
                patch.object(inference, "Audio2Beats", return_value=tracker) as model, \
                patch.object(tool, "postprocessor", return_value=processor):
            result = tool.track_beats(Path("song.wav"), "cpu", "local.ckpt")
        model.assert_called_once_with(checkpoint_path="local.ckpt", device="cpu", float16=False, dbn=False)
        tracker.signal2spect.assert_called_once_with(waveform, 22050)
        processor.assert_called_once_with(logits[0].cpu.return_value, logits[1].cpu.return_value)
        self.assertEqual(result, {"beats": [.2, .7, 1.1], "device": "cpu"})

    def test_invalid_audio_fails_before_loading_model(self):
        import beat_this.inference as inference
        for waveform in (np.array([]), np.zeros(50), np.array([float("nan")])):
            with patch.object(inference, "load_audio", return_value=(waveform, 22050)), \
                    patch.object(inference, "Audio2Beats") as model, self.assertRaises(ValueError):
                tool.track_beats(Path("song.wav"), "cpu")
            model.assert_not_called()

    def test_cli_keeps_stdout_json_and_diagnostics_on_stderr(self):
        stdout, stderr = io.StringIO(), io.StringIO()

        def track(*args):
            print("model progress")
            return {"beats": [0, .5], "device": "cpu"}

        with patch.object(tool, "track_beats", side_effect=track), \
                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            tool.main(["song.wav", "--device", "cpu"])
        self.assertEqual(json.loads(stdout.getvalue())["beats"], [0, .5])
        self.assertEqual(stderr.getvalue(), "model progress\n")


if __name__ == "__main__":
    unittest.main()
