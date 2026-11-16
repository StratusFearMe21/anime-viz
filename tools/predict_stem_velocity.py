#!/usr/bin/env python3
"""Predict dynamics for one explicitly paired stem/MIDI in Tsumugi's uv project."""

import argparse
from pathlib import Path
import shutil
import sys


def predict(stem_name, audio, midi, output, device):
    import mido

    # Silence produces a valid empty MIDI. Upstream returns the input path without
    # writing an output in this case; preserve it explicitly for the merge cache.
    template = mido.MidiFile(midi)
    if not any(msg.type == "note_on" and msg.velocity > 0 for track in template.tracks for msg in track):
        shutil.copyfile(midi, output)
        return
    sys.path.insert(0, str(Path(__file__).resolve().parent / "tsumugi"))
    from instrument_agnostic_amt.velocity.cli.infer_velocity import predict_velocity_for_stem_midis

    predict_velocity_for_stem_midis(
        stem_midis={stem_name: midi},
        stem_audios={stem_name: audio},
        output_midi_path=output,
        template_midi_path=midi,
        device=device,
        apply_stem_gain_to_cc7=False,
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stem-name", required=True, choices=("guitar", "vocals", "other", "bass"))
    parser.add_argument("--audio", required=True, type=Path)
    parser.add_argument("--midi", required=True, type=Path)
    parser.add_argument("--output-midi", required=True, type=Path)
    parser.add_argument("--device", default="auto")
    args = parser.parse_args(argv)
    try:
        if not args.audio.is_file() or not args.midi.is_file():
            raise ValueError("Stem audio and input MIDI must both exist")
        predict(args.stem_name, args.audio, args.midi, args.output_midi, args.device)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
