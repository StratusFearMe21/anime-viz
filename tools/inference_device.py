"""Inference device policy; imports no ML runtime until a worker needs it."""

import json
import math
import os
from pathlib import Path
import subprocess
import sys

GIB = 1024 ** 3
# Conservative starting budgets, NOT measured peak usage. Activations and audio
# length also matter, so workers must still handle an accelerator OOM.
VRAM_GIB = {
    "separate": 8, "piano": 4, "drums": 4, "guitar": 4, "vocals": 4,
    "other": 4, "bass": 8, "velocity": 4, "sections": 8, "bpm": 1,
}
CUDA_CPU_ONLY = {"drums", "bpm"}


def required_bytes(stage):
    overrides = json.loads(os.environ.get("OSCILI_VRAM_GIB", "{}"))
    if not isinstance(overrides, dict) or overrides.keys() - VRAM_GIB.keys():
        raise ValueError("OSCILI_VRAM_GIB must be a JSON object with known inference stage names")
    for value in overrides.values():
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value <= 0:
            raise ValueError("OSCILI_VRAM_GIB budgets must be finite positive numbers")
    budget = overrides.get(stage, VRAM_GIB[stage])
    if stage == "sections":
        # SongFormer has a mandatory STRICTLY greater than 8 GiB free rule,
        # including when an override attempts to lower its budget.
        return max(8 * GIB, int(budget * GIB)) + 1
    # Leave room for the display, runtime initialization and concurrent users.
    return int((budget + 0.5) * GIB)


def cuda_inventory():
    """Query NVIDIA independently of CUDA/XPU Torch wheel selection.

    Return None when nvidia-smi cannot query devices; workers then probe CUDA
    themselves. Never turn a failed probe into a claim that CUDA is absent.
    """
    try:
        result = subprocess.run(
            ["nvidia-smi", "--query-gpu=uuid,memory.free,memory.total", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, timeout=10, check=True,
        )
        devices = []
        for row in result.stdout.splitlines():
            uuid, free, total = (field.strip() for field in row.split(","))
            devices.append((uuid, int(float(free) * 1024 ** 2), int(float(total) * 1024 ** 2)))
        return devices
    except (OSError, subprocess.SubprocessError, ValueError):
        return None


def intel_gpu_present():
    """Avoid installing XPU wheels on hosts without an Intel GPU."""
    if sys.platform == "linux":
        for device in Path("/sys/class/drm").glob("card[0-9]*/device"):
            try:
                if (device / "vendor").read_text().strip() == "0x8086":
                    return True
            except OSError:
                continue
    elif sys.platform == "win32":
        try:
            result = subprocess.run(
                ["powershell", "-NoProfile", "-Command",
                 "(Get-CimInstance Win32_VideoController).AdapterCompatibility"],
                capture_output=True, text=True, timeout=10, check=True,
            )
            return "intel" in result.stdout.lower()
        except (OSError, subprocess.SubprocessError):
            pass
    return False


def backend_candidates(stage):
    required = required_bytes(stage)
    inventory = cuda_inventory()
    if inventory is None or any(free >= required for _, free, _ in inventory):
        yield "cuda"
    elif inventory:
        free = max(free for _, free, _ in inventory)
        comparison = ">" if stage == "sections" else ">="
        print(f"{stage}: skipping CUDA ({free / GIB:.1f} GiB free; need {comparison}{required / GIB:.1f} GiB including reserve)", file=sys.stderr)
    if stage not in CUDA_CPU_ONLY:
        if intel_gpu_present():
            yield "xpu"
        if sys.platform == "darwin":
            yield "mps"
    yield "cpu"


def torch_device(torch, stage, backend):
    """Return a usable logical device in THIS environment, honoring visibility."""
    required = required_bytes(stage)
    if backend == "cpu":
        return "cpu"
    if backend == "mps":
        mps = getattr(getattr(torch, "backends", None), "mps", None)
        return "mps" if mps is not None and mps.is_available() else None
    runtime = getattr(torch, backend, None)
    if runtime is None or not runtime.is_available():
        return None
    candidates = []
    for index in range(runtime.device_count()):
        try:
            if backend == "cuda":
                free, total = runtime.mem_get_info(index)
                print(f"{stage}: cuda:{index}: {free / GIB:.1f}/{total / GIB:.1f} GiB free/total", file=sys.stderr)
                if free < required:
                    continue
            else:
                free = 0
            candidates.append((free, index))
        except RuntimeError as error:
            print(f"{stage}: cannot query {backend}:{index}: {error}", file=sys.stderr)
    for _, index in sorted(candidates, key=lambda item: (-item[0], item[1])):
        device = f"{backend}:{index}"
        try:
            # Also reject unsupported GPU architectures / unusable drivers.
            torch.zeros(1, device=device)
            runtime.synchronize(index)
            runtime.set_device(index)
            return device
        except RuntimeError as error:
            print(f"{stage}: cannot initialize {device}: {error}", file=sys.stderr)
    return None


def accelerator_failure(message):
    """Retry accelerator failures, while preserving model, decode and I/O errors."""
    message = message.lower()
    if any(token in message for token in (
        "out of memory", "outofmemory", "resource_exhausted", "resource exhausted",
        "oom when allocating", "cuda_error_out_of_memory", "cublas_status_alloc_failed",
        "cuda is unavailable", "no cuda gpus are available", "not compiled with cuda",
        "no kernel image is available", "cuda-capable device", "cuda driver version is insufficient",
        "songformer requires strictly more than 8 gib",
    )):
        return True
    return any(name in message for name in ("cuda", "xpu", "mps")) and any(
        token in message for token in ("could not run", "not implemented", "not supported",
                                       "does not support", "doesn't support"))
