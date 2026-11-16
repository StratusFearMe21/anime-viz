"""Exercise Essentia's interface and BPM JSON without decoding media or models."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import numpy as np

import estimate_bpm as tool


class BpmTests(unittest.TestCase):
    def run_estimator(self, audio, result=(130.0, [130.0, 130.0], [0.9, 0.7])):
        loader = Mock(return_value=audio)
        tracker = Mock(return_value=result)
        module = SimpleNamespace(MonoLoader=Mock(return_value=loader),
                                 TempoCNN=Mock(return_value=tracker))
        with patch.dict(sys.modules, {"essentia.standard": module}), patch.object(tool, "tensorflow_device", return_value="cuda") as device, patch.object(tool, "ensure_model", return_value=Path("model.pb")):
            estimate = tool.estimate_bpm(Path("track.flac"))
        device.assert_called_once_with("auto")
        return estimate, module, tracker

    def test_tempocnn_uses_11025_hz_and_all_audio_after_leading_silence(self):
        audio = np.array([0, 0.00001, -0.00001, -0.0001, 0.5, 0, 0.25, 0], dtype=np.float32)
        original = audio.copy()
        estimate, module, tracker = self.run_estimator(audio)
        module.MonoLoader.assert_called_once_with(filename="track.flac", sampleRate=11_025)
        module.TempoCNN.assert_called_once_with(graphFilename="model.pb", aggregationMethod="majority", lastPatchMode="repeat")
        np.testing.assert_array_equal(tracker.call_args.args[0], audio[3:])
        np.testing.assert_array_equal(audio, original)
        self.assertEqual(estimate, {"bpm": 130.0, "confidence": 0.8, "device": "cuda"})

    def test_empty_silent_and_nonfinite_audio_is_rejected(self):
        for values in [[], [0, 0.00001], [0, float("nan")], [float("inf")]]:
            with self.subTest(values=values), self.assertRaises(ValueError):
                self.run_estimator(np.array(values, dtype=np.float32))

    def test_invalid_results_are_rejected(self):
        for result in [(0, [130], [0.9]), (-1, [130], [0.9]),
                       (float("nan"), [130], [0.9]), (float("inf"), [130], [0.9]),
                       (130, [], []), (130, [0], [0.9]), (130, [float("nan")], [0.9]),
                       (130, [130], [float("nan")]), (130, [130], [-1]),
                       (130, [130], [1.1]), (130, [130, 130], [0.9])]:
            with self.subTest(result=result), self.assertRaises(ValueError):
                self.run_estimator(np.ones(100, dtype=np.float32), result)

    def test_cli_keeps_stdout_as_json_and_reports_errors_on_stderr(self):
        with tempfile.TemporaryDirectory() as directory:
            song = Path(directory) / "song.flac"
            song.touch()
            stdout, stderr = io.StringIO(), io.StringIO()

            def estimate(path, device, model):
                self.assertEqual(path, song)
                self.assertEqual(device, "auto")
                self.assertIsNone(model)
                print("library progress")
                return {"bpm": 130.0, "confidence": 0.8, "device": "cuda"}

            with patch.object(tool, "prepare_cuda_environment"), patch.object(tool, "estimate_bpm", side_effect=estimate), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                tool.main([str(song)])
            self.assertEqual(json.loads(stdout.getvalue())["bpm"], 130)
            self.assertIn("library progress", stderr.getvalue())
            with patch.object(tool, "prepare_cuda_environment"), patch.object(tool, "estimate_bpm", side_effect=RuntimeError("decode failed")), contextlib.redirect_stderr(stderr), self.assertRaises(SystemExit) as failure:
                tool.main([str(song)])
            self.assertEqual(failure.exception.code, 1)
            self.assertIn("decode failed", stderr.getvalue())

    def test_missing_song_fails_before_loading_essentia(self):
        with patch.object(tool, "estimate_bpm") as estimate, contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            tool.main(["/missing/oscili/song.flac"])
        estimate.assert_not_called()

    def test_model_download_is_checked_cached_and_failure_leaves_no_partial_file(self):
        payload = b"verified model"
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "models" / "model.pb"
            with patch.object(tool, "MODEL_PATH", target), patch.object(tool, "MODEL_SHA256", hashlib.sha256(payload).hexdigest()), patch.object(tool, "urlopen", return_value=io.BytesIO(payload)) as download:
                self.assertEqual(tool.ensure_model(), target)
                self.assertEqual(target.read_bytes(), payload)
                self.assertEqual(tool.ensure_model(), target)
                download.assert_called_once()
                target.write_bytes(b"corrupt cached data")
                download.return_value = io.BytesIO(b"incomplete download")
                with self.assertRaisesRegex(ValueError, "checksum"):
                    tool.ensure_model()
                self.assertEqual(target.read_bytes(), b"corrupt cached data")
                self.assertEqual(list(target.parent.glob("*.pending")), [])
                download.side_effect = OSError("network failure")
                with self.assertRaises(OSError):
                    tool.ensure_model()
                self.assertEqual(list(target.parent.glob("*.pending")), [])
            self.assertEqual(tool.ensure_model(target), target)
            with self.assertRaises(ValueError):
                tool.ensure_model(target.with_name("missing.pb"))

    def test_cuda_library_bootstrap_preserves_device_visibility_and_does_not_loop(self):
        with tempfile.TemporaryDirectory() as directory:
            library = Path(directory) / "nvidia" / "cuda_runtime" / "lib"
            library.mkdir(parents=True)
            with patch.object(tool.site, "getsitepackages", return_value=[directory]), patch.object(tool.sys, "platform", "linux"), patch.object(tool.os, "execve") as execute, patch.dict(os.environ, {"CUDA_VISIBLE_DEVICES": "1", "LD_LIBRARY_PATH": "/existing"}):
                tool.prepare_cuda_environment(["song.flac", "--device", "auto"], "auto")
                executable, args, environment = execute.call_args.args
                self.assertEqual(executable, sys.executable)
                self.assertEqual(args[-3:], ["song.flac", "--device", "auto"])
                self.assertEqual(environment["CUDA_VISIBLE_DEVICES"], "1")
                self.assertEqual(environment["LD_LIBRARY_PATH"], str(library) + os.pathsep + "/existing")
                execute.reset_mock()
                with patch.dict(os.environ, environment):
                    tool.prepare_cuda_environment(["song.flac"], "auto")
                tool.prepare_cuda_environment(["song.flac"], "cpu")
                execute.assert_not_called()

    def test_same_tensorflow_runtime_selects_cuda_or_falls_back_to_cpu(self):
        names = ["TF_NewGraph", "TF_DeleteGraph", "TF_NewSessionOptions", "TF_DeleteSessionOptions",
                 "TF_NewStatus", "TF_DeleteStatus", "TF_GetCode", "TF_Message", "TF_NewSession",
                 "TF_CloseSession", "TF_DeleteSession", "TF_SessionListDevices", "TF_DeviceListCount",
                 "TF_DeviceListType", "TF_DeleteDeviceList"]
        for available, requested, expected in [(True, "auto", "cuda"), (True, "cuda", "cuda"),
                                               (False, "auto", "cpu"), (False, "cpu", "cpu"),
                                               (False, "cuda", None)]:
            runtime = SimpleNamespace(**{name: Mock(return_value=1) for name in names})
            runtime.TF_GetCode.return_value = 0
            runtime.TF_DeviceListCount.return_value = 2 if available else 1
            runtime.TF_DeviceListType.side_effect = [b"CPU", b"GPU"] if available else [b"CPU"]
            module = SimpleNamespace(_essentia=SimpleNamespace(__file__="essentia.so"))
            with self.subTest(available=available, requested=requested), patch.dict(sys.modules, {"essentia": module}), patch.object(tool.ctypes, "CDLL", return_value=runtime), patch.dict(os.environ, {"CUDA_VISIBLE_DEVICES": "0"}):
                if expected is None:
                    with self.assertRaisesRegex(ValueError, "CUDA is unavailable"):
                        tool.tensorflow_device(requested)
                else:
                    self.assertEqual(tool.tensorflow_device(requested), expected)
                self.assertEqual(os.environ["CUDA_VISIBLE_DEVICES"], "-1" if requested == "cpu" else "0")
                runtime.TF_DeleteSession.assert_called_once()
                runtime.TF_DeleteDeviceList.assert_called_once()


if __name__ == "__main__":
    unittest.main()
