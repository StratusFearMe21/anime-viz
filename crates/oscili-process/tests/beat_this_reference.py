"""Run upstream Beat This! final0 and madmom on the Rust parity test PCM."""

import argparse
import json
import math
from pathlib import Path

from beat_this.inference import Audio2Frames
from beat_this.model.postprocessor import Postprocessor
from madmom.features.downbeats import DBNDownBeatTrackingProcessor
import numpy as np
import torch

def decode(beat, downbeat, **options):
    processor = Postprocessor(type="minimal")
    processor.type = "dbn"
    # Round the maximum interval down so madmom observes the requested tempo floor.
    frames_per_minute = 60.0 * processor.fps
    options["min_bpm"] = frames_per_minute / math.floor(frames_per_minute / options["min_bpm"])
    processor.dbn = DBNDownBeatTrackingProcessor(fps=processor.fps, **options)
    return [values.tolist() for values in processor(beat, downbeat)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    parser.add_argument("custom_dbn", type=json.loads)
    args = parser.parse_args()

    torch.set_num_threads(args.threads)
    tracker = Audio2Frames(checkpoint_path="final0", device="cpu", float16=False)
    waveform = np.fromfile(args.pcm, dtype="<f4").astype(np.float32, copy=False)
    beat, downbeat = tracker(waveform, 22_050)
    default = decode(
        beat, downbeat, beats_per_bar=[3, 4], min_bpm=105.0, max_bpm=215.0,
        num_tempi=60, transition_lambda=100, observation_lambda=16,
        correct=False, threshold=0.0,
    )
    custom = decode(beat, downbeat, **args.custom_dbn)
    args.output.write_text(
        json.dumps(([beat.tolist(), downbeat.tolist()], default, custom), allow_nan=False),
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
