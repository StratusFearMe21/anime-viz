"""Device routing regressions without accelerator hardware or model downloads."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import inference_device as policy
import run_inference as runner


class DevicePolicyTests(unittest.TestCase):
    def torch(self, memories=(), xpu=False, mps=False):
        cuda = SimpleNamespace(is_available=lambda: bool(memories), device_count=lambda: len(memories),
                               mem_get_info=lambda index: (memories[index], 24 * policy.GIB),
                               set_device=Mock(), synchronize=Mock())
        return SimpleNamespace(cuda=cuda,
                               xpu=SimpleNamespace(is_available=lambda: xpu, device_count=lambda: 1,
                                                   set_device=Mock(), synchronize=Mock()),
                               backends=SimpleNamespace(mps=SimpleNamespace(is_available=lambda: mps)), zeros=Mock())

    def test_songformer_strict_eight_gib_boundary_and_largest_free_device(self):
        for free, expected in [(8 * policy.GIB - 1, None), (8 * policy.GIB, None),
                               (8 * policy.GIB + 1, "cuda:0")]:
            self.assertEqual(policy.torch_device(self.torch([free]), "sections", "cuda"), expected)
        torch = self.torch([7 * policy.GIB, 10 * policy.GIB, 16 * policy.GIB])
        self.assertEqual(policy.torch_device(torch, "sections", "cuda"), "cuda:2")
        torch.cuda.set_device.assert_called_once_with(2)

    def test_only_songformer_is_gated_by_free_memory(self):
        for stage in policy.STAGES:
            with self.subTest(stage=stage):
                torch = self.torch([0])
                expected = None if stage == "sections" else "cuda:0"
                self.assertEqual(policy.torch_device(torch, stage, "cuda"), expected)

    def test_legacy_overrides_cannot_gate_other_stages_or_bypass_songformer_floor(self):
        overrides = dict.fromkeys((*policy.STAGES, "bpm"), 1024)
        overrides["sections"] = 1
        with patch.dict(os.environ, {"OSCILI_VRAM_GIB": json.dumps(overrides)}):
            self.assertEqual(policy.required_bytes("sections"), 8 * policy.GIB + 1)
            for stage in policy.STAGES:
                if stage != "sections":
                    with self.subTest(stage=stage):
                        self.assertEqual(policy.required_bytes(stage), 0)
                        self.assertEqual(policy.torch_device(self.torch([0]), stage, "cuda"), "cuda:0")

    def test_songformer_override_can_raise_the_strict_memory_requirement(self):
        with patch.dict(os.environ, {"OSCILI_VRAM_GIB": '{"sections":10}'}):
            self.assertEqual(policy.required_bytes("sections"), 10 * policy.GIB + 1)
            self.assertIsNone(policy.torch_device(self.torch([10 * policy.GIB]), "sections", "cuda"))
            self.assertEqual(policy.torch_device(self.torch([10 * policy.GIB + 1]), "sections", "cuda"), "cuda:0")

    def test_bad_songformer_budgets_fail(self):
        for value in ['[]', '{"unknown":1}', '{"sections":0}', '{"sections":true}',
                      '{"sections":NaN}', '{"sections":Infinity}', '{"sections":-1}', '{"sections":"8"}']:
            with patch.dict(os.environ, {"OSCILI_VRAM_GIB": value}), self.assertRaises(ValueError):
                policy.required_bytes("sections")

    def test_probe_failure_does_not_claim_no_cuda_and_visibility_is_untouched(self):
        with patch.object(policy.subprocess, "run", side_effect=FileNotFoundError):
            self.assertIsNone(policy.cuda_inventory())
        result = SimpleNamespace(stdout="GPU-first, 8192, 24576\nGPU-second, 10000, 16000\n")
        with patch.object(policy.subprocess, "run", return_value=result), patch.dict(os.environ, {"CUDA_VISIBLE_DEVICES": "1"}):
            self.assertEqual(policy.cuda_inventory()[0][1], 8 * policy.GIB)
            self.assertEqual(os.environ["CUDA_VISIBLE_DEVICES"], "1")

    def test_hardware_candidates_only_apply_memory_gate_to_songformer(self):
        for free, expected in [(0, ["xpu", "mps", "cpu"]),
                               (8 * policy.GIB, ["xpu", "mps", "cpu"]),
                               (8 * policy.GIB + 1, ["cuda", "xpu", "mps", "cpu"])]:
            with patch.object(policy, "cuda_inventory", return_value=[("GPU-one", free, 24 * policy.GIB)]), patch.object(policy, "intel_gpu_present", return_value=True), patch.object(policy.sys, "platform", "darwin"):
                self.assertEqual(list(policy.backend_candidates("sections")), expected)
                for stage in policy.STAGES:
                    if stage != "sections":
                        with self.subTest(stage=stage, free=free):
                            expected_backends = ["cuda", "cpu"] if stage in policy.CUDA_CPU_ONLY else ["cuda", "xpu", "mps", "cpu"]
                            self.assertEqual(list(policy.backend_candidates(stage)), expected_backends)

    def test_failed_hardware_probe_defers_to_worker_and_absent_cuda_is_skipped(self):
        for inventory, expected in [(None, ["cuda", "cpu"]), ([], ["cpu"])]:
            with patch.object(policy, "cuda_inventory", return_value=inventory):
                self.assertEqual(list(policy.backend_candidates("drums")), expected)

    def test_failed_runtime_memory_query_only_excludes_songformer(self):
        for stage in policy.STAGES:
            with self.subTest(stage=stage):
                torch = self.torch([policy.GIB])
                torch.cuda.mem_get_info = Mock(side_effect=RuntimeError("memory query failed"))
                expected = None if stage == "sections" else "cuda:0"
                self.assertEqual(policy.torch_device(torch, stage, "cuda"), expected)

    def test_runtime_availability_and_failed_initialization(self):
        torch = self.torch(xpu=True, mps=True)
        self.assertIsNone(policy.torch_device(torch, "guitar", "cuda"))
        self.assertEqual(policy.torch_device(torch, "guitar", "xpu"), "xpu:0")
        self.assertEqual(policy.torch_device(torch, "guitar", "mps"), "mps")
        torch = self.torch([12 * policy.GIB, 10 * policy.GIB])
        torch.zeros.side_effect = [RuntimeError("no kernel image is available"), None]
        self.assertEqual(policy.torch_device(torch, "guitar", "cuda"), "cuda:1")

    def test_accelerator_failures_are_distinguished_from_input_errors(self):
        for message in ["Resource exhausted: OOM when allocating tensor", "CUDA out of memory",
                        "aten::op is not implemented for the MPS device",
                        "Could not run aten::op with arguments from the XPU backend",
                        "The MPS framework doesn't support float64"]:
            self.assertTrue(policy.accelerator_failure(message), message)
        for message in ["could not run audio decoder", "checkpoint is missing", "permission denied",
                        "not implemented for CPU", "CUDA model download failed"]:
            self.assertFalse(policy.accelerator_failure(message), message)


class InferenceRunnerTests(unittest.TestCase):
    def test_provisioned_analysis_environment_only_handles_beats_and_sections(self):
        with patch.dict(os.environ, {"OSCILI_ANALYSIS_PYTHON": "/test/python"}):
            for stage in policy.STAGES:
                command, _ = runner.worker_command(stage, "cuda", ["song.wav"])
                self.assertEqual(command[0] == "/test/python", stage in {"sections", "beats"})
                if command[0] == "/test/python":
                    self.assertEqual(Path(command[1]), Path(runner.__file__).resolve())
                self.assertIn("--worker", command)
                self.assertIn("cuda", command)

    def test_cuda_uvx_backend_can_be_pinned_for_the_server(self):
        with patch.dict(os.environ, {}, clear=True):
            command, _ = runner.worker_command("separate", "cuda", [])
            self.assertEqual(command[command.index("--torch-backend") + 1], "auto")
        with patch.dict(os.environ, {"OSCILI_UVX_CUDA_BACKEND": "cu130"}):
            for backend, expected in [("cuda", "cu130"), ("cpu", "cpu"), ("xpu", "xpu")]:
                command, _ = runner.worker_command("separate", backend, [])
                self.assertEqual(command[command.index("--torch-backend") + 1], expected)

    def test_worker_environments_keep_xpu_and_cuda_torch_separate(self):
        cuda, environment = runner.worker_command("sections", "cuda", ["song.wav", "--json"])
        self.assertNotIn("--extra", cuda)
        self.assertEqual(environment["UV_PROJECT_ENVIRONMENT"], str(runner.TOOLS / ".venv-inference"))
        xpu, _ = runner.worker_command("sections", "xpu", ["song.wav", "--json"])
        self.assertEqual(xpu[xpu.index("--extra") + 1], "xpu")
        xpu, _ = runner.worker_command("bass", "xpu", [])
        self.assertIn("--no-sync", xpu)
        self.assertIn("--locked", xpu)
        self.assertIn("torch==2.13.0+xpu", xpu)
        self.assertIn("torchaudio==2.11.0+xpu", xpu)

    def test_beats_uses_the_tools_project_on_each_backend(self):
        for backend in ("cuda", "xpu", "mps", "cpu"):
            with self.subTest(backend=backend):
                command, _ = runner.worker_command("beats", backend, ["song.wav"])
                self.assertEqual(command[command.index("--project") + 1], str(runner.TOOLS))
                self.assertIn("--locked", command)
                self.assertNotIn("--no-sync", command)
                self.assertNotIn("beats", policy.CUDA_CPU_ONLY)

    def test_retry_runs_fresh_processes_and_preserves_json_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture = root / "worker.py"
            calls = root / "calls"
            fixture.write_text('''import json, os, sys
from pathlib import Path
with Path(os.environ["CALLS"]).open("a") as f:
    f.write(f"{sys.argv[1]} {os.getpid()}\\n")
if sys.argv[1] == "cuda":
    print("CUDA out of memory", file=sys.stderr)
    sys.exit(1)
if sys.argv[1] == "xpu":
    sys.exit(75)
print(json.dumps({"device": "cpu"}))
''')

            def command(stage, backend, arguments):
                return [sys.executable, str(fixture), backend], dict(os.environ, CALLS=str(calls))

            # Redirect the actual child stdout to a file; Python StringIO cannot
            # capture an inherited OS stdout descriptor.
            with patch.object(runner, "backend_candidates", return_value=iter(["cuda", "xpu", "cpu"])), patch.object(runner, "worker_command", side_effect=command):
                stdout = root / "stdout"
                original_popen = subprocess.Popen

                def popen(*args, **kwargs):
                    kwargs["stdout"] = output
                    return original_popen(*args, **kwargs)

                with stdout.open("w") as output, patch.object(runner.subprocess, "Popen", side_effect=popen):
                    self.assertEqual(runner.run_stage("sections", []), 0)
                self.assertEqual(json.loads(stdout.read_text()), {"device": "cpu"})
                attempts = [line.split() for line in calls.read_text().splitlines()]
                self.assertEqual([backend for backend, _ in attempts], ["cuda", "xpu", "cpu"])
                self.assertEqual(len({pid for _, pid in attempts}), 3)

    def test_decode_and_cpu_errors_stop_without_fallback(self):
        for backend, message in [("cuda", "decode failed"), ("cpu", "out of memory")]:
            process = Mock()
            process.__enter__ = Mock(return_value=process)
            process.__exit__ = Mock(return_value=False)
            process.stderr = [message]
            process.wait.return_value = 1
            with patch.object(runner, "backend_candidates", return_value=iter([backend, "mps"])), patch.object(runner, "worker_command", return_value=(["fixture"], {})) as command, patch.object(runner.subprocess, "Popen", return_value=process):
                self.assertEqual(runner.run_stage("sections", []), 1)
                self.assertEqual(command.call_count, 1)

    def test_drum_adapter_forces_both_models_to_cpu(self):
        core = SimpleNamespace(demix_stems_from_kit=Mock(), demix_kit_from_mix=Mock(),
                               transcribe_to_midi=Mock(), transcribe_audio_file=Mock())
        with patch.dict(sys.modules, {"adtof_plus_drum_transcription": SimpleNamespace(core=core)}):
            runner.drums(["--audio_path", "drums.wav", "--output_path", "drums.mid", "--no-input_is_mix"], "cpu")
        self.assertEqual(core.demix_stems_from_kit.keywords, {"device": "cpu"})
        self.assertEqual(core.transcribe_to_midi.keywords, {"device": "cpu"})
        core.transcribe_audio_file.assert_called_once_with("drums.wav", "drums.mid", False)

    def test_failed_separation_does_not_promote_partial_stems(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old = root / "song_(piano)_BS-Roformer-SW.wav"
            old.write_bytes(b"previous stem")

            def separator(**kwargs):
                instance = Mock()

                def separate(song):
                    self.assertEqual(instance.torch_device, "xpu:0")
                    (Path(kwargs["output_dir"]) / old.name).write_bytes(b"partial")
                    raise RuntimeError("out of memory")

                instance.separate.side_effect = separate
                return instance

            with patch.dict(sys.modules, {"torch": SimpleNamespace(device=lambda name: name),
                                         "audio_separator.separator": SimpleNamespace(Separator=separator)}):
                with self.assertRaisesRegex(RuntimeError, "out of memory"):
                    runner.separate([str(root / "song.wav"), "--model_filename", "model.ckpt", "--output_dir", directory], "xpu:0")
            self.assertEqual(old.read_bytes(), b"previous stem")
            self.assertEqual(list(root.iterdir()), [old])


if __name__ == "__main__":
    unittest.main()
