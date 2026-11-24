#!/usr/bin/env python3
"""Export Tsumugi's per-stem MIDI velocity predictor to a single ONNX model."""

import argparse
from copy import deepcopy
import json
import os
from pathlib import Path

from onnx_export import export_pair
from onnx_verification import Verification, add_verification_arguments

import torch
from torch import nn

from export_tsumugi_onnx import RealCQT, TOOLS_DIR, TSUMUGI_DIR, verification_audio
from instrument_agnostic_amt.amt.modeling.backbone import BackboneOutput
from instrument_agnostic_amt.velocity.cli.infer_velocity import (
    DEFAULT_VELOCITY_CHECKPOINT_FILENAME,
    ensure_velocity_checkpoint,
)
from instrument_agnostic_amt.velocity.modeling.checkpoints import select_state_dict
from instrument_agnostic_amt.velocity.modeling.model import VelocityModelConfig, VelocityPredictionModel
from instrument_agnostic_amt.velocity.stems import STEM_CLASS_BY_NAME, UNKNOWN_STEM_CLASS


INPUT_NAMES = (
    "waveform", "note_start_seconds", "note_end_seconds", "note_pitch",
    "note_program", "note_is_drum", "stem_class_id",
)
OUTPUT_NAMES = ("velocity_logits", "velocity_expected", "velocities")


def frame_count(waveform, hop):
    return (waveform.shape[-1] + hop - 1) // hop


class DynamicBackbone(nn.Module):
    """Keep the sample and frame dimensions in the traced graph."""

    def __init__(self, backbone, optimized):
        super().__init__()
        self.backbone = backbone
        extractor = backbone.feature_extractor
        extractor.cqt = RealCQT(extractor.cqt, optimized=optimized)

    def forward(self, audio):
        backbone = self.backbone
        extractor = backbone.feature_extractor
        bands = backbone.stem(extractor(audio).spec).permute(0, 2, 3, 1)
        batch, steps, band_count, width = bands.shape
        pitches = backbone.pitch_query_embed(backbone.midi_pitches)
        pitch_tokens = pitches[None, None].expand(batch, steps, -1, -1)
        tokens = torch.cat((bands + backbone.band_type_embed, pitch_tokens + backbone.pitch_type_embed), dim=2)
        count = tokens.shape[2]
        for time_transformer, band_transformer in backbone.layers:
            tokens = band_transformer(tokens.reshape(batch * steps, count, width).contiguous())
            tokens = tokens.reshape(batch, steps, count, width).transpose(1, 2).contiguous()
            tokens = time_transformer(tokens.reshape(batch * count, steps, width))
            tokens = tokens.reshape(batch, count, steps, width).transpose(1, 2)
        pitches = backbone.final_norm(tokens)[:, :, band_count:]
        count = backbone.num_pitch_queries
        pitches = pitches.permute(0, 2, 3, 1).reshape(batch * count, width, steps)
        frames = backbone.up_conv(pitches).reshape(batch, count, width, -1)
        frames = frames[..., :frame_count(audio, extractor.hop_length)].permute(0, 3, 1, 2).contiguous()
        return BackboneOutput(None, None, frames, None, None, None)


class DynamicVelocityModel(VelocityPredictionModel):
    # Upstream converts the feature length to a Python int. Use the waveform
    # shape here so the masks and energy pooling also follow shorter windows.
    def _frame_valid_mask(self, audio, *, num_frames, valid_audio_frames):
        return super()._frame_valid_mask(
            audio, num_frames=frame_count(audio, self.config.hop_length), valid_audio_frames=valid_audio_frames,
        )

    def _relative_energy(self, audio, *, num_frames, frame_valid_mask):
        return super()._relative_energy(
            audio, num_frames=frame_count(audio, self.config.hop_length), frame_valid_mask=frame_valid_mask,
        )


class StemVelocity(nn.Module):
    def __init__(self, model):
        super().__init__()
        self.model = model

    def forward(self, waveform, note_start_seconds, note_end_seconds, note_pitch,
                note_program, note_is_drum, stem_class_id):
        outputs = self.model(
            waveform[None, None],
            note_start_seconds=note_start_seconds[None],
            note_end_seconds=note_end_seconds[None],
            note_pitch=note_pitch[None],
            note_program=note_program[None],
            note_is_drum=note_is_drum[None],
            note_stem_index=torch.zeros_like(note_pitch)[None],
            stem_class_id=stem_class_id.reshape(1, 1),
            include_stem_gain=False,
        )
        expected = outputs["velocity_expected"][0]
        velocities = expected.round().clamp(1, 127).long()
        return outputs["velocity_logits"][0], expected, velocities


class ExportableStemVelocity(StemVelocity):
    def forward(self, waveform, *inputs):
        # The traced gather cannot reshape a zero-size note axis. Add a query
        # unconditionally and drop its independent prediction from each output.
        queries = [torch.cat((query, query.new_zeros(1))) for query in inputs[:-1]]
        return tuple(output[:-1] for output in super().forward(waveform, *queries, inputs[-1]))


def example_inputs(waveform, rate, count, stem):
    duration = waveform.shape[-1] / rate
    starts = torch.linspace(0.0, duration - 1 / rate, count)
    return (
        waveform, starts, starts + 0.28,
        (torch.arange(count) * 11 + 21) % 128,
        (torch.arange(count) * 17 + 27) % 128,
        torch.full((count,), int(stem == "drums"), dtype=torch.long),
        torch.tensor(STEM_CLASS_BY_NAME.get(stem, UNKNOWN_STEM_CLASS)),
    )


def verify_onnx(session, reference, waveform, rate, minimum):
    import numpy as np
    short = minimum + 1237
    for name, audio, notes, stem in (
        ("full window", waveform, 19, "guitar"),
        ("short window", waveform[:, :short], 6, "vocals"),
        ("minimum-length silence", torch.zeros_like(waveform[:, :minimum]), 1, "drums"),
        ("empty note list", waveform[:, :short], 0, "unknown"),
    ):
        inputs = example_inputs(audio, rate, notes, stem)
        expected = reference(*inputs)
        values = dict(zip(INPUT_NAMES, (tensor.numpy() for tensor in inputs), strict=True))
        actual = session.run(OUTPUT_NAMES, values, name)
        max_error = {}
        for label, result, target in zip(OUTPUT_NAMES, actual, expected):
            target = target.numpy()
            if label == "velocities":
                np.testing.assert_array_equal(result, target, err_msg=f"{name} {label}")
            else:
                tolerance = 1e-3 if label == "velocity_logits" else 1e-2
                np.testing.assert_allclose(result, target, rtol=0, atol=tolerance, err_msg=f"{name} {label}")
                max_error[label] = np.max(np.abs(result - target), initial=0.0)
        print(
            f"Verified {name} against PyTorch ({notes} notes, maximum logit error "
            f"{max_error['velocity_logits']:.3g}, maximum expected velocity error "
            f"{max_error['velocity_expected']:.3g}).",
            flush=True,
        )


@torch.no_grad()
def export_model(checkpoint_path, output, verification):
    import onnx

    torch.set_num_threads(min(8, os.cpu_count() or 1))
    checkpoint = torch.load(checkpoint_path, map_location="cpu", weights_only=True)
    raw_config = checkpoint.get("config") or checkpoint.get("model_config")
    config = VelocityModelConfig(**raw_config) if raw_config is not None else VelocityModelConfig()
    reference = VelocityPredictionModel(config).eval()
    reference.load_state_dict(select_state_dict(checkpoint, prefer_ema=True), strict=True)
    cqt = reference.backbone.feature_extractor.cqt
    minimum = max(1 + (size // 2) * (2 ** i) for i, size in enumerate(cqt.fft_sizes))
    waveform = verification_audio(max(8 * config.sample_rate, minimum + 1237), config.sample_rate)[0]

    # The upstream gather creates a trace-sized batch index. A single example
    # note leaves that index broadcastable to any number of notes at runtime.
    inputs = example_inputs(waveform, config.sample_rate, 0, "guitar")
    dynamic_axes = {name: {0: "notes"} for name in (*INPUT_NAMES[1:-1], *OUTPUT_NAMES)}
    dynamic_axes["waveform"] = {1: "samples"}

    print(f"Exporting {checkpoint_path.name} at {config.sample_rate:,} Hz (minimum {minimum:,} samples).", flush=True)
    def write_graph(staged, optimized):
        model = DynamicVelocityModel(config, backbone=deepcopy(reference.backbone)).eval()
        model.load_state_dict(reference.state_dict(), strict=True)
        model.backbone = DynamicBackbone(model.backbone, optimized)
        wrapper = ExportableStemVelocity(model).eval()
        torch.onnx.export(
            wrapper, inputs, staged, input_names=list(INPUT_NAMES), output_names=list(OUTPUT_NAMES),
            dynamic_axes=dynamic_axes, opset_version=17, dynamo=False, external_data=False,
        )
        graph = onnx.load(staged)
        graph.graph.output[0].type.tensor_type.shape.dim[1].dim_value = 127
        onnx.helper.set_model_props(graph, {
            "model": "tsumugi-velocity",
            "checkpoint": checkpoint_path.name,
            "sample_rate": str(config.sample_rate),
            "hop_samples": str(config.hop_length),
            "min_samples": str(minimum),
            "window_seconds": "8",
            "stem_classes": json.dumps(STEM_CLASS_BY_NAME),
            "unknown_stem_class": str(UNKNOWN_STEM_CLASS),
        })
        onnx.save(graph, staged)
        del graph
        onnx.checker.check_model(str(staged), full_check=True)

    def verify_pair(staged, baseline):
        session = verification.session(
            staged, baseline, torch.get_num_threads(), tolerances={"velocity_logits": (0, 1e-3), "velocity_expected": (0, 1e-2)},
        )
        verify_onnx(session, StemVelocity(reference), waveform, config.sample_rate, minimum)

    export_pair(
        output, write_graph, verify_pair if verification.enabled else None,
        protected=(checkpoint_path,),
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkpoint", type=Path, help="Use a local velocity checkpoint")
    parser.add_argument("-o", "--output", type=Path, default=TOOLS_DIR / "checkpoints" / "tsumugi-velocity.onnx")
    add_verification_arguments(parser)
    args = parser.parse_args(argv)
    checkpoint = args.checkpoint or TSUMUGI_DIR / "checkpoints" / DEFAULT_VELOCITY_CHECKPOINT_FILENAME
    if args.output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")
    if args.checkpoint is not None and not checkpoint.is_file():
        parser.error(f"checkpoint does not exist: {checkpoint}")
    if checkpoint.resolve() == args.output.resolve() or (
        args.output.exists() and checkpoint.exists() and args.output.samefile(checkpoint)
    ):
        parser.error(f"output would overwrite the checkpoint: {checkpoint}")
    try:
        if args.checkpoint is None:
            ensure_velocity_checkpoint(checkpoint)
        export_model(checkpoint, args.output, Verification(args))
    except Exception as error:
        parser.exit(1, f"error: {error}\n")


if __name__ == "__main__":
    main()
