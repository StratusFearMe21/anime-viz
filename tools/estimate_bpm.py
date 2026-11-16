#!/usr/bin/env python3
"""Estimate song tempo with Essentia TempoCNN; emit JSON on stdout."""

from __future__ import annotations

import argparse
from contextlib import redirect_stdout
import ctypes
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import site
import sys
import tempfile
from urllib.request import urlopen


MODEL_NAME = "deeptemp-k16-3.pb"
MODEL_URL = f"https://essentia.upf.edu/models/tempo/tempocnn/{MODEL_NAME}"
MODEL_SHA256 = "21c328332a221695dd6e8572728c617373064df882e8f81da6d88dc3a821e3b3"
MODEL_PATH = Path(__file__).resolve().parent / "checkpoints" / "tempocnn" / MODEL_NAME


def prepare_cuda_environment(argv: list[str], device: str):
    """Expose the locked NVIDIA wheel libraries before the ELF loader starts TF."""
    if sys.platform != "linux" or device == "cpu":
        return
    libraries = sorted(str(path) for root in site.getsitepackages()
                       for path in Path(root).glob("nvidia/*/lib") if path.is_dir())
    existing = [path for path in os.environ.get("LD_LIBRARY_PATH", "").split(os.pathsep) if path]
    missing = [path for path in libraries if path not in existing]
    if missing:
        environment = dict(os.environ, LD_LIBRARY_PATH=os.pathsep.join(missing + existing))
        os.execve(sys.executable, [sys.executable, str(Path(__file__).resolve()), *argv], environment)


def ensure_model(path: Path | None = None) -> Path:
    if path is not None:
        if not path.is_file():
            raise ValueError(f"TempoCNN model does not exist: {path}")
        return path
    if MODEL_PATH.is_file() and hashlib.sha256(MODEL_PATH.read_bytes()).hexdigest() == MODEL_SHA256:
        return MODEL_PATH
    MODEL_PATH.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        print(f"Downloading TempoCNN model: {MODEL_URL}", file=sys.stderr)
        with tempfile.NamedTemporaryFile(dir=MODEL_PATH.parent, suffix=".pending", delete=False) as output:
            temporary = Path(output.name)
            with urlopen(MODEL_URL, timeout=60) as response:
                shutil.copyfileobj(response, output)
        if hashlib.sha256(temporary.read_bytes()).hexdigest() != MODEL_SHA256:
            raise ValueError("TempoCNN model checksum mismatch")
        temporary.replace(MODEL_PATH)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    return MODEL_PATH


def tensorflow_device(requested: str) -> str:
    """Probe Essentia's own TensorFlow C runtime, rather than a separate Python TF/PyTorch build."""
    if requested == "cpu":
        os.environ["CUDA_VISIBLE_DEVICES"] = "-1"
    os.environ.setdefault("TF_FORCE_GPU_ALLOW_GROWTH", "true")
    from essentia import _essentia

    pointer, integer, string = ctypes.c_void_p, ctypes.c_int, ctypes.c_char_p
    # Resolve C API symbols through Essentia's extension and its bundled TF library.
    # This avoids loading a second, potentially incompatible TensorFlow runtime.
    signatures = {
        "TF_NewGraph": (pointer, []), "TF_DeleteGraph": (None, [pointer]),
        "TF_NewSessionOptions": (pointer, []), "TF_DeleteSessionOptions": (None, [pointer]),
        "TF_NewStatus": (pointer, []), "TF_DeleteStatus": (None, [pointer]),
        "TF_GetCode": (integer, [pointer]), "TF_Message": (string, [pointer]),
        "TF_NewSession": (pointer, [pointer, pointer, pointer]),
        "TF_CloseSession": (None, [pointer, pointer]), "TF_DeleteSession": (None, [pointer, pointer]),
        "TF_SessionListDevices": (pointer, [pointer, pointer]),
        "TF_DeviceListCount": (integer, [pointer]),
        "TF_DeviceListType": (string, [pointer, integer, pointer]),
        "TF_DeleteDeviceList": (None, [pointer]),
    }
    try:
        runtime = ctypes.CDLL(_essentia.__file__)
        for name, (result, args) in signatures.items():
            function = getattr(runtime, name)
            function.restype, function.argtypes = result, args
    except (AttributeError, OSError) as error:
        raise RuntimeError("Install the locked essentia-tensorflow build to use TempoCNN") from error
    graph, options, status = runtime.TF_NewGraph(), runtime.TF_NewSessionOptions(), runtime.TF_NewStatus()
    session = devices = None

    def check():
        if runtime.TF_GetCode(status) != 0:
            raise RuntimeError(runtime.TF_Message(status).decode())

    try:
        session = runtime.TF_NewSession(graph, options, status)
        check()
        devices = runtime.TF_SessionListDevices(session, status)
        check()
        cuda = False
        for index in range(runtime.TF_DeviceListCount(devices)):
            device_type = runtime.TF_DeviceListType(devices, index, status)
            check()
            cuda |= device_type == b"GPU"
    finally:
        if devices:
            runtime.TF_DeleteDeviceList(devices)
        if session:
            runtime.TF_CloseSession(session, status)
            runtime.TF_DeleteSession(session, status)
        runtime.TF_DeleteStatus(status)
        runtime.TF_DeleteSessionOptions(options)
        runtime.TF_DeleteGraph(graph)
    if requested == "cuda" and not cuda:
        raise ValueError("CUDA is unavailable in Essentia's TensorFlow runtime; check the NVIDIA driver and compatible CUDA/cuDNN libraries")
    return "cuda" if cuda else "cpu"


def estimate_bpm(song: Path, device: str = "auto", model_path: Path | None = None) -> dict:
    # Lazy imports keep --help and argument validation independent of Essentia.
    import numpy as np
    selected_device = tensorflow_device(device)
    from essentia.standard import MonoLoader, TempoCNN

    print(f"TempoCNN device: {selected_device}", file=sys.stderr)
    # Default TensorFlow placement prefers CUDA kernels when a GPU is registered.
    # Keep CUDA_VISIBLE_DEVICES intact in auto/cuda modes; only --device cpu hides GPUs.
    audio = MonoLoader(filename=str(song), sampleRate=11_025)()
    if audio.size == 0 or not np.isfinite(audio).all():
        raise ValueError("Audio is empty or contains nonfinite samples")
    audible = np.abs(audio) >= 0.0001  # -80 dBFS, matching the analysis trim.
    if not audible.any():
        raise ValueError("Cannot estimate BPM from a silent track")
    audio = audio[int(audible.argmax()):]
    bpm, local_bpm, probabilities = TempoCNN(
        graphFilename=str(ensure_model(model_path)), aggregationMethod="majority", lastPatchMode="repeat"
    )(audio)
    bpm = float(bpm)
    local_bpm, probabilities = np.asarray(local_bpm), np.asarray(probabilities)
    if not math.isfinite(bpm) or bpm <= 0 or local_bpm.ndim != 1 or local_bpm.size == 0:
        raise ValueError("TempoCNN returned no valid global or local BPM")
    if not np.isfinite(local_bpm).all() or (local_bpm <= 0).any():
        raise ValueError("TempoCNN returned invalid local BPM")
    if probabilities.shape != local_bpm.shape or not np.isfinite(probabilities).all() or ((probabilities < 0) | (probabilities > 1)).any():
        raise ValueError("TempoCNN returned invalid local probabilities")
    # Mean patch prediction probability, not a calibrated whole-song confidence.
    return {"bpm": bpm, "confidence": float(probabilities.mean()), "device": selected_device}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", type=Path)
    parser.add_argument("--device", choices=["auto", "cuda", "cpu"], default="auto")
    parser.add_argument("--model", type=Path, help="Use a local TempoCNN graph instead of the cached official model")
    args = parser.parse_args(argv)
    if not args.song.is_file():
        parser.error(f"Song does not exist: {args.song}")
    prepare_cuda_environment(sys.argv[1:] if argv is None else argv, args.device)
    try:
        # Preserve stdout as a machine-readable interface for the Rust process.
        with redirect_stdout(sys.stderr):
            result = estimate_bpm(args.song, args.device, args.model)
    except (ImportError, OSError, RuntimeError, ValueError) as error:
        parser.exit(1, f"BPM estimation failed: {error}\n")
    print(json.dumps(result, allow_nan=False))


if __name__ == "__main__":
    main()
