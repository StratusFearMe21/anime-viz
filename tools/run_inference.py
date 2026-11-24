#!/usr/bin/env python3
"""Run one offline stage with CUDA → XPU → MPS → CPU selection."""

import argparse
from contextlib import redirect_stdout
from functools import partial
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import traceback

from inference_device import (
    CUDA_CPU_ONLY, STAGES, accelerator_failure, backend_candidates, torch_device,
)

TOOLS = Path(__file__).resolve().parent
RETRY_DEVICE = 75


def worker_command(stage, backend, arguments):
    """Use each tool's own dependencies; do not modify the pinned submodule."""
    environment = dict(os.environ)
    analysis_python = environment.get("OSCILI_ANALYSIS_PYTHON") if stage in {"sections", "beats"} else None
    if analysis_python:
        command = [analysis_python]
    elif stage in {"separate", "piano", "drums"}:
        # onnxruntime-gpu has no macOS wheels; with [gpu] uv silently falls back
        # to the incompatible audio-separator 0.8. Torch models still use MPS.
        separator = "audio-separator[cpu]" if sys.platform == "darwin" else "audio-separator[gpu]"
        packages = {"separate": separator, "piano": "transkun",
                    "drums": "git+https://github.com/xavriley/adtof_plus_drum_transcription"}
        cuda_backend = environment.get("OSCILI_UVX_CUDA_BACKEND", "auto")
        command = ["uvx", "--python", "3.11", "--torch-backend",
                   cuda_backend if backend == "cuda" else "xpu" if backend == "xpu" else "cpu"]
        if stage == "separate":
            command += ["--with", "audioread"]
        if stage in {"separate", "piano"}:
            # librosa 0.9 and Transkun import pkg_resources, removed in setuptools 82.
            command += ["--with", "setuptools==81.0.0"]
        if stage == "drums":
            command += ["--prerelease", "allow"]
        command += ["--from", packages[stage]]
    else:
        project = TOOLS if stage in {"sections", "beats"} else TOOLS / "tsumugi"
        command = ["uv", "run", "--project", str(project), "--locked"]
        if project != TOOLS:
            command += ["--no-sync"]
            if backend == "xpu":
                # An ephemeral overlay leaves upstream's CUDA lock and venv intact.
                command += ["--with", "torch==2.13.0+xpu", "--with", "torchaudio==2.11.0+xpu",
                            "--index", "https://download.pytorch.org/whl/xpu"]
        elif backend == "xpu" or (sys.platform != "darwin" and backend == "cpu"):
            # Reuse the established tools XPU environment for CPU workers.
            command += ["--extra", "xpu"]
        else:
            # Keep CUDA/MPS workers separate from the tools XPU environment.
            environment["UV_PROJECT_ENVIRONMENT"] = str(TOOLS / ".venv-inference")
    if not analysis_python:
        command.append("python")
    command += [str(Path(__file__).resolve()), "--worker", "--stage", stage,
                "--backend", backend, "--", *arguments]
    return command, environment


def run_stage(stage, arguments):
    for backend in backend_candidates(stage):
        command, environment = worker_command(stage, backend, arguments)
        print(f"{stage}: trying {backend}...", file=sys.stderr)
        # Inherit stdout so JSON remains untouched. Stream stderr live and retain
        # a bounded tail for tools which turn exceptions into CLI exit statuses.
        with subprocess.Popen(command, cwd=TOOLS / "tsumugi" if stage not in {"separate", "piano", "drums", "sections", "beats"} else None,
                              env=environment, stderr=subprocess.PIPE, text=True) as process:
            tail = ""
            for line in process.stderr:
                print(line, end="", file=sys.stderr)
                tail = (tail + line)[-65536:]
            status = process.wait()
        if status == 0:
            return 0
        unavailable_wheel = backend == "xpu" and any(text in tail.lower() for text in (
            "no solution found", "no matching distribution", "no wheels with a matching"))
        if backend != "cpu" and (status == RETRY_DEVICE or accelerator_failure(tail) or unavailable_wheel):
            print(f"{stage}: {backend} unavailable or insufficient; trying the next device.", file=sys.stderr)
            continue
        return status if status > 0 else 1
    return 1


def separate(arguments, device):
    from audio_separator.separator import Separator
    import torch

    parser = argparse.ArgumentParser()
    parser.add_argument("song", type=Path)
    parser.add_argument("--model_filename", required=True)
    parser.add_argument("--output_dir", required=True, type=Path)
    args = parser.parse_args(arguments)
    # Promote all six stems only after successful inference. A failed attempt
    # cannot become reusable stem audio on the next processing run.
    with tempfile.TemporaryDirectory(prefix=".separation-", dir=args.output_dir) as directory:
        separator = Separator(output_dir=directory, output_format=args.song.suffix[1:].upper())
        separator.torch_device = torch.device(device)
        separator.onnx_execution_provider = ["CPUExecutionProvider"]
        separator.load_model(model_filename=args.model_filename)
        outputs = separator.separate(str(args.song))
        for output in outputs:
            path = Path(directory) / output
            path.replace(args.output_dir / path.name)


def drums(arguments, device):
    from adtof_plus_drum_transcription import core

    parser = argparse.ArgumentParser()
    parser.add_argument("--audio_path", required=True)
    parser.add_argument("--output_path", required=True)
    parser.add_argument("--no-input_is_mix", action="store_true")
    args = parser.parse_args(arguments)
    # Upstream's CLI has no device switch. Pass devices to BOTH neural models,
    # retaining its MIDI assembly and energy-derived velocities unchanged.
    core.demix_stems_from_kit = partial(core.demix_stems_from_kit, device=device)
    core.demix_kit_from_mix = partial(core.demix_kit_from_mix, device=device)
    # ADToF asserts this exact spelling; torch's current device selects the GPU.
    core.transcribe_to_midi = partial(core.transcribe_to_midi, device=device.split(":")[0])
    core.transcribe_audio_file(args.audio_path, args.output_path, not args.no_input_is_mix)


def run_worker(stage, backend, arguments):
    if stage in CUDA_CPU_ONLY and backend not in {"cuda", "cpu"}:
        return RETRY_DEVICE
    import torch
    device = torch_device(torch, stage, backend)
    if device is None:
        print(f"{stage}: no suitable {backend} device in this Python environment", file=sys.stderr)
        return RETRY_DEVICE
    print(f"{stage}: selected {device}", file=sys.stderr)
    if stage in {"separate", "drums"}:
        with redirect_stdout(sys.stderr):
            (separate if stage == "separate" else drums)(arguments, device)
        return 0
    if stage == "piano":
        from transkun.transcribe import main
        sys.argv = ["transkun", *arguments, "--device", device]
        with redirect_stdout(sys.stderr):
            main()
        return 0
    scripts = {"sections": "mark_song_segments.py", "beats": "track_beats.py",
               "velocity": "predict_stem_velocity.py"}
    if stage in scripts:
        sys.argv = [str(TOOLS / scripts[stage]), *arguments, "--device", device]
        runpy.run_path(sys.argv[0], run_name="__main__")
    else:
        sys.path.insert(0, str(TOOLS / "tsumugi"))
        sys.argv = ["instrument_agnostic_amt.amt.cli.infer", *arguments, "--device", device]
        with redirect_stdout(sys.stderr):
            runpy.run_module(sys.argv[0], run_name="__main__")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", choices=STAGES, required=True)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--backend", choices=("cuda", "xpu", "mps", "cpu"), default="cpu", help=argparse.SUPPRESS)
    parser.add_argument("arguments", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    arguments = args.arguments[1:] if args.arguments[:1] == ["--"] else args.arguments
    try:
        return run_worker(args.stage, args.backend, arguments) if args.worker else run_stage(args.stage, arguments)
    except Exception as error:
        traceback.print_exc(file=sys.stderr)
        if args.worker and args.backend != "cpu" and accelerator_failure(str(error)):
            return RETRY_DEVICE
        return 1


if __name__ == "__main__":
    sys.exit(main())
