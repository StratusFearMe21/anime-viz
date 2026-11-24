#!/usr/bin/env python3
"""Export Tsumugi V1 transcription checkpoints as ONNX models."""

import argparse
from copy import deepcopy
import json
import math
import os
from pathlib import Path
import sys

from onnx_export import baseline_path, export_pair
from onnx_verification import Verification, add_verification_arguments, open_session

import torch
from torch import nn
from torch.nn import functional as F

from onnx_fourier import BaselineWindowedFourierTransform


TOOLS_DIR = Path(__file__).resolve().parent
TSUMUGI_DIR = TOOLS_DIR / "tsumugi"
OUTPUT_NAMES = ("intervals", "boundary_flags", "timing_offsets", "instrument_logits")

# Import the source pinned by Oscili without installing or modifying the submodule.
sys.path.insert(0, str(TSUMUGI_DIR))
from instrument_agnostic_amt.amt.cli.infer import (  # noqa: E402
    MODEL_CHECKPOINT_FILENAMES,
    _ensure_checkpoint,
)
from instrument_agnostic_amt.amt.modeling.checkpoints import (  # noqa: E402
    coerce_model_config,
    extract_model_config,
    extract_training_args,
    load_compatible_weights,
)
from instrument_agnostic_amt.amt.modeling.model import (  # noqa: E402
    MIN_MIDI_PITCH,
    AudioSemiCRFTransformer,
)
from instrument_agnostic_amt.taxonomy.instrument_classes import (  # noqa: E402
    INSTRUMENT_CLASSES,
    get_program_number_from_class_id,
)
from instrument_agnostic_amt.velocity.stems import STEM_CLASS_BY_NAME  # noqa: E402


class RealCQT(nn.Module):
    """Use the checkpoint's CQT filters with separate or fused Fourier analysis."""

    def __init__(self, cqt, samples=None, *, optimized):
        super().__init__()
        self.hop_length = cqt.hop_length
        self.fft_sizes = cqt.fft_sizes
        self.resamplers = cqt.resamplers
        self.frames = None if samples is None else math.ceil(samples / self.hop_length)
        self.optimized = optimized
        self.baseline_stfts = nn.ModuleList()
        for i, fft_size in enumerate(self.fft_sizes):
            kernel = getattr(cqt, f"cqt_kernel_{i}")
            window = getattr(cqt, f"window_{i}")
            if optimized:
                # Multiplying a frame's one-sided DFT by the CQT kernel
                # equals a time-domain dot product with this zero-extended DFT.
                weights = torch.fft.fft(kernel.to(torch.complex128), n=fft_size) * window
                weights = torch.cat((weights.real, weights.imag)).float().unsqueeze(1)
                self.register_buffer(f"weights_{i}", weights)
            else:
                self.baseline_stfts.append(BaselineWindowedFourierTransform(
                    window, self.hop_length // (2 ** i),
                ))
                self.register_buffer(f"kernel_real_{i}", kernel.T.real.contiguous())
                self.register_buffer(f"kernel_imag_{i}", kernel.T.imag.contiguous())

    def forward(self, audio):
        frames = self.frames
        if frames is None:
            frames = (audio.shape[-1] + self.hop_length - 1) // self.hop_length
        octaves = []
        for i, fft_size in enumerate(self.fft_sizes):
            hop = self.hop_length // (2 ** i)
            padded = F.pad(audio, (fft_size // 2, fft_size // 2), mode="reflect")
            if self.optimized:
                projected = F.conv1d(padded.unsqueeze(1), getattr(self, f"weights_{i}"), stride=hop)
                cqt_real, cqt_imag = projected[..., :frames].chunk(2, dim=1)
            else:
                spectrum = self.baseline_stfts[i](padded)[:, :frames]
                real, imag = spectrum[..., 0], spectrum[..., 1]
                kernel_real = getattr(self, f"kernel_real_{i}")
                kernel_imag = getattr(self, f"kernel_imag_{i}")
                cqt_real = (real @ kernel_real - imag @ kernel_imag).transpose(-1, -2)
                cqt_imag = (real @ kernel_imag + imag @ kernel_real).transpose(-1, -2)
            octaves.append((cqt_real.square() + cqt_imag.square()).sqrt())
            if i < len(self.resamplers):
                audio = self.resamplers[i](audio.unsqueeze(1)).squeeze(1)
        return torch.cat(octaves[::-1], dim=1)


@torch.jit.script
def decode_intervals(scores: torch.Tensor, diagonal: torch.Tensor,
                     valid_frames: torch.Tensor, starts: torch.Tensor):
    """Backward Viterbi with upstream's skip-first ties and closed intervals."""
    count = int(valid_frames.clamp_min(1))
    frames = torch.arange(count, device=scores.device)
    starts = starts.clamp(0, count - 1)
    diagonal = diagonal[:count]
    best = torch.cat((torch.zeros_like(diagonal[:-1]), diagonal[-1:].clamp_min(0)))
    ends = frames[:, None].expand_as(diagonal)
    for step in range(1, count):
        begin = count - step - 1
        tail = best[begin + 1:]
        candidates = torch.cat((tail[:1], tail + scores[begin, begin + 1:count]), dim=0)
        value, choice = candidates.max(dim=0)
        row = frames[begin:begin + 1, None].expand_as(value[None])
        best = best.scatter(0, row, (value + diagonal[begin].clamp_min(0))[None])
        ends = ends.scatter(0, row, (begin + choice)[None])

    visited = torch.zeros_like(diagonal, dtype=torch.bool)
    for begin in range(count):
        active = starts == begin
        row = frames[begin:begin + 1, None].expand_as(active[None])
        visited = visited.scatter(0, row, active[None])
        starts = torch.where(active, ends[begin].clamp_min(begin + 1), starts)

    found = torch.stack((diagonal > 0, ends > frames[:, None]), dim=-1)
    indices = (found & visited.unsqueeze(-1) & (valid_frames > 0)).transpose(0, 1).nonzero()
    track, begin, kind = indices.unbind(dim=-1)
    end = torch.where(kind == 0, begin, ends.flatten()[begin * ends.shape[1] + track])
    return track, begin, end


def timing_offsets(logits):
    # ContinuousBernoulli.mean with a series near zero to avoid cancellation.
    eps = torch.finfo(logits.dtype).eps
    limit = math.log((1 - eps) / eps)
    logits = logits.clamp(-limit, limit)
    near_zero = logits.abs() < 0.5
    safe_logits = torch.where(near_zero, 1.0, logits)
    squared = logits.square()
    series = logits * (1 / 12 - squared * (1 / 720 - squared / 30240))
    mean = torch.where(near_zero, series, 0.5 / (safe_logits / 2).tanh() - 1 / safe_logits)
    return (mean / 0.99 + 0.5).clamp(0, 1)


def select_frames(features, track, frame):
    return features.flatten(0, 1)[track * features.shape[1] + frame]


def interval_mean(features, track, begin, end):
    padded_prefix = F.pad(features.cumsum(dim=1), (0, 0, 1, 0))
    total = select_frames(padded_prefix, track, end + 1) - select_frames(padded_prefix, track, begin)
    return total / (end - begin + 1).unsqueeze(-1)


class WaveformModel(nn.Module):
    def __init__(self, model, samples, optimized):
        super().__init__()
        self.model = deepcopy(model)
        self.samples = samples
        self.hop = model.config.hop_length
        self.slots = model.config.num_pitch_slots
        self.frames = math.ceil(samples / self.hop)
        feature_extractor = self.model.backbone.feature_extractor
        feature_extractor.cqt = RealCQT(feature_extractor.cqt, samples, optimized=optimized)
        self.interval_instruments = model._use_interval_instrument_head

    def forward(self, waveform, valid_audio_samples, start_frames):
        valid_samples = valid_audio_samples.clamp(0, self.samples)
        valid_frames = torch.div(valid_samples + self.hop - 1, self.hop, rounding_mode="floor")
        outputs = self.model(waveform, include_aux_outputs=False,
                             include_frame_instrument_logits=not self.interval_instruments)
        query = outputs["interval_query"][0]
        key = outputs["interval_key"][0]
        # Score each [begin, end] pair, with the learned diagonal added to singletons.
        scores = torch.einsum("tnd,snd->tsn", query, key)
        diagonal = outputs["interval_diag"][0]
        positions = torch.arange(self.frames)
        spans = positions[None, :] - positions[:, None]
        scaling = self.model.config.semi_crf_length_scaling
        if scaling != "none":
            scale = spans.abs().to(scores.dtype)
            scores = scores * (scale.sqrt() if scaling == "sqrt" else scale).unsqueeze(-1)
        else:
            diagonal = diagonal + scores.flatten(0, 1)[positions * (self.frames + 1)]
        penalty = self.model.config.semi_crf_length_penalty
        if penalty:
            scores = scores - spans.clamp_min(0).unsqueeze(-1) * penalty
        track, begin, end = decode_intervals(scores, diagonal, valid_frames, start_frames)
        pitch = torch.div(track, self.slots, rounding_mode="floor")
        intervals = torch.stack((pitch + MIN_MIDI_PITCH, track % self.slots, begin, end), dim=-1)

        head = self.model.head
        if head.interval_boundary_predictor is not None:
            features = outputs["interval_features"][0].transpose(0, 1)
            left = select_frames(features, track, begin)
            right = select_frames(features, track, end)
            boundary = head.interval_boundary_predictor(torch.cat((left, right, left * right), dim=-1))
            presence, offsets = boundary.chunk(2, dim=-1)
            flags = presence > 0
            offsets = timing_offsets(offsets)
        else:
            flags = torch.stack((begin > 0, end < valid_frames - 1), dim=-1)
            offsets = torch.stack((torch.zeros_like(begin), torch.ones_like(end)), dim=-1).float()

        if self.interval_instruments:
            features = outputs["instrument_features"][0].transpose(0, 1)
            left = select_frames(features, track, begin)
            right = select_frames(features, track, end)
            length = (end - begin + 1).unsqueeze(-1) / self.frames
            pooled = interval_mean(features, track, begin, end)
            logits = head.interval_instrument_predictor(
                torch.cat((left, right, pooled, left * right, length), dim=-1)
            )
        else:
            logits = interval_mean(outputs["instrument_logits"][0].transpose(0, 1), pitch, begin, end)
        return intervals, flags, offsets, logits


def load_model(path):
    checkpoint = torch.load(path, map_location="cpu", weights_only=True)
    config = coerce_model_config(extract_model_config(checkpoint), for_inference=True)
    if config.semi_crf_version != "v1":
        raise ValueError("the exporter requires a Tsumugi V1 checkpoint")
    if config.num_instrument_classes > len(INSTRUMENT_CLASSES):
        raise ValueError("checkpoint instrument classes exceed the Tsumugi taxonomy")
    model = AudioSemiCRFTransformer(config).eval()
    report = load_compatible_weights(model, checkpoint, prefer_ema=True)
    unused = ["head.instrument_classifier."] if model._use_interval_instrument_head else [
        "head.interval_instrument_predictor.",
    ]
    if config.num_pitch_slots == 1:
        unused.append("head.slot_embedding.")
    missing = [key for key in report.missing_keys if not key.startswith(tuple(unused))]
    if missing:
        raise ValueError(f"checkpoint is missing compatible inference weights: {', '.join(missing)}")
    return model, extract_training_args(checkpoint)


def reference_predictions(model, waveform, samples, starts):
    from instrument_agnostic_amt.amt.modeling.heads.semi_crf import decode_pitch_intervals

    config = model.config
    outputs = model(waveform, include_aux_outputs=False,
                    include_frame_instrument_logits=not model._use_interval_instrument_head)
    valid_frames = math.ceil(samples / config.hop_length)
    decoded = decode_pitch_intervals(
        outputs["interval_query"], outputs["interval_key"], outputs["interval_diag"], [valid_frames],
        forced_start_pos=[starts.tolist()], length_scaling=config.semi_crf_length_scaling,
        length_penalty=config.semi_crf_length_penalty,
    )
    slots = config.num_pitch_slots
    intervals = [(track // slots + MIN_MIDI_PITCH, track % slots, begin, end)
                 for track, notes in enumerate(decoded[0]) for begin, end in notes]
    intervals = torch.tensor(intervals, dtype=torch.long).reshape(-1, 4)
    if model.supports_interval_boundaries():
        boundary, _ = model.predict_interval_boundaries(outputs["interval_features"], decoded)
        presence, offsets = boundary.chunk(2, dim=-1)
        flags = presence > 0
        offsets = ((torch.distributions.ContinuousBernoulli(logits=offsets).mean - 0.005) / 0.99).clamp(0, 1)
    else:
        begins, ends = intervals[:, 2], intervals[:, 3]
        flags = torch.stack((begins > 0, ends < valid_frames - 1), dim=-1)
        offsets = torch.tensor([0.0, 1.0]).expand(len(intervals), 2)
    if model._use_interval_instrument_head:
        logits, _ = model.predict_interval_instruments(outputs["instrument_features"], decoded)
    else:
        frame_logits = outputs["instrument_logits"][0]
        logits = [frame_logits[begin:end + 1, pitch - MIN_MIDI_PITCH].mean(dim=0)
                  for pitch, _, begin, end in intervals.tolist()]
        logits = torch.stack(logits) if logits else frame_logits.new_zeros((0, config.num_instrument_classes))
    return intervals, flags, offsets, logits


def verification_audio(samples, rate):
    time = torch.arange(samples, dtype=torch.float32) / rate
    audio = torch.zeros_like(time)
    for fraction, frequency in ((0.05, 55.0), (0.21, 82.41), (0.38, 110.0),
                                (0.49, 164.81), (0.65, 196.0)):
        age = (time - fraction * samples / rate).clamp_min(0)
        envelope = (1 - (-300 * age).exp()) * (-4 * age).exp()
        for harmonic in range(1, 6):
            audio += (0.2 / harmonic) * envelope * (math.tau * harmonic * frequency * age).sin()
    return torch.stack((audio, 0.8 * F.pad(audio[:-3], (3, 0)))).unsqueeze(0)


def stem_class_ids(metadata):
    return {**json.loads(metadata["stem_classes"]), "unknown": int(metadata["unknown_stem_class"])}


def attach_velocity(transcription, velocity_path, config, samples, stem):
    import onnx
    from onnx import TensorProto, compose, helper

    velocity = onnx.load(velocity_path)
    metadata = {item.key: item.value for item in velocity.metadata_props}
    if metadata.get("model") != "tsumugi-velocity":
        raise ValueError("--velocity-model requires a Tsumugi velocity ONNX export")
    if metadata.get("sample_rate") != str(config.sample_rate):
        raise ValueError("transcription and velocity models must use the same sample rate")
    if velocity.opset_import != transcription.opset_import:
        raise ValueError("transcription and velocity models must use the same ONNX opset")
    minimum = int(metadata.get("min_samples", "0"))
    if minimum <= 0:
        raise ValueError("velocity model metadata must specify a positive minimum sample count")
    if samples < minimum:
        raise ValueError(f"velocity model requires at least {minimum:,} samples per chunk")

    graph = transcription.graph

    def constant(name, element_type, shape, values):
        graph.initializer.append(helper.make_tensor(name, element_type, shape, values))

    def node(op, output, *inputs, **attributes):
        graph.node.append(helper.make_node(op, inputs, [output], **attributes))

    stem_id = None
    if stem is None:
        graph.input.append(helper.make_tensor_value_info("stem_class_id", TensorProto.INT64, []))
    else:
        classes = stem_class_ids(metadata)
        if stem not in classes:
            raise ValueError(f"velocity model does not define stem class {stem!r}")
        stem_id = classes[stem]
        constant("stem_class_id", TensorProto.INT64, [], [stem_id])

    constant("query_zero", TensorProto.INT64, [], [0])
    constant("query_one", TensorProto.INT64, [], [1])
    constant("query_time_columns", TensorProto.INT64, [2], [2, 3])
    constant("query_seconds_per_frame", TensorProto.FLOAT, [], [config.hop_length / config.sample_rate])
    constant("query_min_samples", TensorProto.INT64, [], [minimum])
    constant("query_chunk_samples", TensorProto.INT64, [], [samples])
    constant("query_axis_zero", TensorProto.INT64, [1], [0])
    constant("query_axis_one", TensorProto.INT64, [1], [1])
    constant("query_drum_class", TensorProto.INT64, [], [INSTRUMENT_CLASSES.index("drums")])
    programs = [get_program_number_from_class_id(i) for i in range(config.num_instrument_classes)]
    constant("query_programs", TensorProto.INT64, [len(programs)], programs)

    node("Squeeze", "query_stereo", "waveform", "query_axis_zero")
    node("Clip", "query_valid_samples", "valid_audio_samples", "query_min_samples", "query_chunk_samples")
    node("Unsqueeze", "query_sample_end", "query_valid_samples", "query_axis_zero")
    node("Slice", "query_waveform", "query_stereo", "query_axis_zero", "query_sample_end", "query_axis_one")
    node("Gather", "query_pitch", "intervals", "query_zero", axis=1)
    node("Gather", "query_frames", "intervals", "query_time_columns", axis=1)
    node("Cast", "query_float_frames", "query_frames", to=TensorProto.FLOAT)
    node("Add", "query_refined_frames", "query_float_frames", "timing_offsets")
    node("Mul", "query_seconds", "query_refined_frames", "query_seconds_per_frame")
    node("Gather", "query_start", "query_seconds", "query_zero", axis=1)
    node("Gather", "query_end", "query_seconds", "query_one", axis=1)
    node("ArgMax", "query_instrument", "instrument_logits", axis=1, keepdims=0)
    node("Gather", "query_program", "query_programs", "query_instrument", axis=0)
    node("Equal", "query_drum", "query_instrument", "query_drum_class")
    node("Cast", "query_is_drum", "query_drum", to=TensorProto.INT64)
    node("Identity", "query_stem_class", "stem_class_id")

    bindings = (
        ("query_waveform", "waveform", TensorProto.FLOAT, [2, "velocity_samples"]),
        ("query_start", "note_start_seconds", TensorProto.FLOAT, ["notes"]),
        ("query_end", "note_end_seconds", TensorProto.FLOAT, ["notes"]),
        ("query_pitch", "note_pitch", TensorProto.INT64, ["notes"]),
        ("query_program", "note_program", TensorProto.INT64, ["notes"]),
        ("query_is_drum", "note_is_drum", TensorProto.INT64, ["notes"]),
        ("query_stem_class", "stem_class_id", TensorProto.INT64, []),
    )
    for source, _, element_type, shape in bindings:
        graph.output.append(helper.make_tensor_value_info(source, element_type, shape))
    merged = compose.merge_graphs(
        graph, velocity.graph, [(source, target) for source, target, _, _ in bindings],
        prefix2="velocity/", outputs=[*OUTPUT_NAMES, "velocity/velocities"],
    )
    merged.node.append(helper.make_node("Identity", ["velocity/velocities"], ["velocities"]))
    merged.output[-1].CopyFrom(helper.make_tensor_value_info("velocities", TensorProto.INT64, ["notes"]))
    transcription.graph.CopyFrom(merged)
    transcription.ir_version = max(transcription.ir_version, velocity.ir_version)
    return metadata, stem_id


def verify_onnx(session, model, waveform, starts, velocity_path=None, stem=None):
    import numpy as np

    velocity = None
    if velocity_path is not None:
        velocity = open_session(velocity_path, torch.get_num_threads())
        velocity_metadata = velocity.get_modelmeta().custom_metadata_map
        minimum = int(velocity_metadata["min_samples"])
        classes = stem_class_ids(velocity_metadata)
        programs = np.array([get_program_number_from_class_id(i) for i in range(model.config.num_instrument_classes)])
    samples = waveform.shape[-1]
    partial = samples * 3 // 4 - 1
    forced = torch.arange(len(starts)) % max(1, partial // (2 * model.config.hop_length))
    partial_audio = F.pad(waveform[..., :partial], (0, samples - partial))
    cases = [
        ("full window", waveform, samples, starts, "guitar"),
        ("partial window with forced starts", partial_audio, partial, forced, "bass"),
        ("empty window", torch.zeros_like(waveform), 0, starts, "unknown"),
    ]
    if velocity is not None:
        short = minimum - 1
        short_audio = verification_audio(minimum, model.config.sample_rate)[..., :short]
        cases.append(("short window", F.pad(short_audio, (0, samples - short)), short, starts, "other"))
    for name, audio, valid, positions, example_stem in cases:
        expected = reference_predictions(model, audio, valid, positions)
        inputs = {
            "waveform": audio.numpy(), "valid_audio_samples": np.array(valid, dtype=np.int64),
            "start_frames": positions.numpy(),
        }
        if velocity is not None:
            stem_id = classes[stem] if stem is not None else classes.get(example_stem, classes["unknown"])
            stem_input = np.array(stem_id, dtype=np.int64)
            if stem is None:
                inputs["stem_class_id"] = stem_input
        results = session.run(None, inputs, name)
        for label, actual, reference in zip(OUTPUT_NAMES, results, expected):
            error = f"{name} {label}"
            reference = reference.numpy()
            if label in ("intervals", "boundary_flags"):
                np.testing.assert_array_equal(actual, reference, err_msg=error)
            elif label == "instrument_logits":
                # Logits can drift slightly across runtimes. The class
                # used to build each velocity query must still agree exactly.
                np.testing.assert_allclose(actual, reference, atol=5e-3, rtol=0, err_msg=error)
                np.testing.assert_array_equal(actual.argmax(axis=1), reference.argmax(axis=1), err_msg=error)
            else:
                np.testing.assert_allclose(actual, reference, atol=5e-3, rtol=0, err_msg=error)
        print(f"Verified {name} against PyTorch ({len(expected[0])} notes).", flush=True)
        if velocity is not None:
            intervals, _, offsets, logits, velocities = results
            instruments = logits.argmax(axis=1)
            seconds_per_frame = model.config.hop_length / model.config.sample_rate
            times = (intervals[:, 2:].astype(np.float32) + offsets) * seconds_per_frame
            reference_velocities, = velocity.run(["velocities"], {
                "waveform": audio.numpy()[0, :, :max(valid, minimum)],
                "note_start_seconds": times[:, 0], "note_end_seconds": times[:, 1],
                "note_pitch": intervals[:, 0], "note_program": programs[instruments],
                "note_is_drum": (instruments == INSTRUMENT_CLASSES.index("drums")).astype(np.int64),
                "stem_class_id": stem_input,
            })
            np.testing.assert_array_equal(velocities, reference_velocities, err_msg=f"{name} velocities")
            print(f"Verified {name} against standalone velocity ONNX ({len(velocities)} velocities).", flush=True)


@torch.no_grad()
def export_model(checkpoint, model_type, output, samples, verification, velocity_path=None, stem=None):
    import onnx

    torch.set_num_threads(min(8, os.cpu_count() or 1))
    model, training_args = load_model(checkpoint)
    config = model.config
    minimum = max(config.n_fft, *(1 + (size // 2) * (2 ** i) for i, size in enumerate(
        model.backbone.feature_extractor.cqt.fft_sizes
    )))
    if samples is None:
        samples = round(int(training_args.get("window_ms") or 8000) * config.sample_rate / 1000)
    if samples < minimum:
        raise ValueError(f"chunk must contain at least {minimum:,} samples for the checkpoint's CQT")
    audio = verification_audio(samples, config.sample_rate)
    starts = torch.zeros(config.pitch_query_count * config.num_pitch_slots, dtype=torch.long)
    print(f"Exporting {checkpoint.name}: {samples:,} stereo samples at {config.sample_rate:,} Hz.", flush=True)

    baseline_velocity = velocity_path
    if velocity_path is not None:
        paired_velocity = baseline_path(velocity_path)
        if paired_velocity.is_file():
            baseline_velocity = paired_velocity

    def write_graph(staged, optimized):
        wrapper = WaveformModel(model, samples, optimized).eval()
        torch.onnx.export(
            wrapper, (audio, torch.tensor(samples), starts), staged,
            input_names=["waveform", "valid_audio_samples", "start_frames"],
            output_names=list(OUTPUT_NAMES), opset_version=17, dynamo=False, external_data=False,
            dynamic_axes={name: {0: "notes"} for name in OUTPUT_NAMES},
        )
        graph = onnx.load(staged)
        for value, width in zip(graph.graph.output, (4, 2, 2, config.num_instrument_classes)):
            value.type.tensor_type.shape.dim[1].dim_value = width
        metadata = {
            "model": "tsumugi-v1",
            "model_type": model_type,
            "checkpoint": checkpoint.name,
            "sample_rate": str(config.sample_rate),
            "chunk_samples": str(samples),
            "frame_count": str(wrapper.frames),
            "hop_samples": str(config.hop_length),
            "min_midi_pitch": str(MIN_MIDI_PITCH),
            "pitch_count": str(config.pitch_query_count),
            "pitch_slots": str(config.num_pitch_slots),
            "instrument_classes": json.dumps(INSTRUMENT_CLASSES[:config.num_instrument_classes]),
            "instrument_probability_mode": "softmax" if training_args.get("instrument_loss_type") == "ce" else "sigmoid",
        }
        velocity_graph = velocity_path if optimized else baseline_velocity
        if velocity_graph is not None:
            velocity, stem_id = attach_velocity(graph, velocity_graph, config, samples, stem)
            metadata.update({
                "model": "tsumugi-v1-with-velocity",
                "velocity_checkpoint": velocity["checkpoint"],
                "velocity_min_samples": velocity["min_samples"],
                "stem_classes": velocity["stem_classes"],
                "unknown_stem_class": velocity["unknown_stem_class"],
            })
            if stem is not None:
                metadata.update(stem_class=stem, stem_class_id=str(stem_id))
        onnx.helper.set_model_props(graph, metadata)
        onnx.save(graph, staged)
        del graph
        onnx.checker.check_model(str(staged), full_check=True)

    def verify_pair(staged, baseline):
        session = verification.session(
            staged, baseline, torch.get_num_threads(), atol=5e-3,
        )
        verify_onnx(session, model, audio, starts, velocity_path, stem)

    export_pair(
        output, write_graph, verify_pair if verification.enabled else None,
        protected=tuple(path for path in (checkpoint, velocity_path, baseline_velocity) if path is not None),
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--type", choices=MODEL_CHECKPOINT_FILENAMES, action="append",
                        help="Upstream model variant. Repeat to export several (defaults to default)")
    parser.add_argument("--checkpoint", type=Path, help="Local checkpoint instead of the variant's official weights")
    parser.add_argument("-o", "--output", type=Path,
                        help="Output file (default: tools/checkpoints/tsumugi-TYPE[-with-velocity[-STEM]].onnx)")
    parser.add_argument("--chunk-samples", type=int, help="Fixed chunk length (default: checkpoint's training window)")
    parser.add_argument("--velocity-model", type=Path,
                        help="Attach an export from export_tsumugi_velocity_onnx.py and return MIDI velocities")
    parser.add_argument("--stem", choices=(*STEM_CLASS_BY_NAME, "unknown"),
                        help="Embed this stem class in the combined graph (requires --velocity-model)")
    add_verification_arguments(parser)
    args = parser.parse_args(argv)

    if args.stem is not None and args.velocity_model is None:
        parser.error("--stem requires --velocity-model")
    model_types = tuple(dict.fromkeys(args.type or ("default",)))
    if len(model_types) > 1 and (args.checkpoint is not None or args.output is not None):
        parser.error("--checkpoint and --output can only be used with one model variant")
    if args.checkpoint is not None and not args.checkpoint.is_file():
        parser.error(f"checkpoint does not exist: {args.checkpoint}")
    if args.velocity_model is not None and not args.velocity_model.is_file():
        parser.error(f"velocity ONNX model does not exist: {args.velocity_model}")

    suffix = "-with-velocity" if args.velocity_model is not None else ""
    if args.stem is not None:
        suffix += f"-{args.stem}"
    exports = []
    for model_type in model_types:
        checkpoint = args.checkpoint or TSUMUGI_DIR / "checkpoints" / MODEL_CHECKPOINT_FILENAMES[model_type]
        output = args.output or TOOLS_DIR / "checkpoints" / f"tsumugi-{model_type}{suffix}.onnx"
        if output.suffix.lower() != ".onnx":
            parser.error("output must have an .onnx extension")
        for source in (checkpoint, args.velocity_model):
            if source is not None and (source.resolve() == output.resolve() or (
                output.exists() and source.exists() and output.samefile(source)
            )):
                parser.error(f"output would overwrite the model input: {source}")
        exports.append((model_type, checkpoint, output))

    verification = Verification(args)
    try:
        for model_type, checkpoint, output in exports:
            if args.checkpoint is None:
                _ensure_checkpoint(checkpoint, model_type=model_type)
            export_model(
                checkpoint, model_type, output, args.chunk_samples, verification, args.velocity_model, args.stem,
            )
    except Exception as error:
        parser.exit(1, f"error: {error}\n")


if __name__ == "__main__":
    main()
