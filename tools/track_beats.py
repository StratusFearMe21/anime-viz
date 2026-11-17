#!/usr/bin/env python3
"""Track the full, untrimmed song with Beat This! and print beat timestamps as JSON."""

import argparse
from contextlib import redirect_stdout
import json
import math
from pathlib import Path
import sys

from inference_device import torch_device

MIN_BPM = 105.0


def postprocessor():
    from beat_this.model.postprocessor import Postprocessor
    from madmom.features.downbeats import DBNDownBeatTrackingProcessor

    processor = Postprocessor(type="minimal")
    processor.type = "dbn"
    # madmom rounds its maximum beat interval to whole frames. Round down
    # first so a requested 105 BPM floor cannot admit 29-frame (103.4 BPM) beats.
    max_interval_frames = math.floor(60.0 * processor.fps / MIN_BPM)
    dbn_min_bpm = 60.0 * processor.fps / max_interval_frames
    processor.dbn = DBNDownBeatTrackingProcessor(
        beats_per_bar=[3, 4], min_bpm=dbn_min_bpm, max_bpm=215.0,
        fps=processor.fps, transition_lambda=100,
        correct=False, threshold=0.0,
    )
    return processor


def validate_beats(beats):
    beats = [float(value) for value in beats]
    if len(beats) < 2 or any(not math.isfinite(t) or t < 0 for t in beats):
        raise ValueError("Beat This! must return at least two finite, nonnegative beats")
    if any(not 0 < b - a <= 60 / MIN_BPM + 1e-9 for a, b in zip(beats, beats[1:])):
        raise ValueError(f"Beat This! beats must increase and respect the {MIN_BPM:g} BPM minimum")
    return beats


def track_beats(song, device="auto", model="final0"):
    import numpy as np
    import torch
    from beat_this.inference import Audio2Beats, load_audio

    backend = device.split(":")[0]
    if backend == "auto":
        device = next((candidate for backend in ("cuda", "xpu", "mps", "cpu")
                       if (candidate := torch_device(torch, "beats", backend)) is not None), None)
    else:
        requested = torch.device(device)
        if backend in {"cuda", "xpu"}:
            runtime = getattr(torch, backend, None)
            index = requested.index if requested.index is not None else 0
            if runtime is None or not runtime.is_available() or index >= runtime.device_count():
                raise RuntimeError(f"{device} device unavailable")
        elif backend not in {"cpu", "mps"} or torch_device(torch, "beats", backend) is None:
            raise RuntimeError(f"{device} device unavailable")
    if device is None:
        raise RuntimeError("No beat tracking device available")
    signal, sample_rate = load_audio(str(song))
    if signal.size == 0 or not np.isfinite(signal).all() or not np.any(signal):
        raise ValueError("Cannot track empty, silent or nonfinite audio")
    tracker = Audio2Beats(checkpoint_path=model, device=device, float16=False, dbn=False)
    # Upstream's DBN postprocessing is configurable through its madmom processor.
    # Disable peak correction so it cannot move beats outside the tempo bounds;
    # retain all frames so quiet passages do not introduce gaps in the beat grid.
    tracker.frames2beats = postprocessor()
    logits = tracker.spect2frames(tracker.signal2spect(signal, sample_rate))
    # DBN decoding is CPU work; avoid float64 operations on MPS/Intel devices.
    beats, _downbeats = tracker.frames2beats(*(logit.cpu() for logit in logits))
    return {"beats": validate_beats(beats), "device": device}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("song", type=Path)
    parser.add_argument("--device", default="auto")
    parser.add_argument("--model", default="final0", help="Beat This! checkpoint name or local path")
    args = parser.parse_args(argv)
    try:
        # Imports, model downloads and inference may print progress to stdout.
        with redirect_stdout(sys.stderr):
            result = track_beats(args.song, args.device, args.model)
        print(json.dumps(result, allow_nan=False))
    except Exception as error:
        print(f"Beat This! failed: {error}", file=sys.stderr)
        raise


if __name__ == "__main__":
    main()
