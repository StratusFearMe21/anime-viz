# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = ["transkun==2.0.1", "torch==2.15.0", "torchaudio==2.11.1", "numpy"]
#
# [tool.uv.sources]
# torch = { index = "pytorch-cpu", marker = "sys_platform != 'darwin'" }
# torchaudio = { index = "pytorch-cpu", marker = "sys_platform != 'darwin'" }
#
# [[tool.uv.index]]
# name = "pytorch-cpu"
# url = "https://download.pytorch.org/whl/cpu"
# explicit = true
# ///
"""Run the original Transkun V2 transcription on the Rust parity test PCM."""

import argparse
from importlib.resources import files
import json
from pathlib import Path

import moduleconf
import numpy as np
import torch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("channels", type=int, choices=(1, 2))
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()

    torch.set_num_threads(args.threads)
    pretrained = files("transkun.pretrained")
    config = moduleconf.parseFromFile(str(pretrained / "2.0.conf"))["Model"]
    checkpoint = torch.load(pretrained / "2.0.pt", map_location="cpu", weights_only=True)
    state = checkpoint["best_state_dict"] if "best_state_dict" in checkpoint else checkpoint["state_dict"]
    model = config.module.TransKun(config.config).eval()
    model.load_state_dict(state)

    waveform = np.fromfile(args.pcm, dtype="<f4").astype(np.float32, copy=False).reshape(-1, args.channels)
    with torch.no_grad():
        events = model.transcribe(torch.from_numpy(waveform))
    # Oscili clips events to the original audio duration after stitching.
    duration = len(waveform) / model.fs
    predictions = [(event.pitch, event.velocity, event.start, min(event.end, duration))
                   for event in events if event.start < duration]
    args.output.write_text(json.dumps(predictions, allow_nan=False), encoding="utf-8")


if __name__ == "__main__":
    main()
