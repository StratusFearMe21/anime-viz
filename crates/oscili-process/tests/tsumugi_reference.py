"""Run upstream Tsumugi transcription and velocity prediction on the Rust test PCM."""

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
from instrument_agnostic_amt.velocity.cli.infer_velocity import load_velocity_model
from instrument_agnostic_amt.velocity.stems import STEM_CLASS_BY_NAME


@torch.inference_mode()
def predict_velocities(checkpoint, stem, waveform, sample_rate, notes):
    model, config = load_velocity_model(checkpoint, device="cpu")
    if config.sample_rate != sample_rate:
        raise ValueError("transcription and velocity checkpoints must use the same sample rate")
    if waveform.shape[0] == 1:
        waveform = waveform.expand(2, -1).contiguous()

    # Match the upstream velocity pass's independent eight-second windows.
    # Query finalized notes directly to preserve their sample times and slots.
    window_samples = 8 * sample_rate
    stem_class = torch.tensor([[STEM_CLASS_BY_NAME[stem]]])
    velocities = [0] * len(notes)
    for start in range(0, waveform.shape[-1], window_samples):
        indices = [i for i, note in enumerate(notes) if start <= note.start_sample < start + window_samples]
        if not indices:
            continue
        queries = [notes[i] for i in indices]
        instruments = [note.instrument_id for note in queries]
        outputs = model(
            waveform[None, None, :, start:start + window_samples],
            note_start_seconds=torch.tensor([[(note.start_sample - start) / sample_rate for note in queries]]),
            note_end_seconds=torch.tensor([[(note.end_sample - start) / sample_rate for note in queries]]),
            note_pitch=torch.tensor([[note.pitch for note in queries]]),
            note_program=torch.tensor([[get_program_number_from_class_id(i) for i in instruments]]),
            note_is_drum=torch.tensor([[int(INSTRUMENT_CLASSES[i] == "drums") for i in instruments]]),
            note_stem_index=torch.zeros((1, len(queries)), dtype=torch.long),
            stem_class_id=stem_class,
            include_stem_gain=False,
        )
        for index, velocity in zip(indices, outputs["velocity_expected"][0].round().clamp(1, 127).long().tolist()):
            velocities[index] = velocity
    assert all(1 <= velocity <= 127 for velocity in velocities)
    return velocities


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", type=Path)
    parser.add_argument("velocity_checkpoint", type=Path)
    parser.add_argument("stem", choices=STEM_CLASS_BY_NAME)
    parser.add_argument("pcm", type=Path)
    parser.add_argument("channels", type=int, choices=(1, 2))
    parser.add_argument("output", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()
    if not args.velocity_checkpoint.is_file():
        parser.error(f"missing cached velocity checkpoint: {args.velocity_checkpoint}")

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
    velocities = predict_velocities(args.velocity_checkpoint, args.stem, waveform, config.sample_rate, notes)
    predictions = [
        (
            note.pitch,
            note.slot_index,
            INSTRUMENT_CLASSES[note.instrument_id],
            get_program_number_from_class_id(note.instrument_id),
            velocity,
            note.start_sample / config.sample_rate,
            note.end_sample / config.sample_rate,
        )
        for note, velocity in zip(notes, velocities)
    ]
    args.output.write_text(json.dumps(predictions, allow_nan=False), encoding="utf-8")


if __name__ == "__main__":
    main()
