"""Run the pinned Hugging Face SongFormer on the Rust parity test PCM."""

import argparse
import json
from pathlib import Path
import sys

import numpy as np
import torch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()

    sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tools"))
    from export_songformer_onnx import REVISION, load_model

    torch.set_num_threads(args.threads)
    waveform = np.fromfile(args.pcm, dtype="<f4").astype(np.float32, copy=False)
    model, _ = load_model(REVISION)
    with torch.inference_mode():
        sections = model(waveform)
    rows = [(section["start"], section["end"], section["label"]) for section in sections]
    args.output.write_text(json.dumps(rows, allow_nan=False), encoding="utf-8")


if __name__ == "__main__":
    main()
