"""Run upstream Tsumugi velocity prediction on the PCM and MIDI from Rust."""

import argparse
from pathlib import Path
import sys

import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tools" / "tsumugi"))
from instrument_agnostic_amt.velocity.cli.infer_velocity import predict_velocity_for_stem_midis


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", type=Path)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("channels", type=int, choices=(1, 2))
    parser.add_argument("stem")
    parser.add_argument("midi", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()
    if not args.checkpoint.is_file():
        parser.error(f"missing cached velocity checkpoint: {args.checkpoint}")

    torch.set_num_threads(args.threads)
    pcm = np.fromfile(args.pcm, dtype="<f4").astype(np.float32, copy=False)
    waveform = pcm.reshape(-1, args.channels).T.copy()
    if args.channels == 1:
        waveform = np.repeat(waveform, 2, axis=0)
    predict_velocity_for_stem_midis(
        stem_midis={args.stem: args.midi},
        stem_audios={args.stem: args.pcm},
        output_midi_path=args.output,
        template_midi_path=args.midi,
        checkpoint_path=args.checkpoint,
        device="cpu",
        disable_tqdm=True,
        preloaded_waveforms={args.stem: torch.from_numpy(waveform)},
    )


if __name__ == "__main__":
    main()
