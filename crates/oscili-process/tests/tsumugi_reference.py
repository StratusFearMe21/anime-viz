"""Run upstream Tsumugi transcription on the Rust test PCM."""

import argparse
import json
from pathlib import Path
import sys

import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tools" / "tsumugi"))
from instrument_agnostic_amt.amt.cli.infer import load_model
from instrument_agnostic_amt.amt.inference.types import InferenceSettings
from instrument_agnostic_amt.amt.inference.windowed import decode_notes
from instrument_agnostic_amt.taxonomy.instrument_classes import (
    INSTRUMENT_CLASSES,
    get_program_number_from_class_id,
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", type=Path)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("channels", type=int, choices=(1, 2))
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()
    if not args.checkpoint.is_file():
        parser.error(f"missing cached transcription checkpoint: {args.checkpoint}")

    torch.set_num_threads(args.threads)
    device = torch.device("cpu")
    model, config, training = load_model(args.checkpoint, device=device)
    window_ms = int(training.get("window_ms") or 8000)
    settings = InferenceSettings(
        window_ms=window_ms,
        stride_ms=window_ms // 2,
        track_batch_size=int(training.get("semi_crf_track_batch_size") or 128),
        window_batch_size=1,
        merge_gap_ms=None,
        merge_onset_ms=50.0,
        silence_gate_rms_dbfs=-72.0,
        note_bias=0.0,
        disable_tqdm=True,
        instrument_probability_mode="softmax" if training.get("instrument_loss_type") == "ce" else "sigmoid",
    )
    pcm = np.fromfile(args.pcm, dtype="<f4").astype(np.float32, copy=False)
    waveform = torch.from_numpy(pcm.reshape(-1, args.channels).T.copy())
    notes, _ = decode_notes(
        model,
        config,
        waveform,
        instrument_filter_id=None,
        device=device,
        amp_enabled=False,
        amp_dtype=torch.float32,
        settings=settings,
        velocity=100,
    )
    predictions = [
        (
            note.pitch,
            note.slot_index,
            INSTRUMENT_CLASSES[note.instrument_id],
            get_program_number_from_class_id(note.instrument_id),
            note.start_sample / config.sample_rate,
            note.end_sample / config.sample_rate,
        )
        for note in notes
    ]
    args.output.write_text(json.dumps(predictions, allow_nan=False), encoding="utf-8")


if __name__ == "__main__":
    main()
