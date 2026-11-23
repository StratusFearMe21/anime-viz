#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "transkun==2.0.1",
#     "torch==2.15.0",
#     "torchaudio==2.11.1",
#     "onnx==1.23.2",
#     "onnxruntime==1.32.0",
# ]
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
"""Export Transkun V2 piano transcription, including Semi-CRF decoding, to ONNX."""

import argparse
from importlib.resources import files
import json
import math
import os
from pathlib import Path
import tempfile

import torch
from torch import nn
from torch.nn import functional as F


OUTPUT_NAMES = ("intervals", "velocities", "timing_offsets", "boundary_flags")
TIMING_TOLERANCE_FRAMES = 5e-3
DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "BS-Roformer-SW.onnx"


class RealFFT(torch.autograd.Function):
    @staticmethod
    def forward(ctx, signal):
        return torch.view_as_real(torch.fft.rfft(signal.squeeze(-1)))

    @staticmethod
    def symbolic(graph, signal):
        return graph.op("DFT", signal, axis_i=-2, onesided_i=1)


@torch.jit.script
def decode_intervals(scores: torch.Tensor, singletons: torch.Tensor, starts: torch.Tensor):
    """Run backward Viterbi in tensor loops and emit (pitch index, start, end) rows."""
    scores = scores.transpose(0, 1).contiguous()  # [start, end, pitch]
    frame_count, _, pitch_count = scores.shape
    frames = torch.arange(frame_count, device=scores.device)
    best = torch.zeros_like(singletons)
    ends = frames[:, None].expand(frame_count, pitch_count)

    # Choice zero skips one frame. Positive choices select an end frame and
    # resume the path there. A positive singleton score contributes in either case.
    best = torch.cat((best[:-1], singletons[-1:].clamp_min(0)), dim=0)
    for step in range(1, frame_count):
        begin = frame_count - 1 - step
        tail = best[begin + 1:]
        candidates = torch.cat((tail[:1], tail + scores[begin, begin + 1:]), dim=0)
        value, choice = candidates.max(dim=0)
        row = frames[begin:begin + 1, None].expand(1, pitch_count)
        best = best.scatter(0, row, (value + singletons[begin].clamp_min(0)).unsqueeze(0))
        ends = ends.scatter(0, row, (begin + choice).unsqueeze(0))

    visited = torch.zeros_like(singletons, dtype=torch.bool)
    for begin in range(frame_count):
        active = starts == begin
        row = frames[begin:begin + 1, None].expand(1, pitch_count)
        visited = visited.scatter(0, row, active.unsqueeze(0))
        starts = torch.where(active, ends[begin].clamp_min(begin + 1), starts)

    valid = torch.stack((visited & (singletons > 0), visited & (ends > frames[:, None])), dim=-1)
    indices = valid.transpose(0, 1).nonzero()
    pitch, begin, slot = indices[:, 0], indices[:, 1], indices[:, 2]
    end = torch.where(slot == 0, begin, ends.flatten()[begin * pitch_count + pitch])
    return pitch, begin, end


def note_attributes(model, endpoint_a, endpoint_b):
    features = torch.cat((endpoint_a, endpoint_b, endpoint_a * endpoint_b), dim=-1)
    velocities = model.velocityPredictor(features).argmax(dim=-1)
    timing_logits, presence = model.refinedOFPredictor(features).chunk(2, dim=-1)
    return velocities, timing_logits, presence


def timing_offsets(logits):
    # ContinuousBernoulli.mean - 0.5 in terms of logits. The Taylor series
    # avoids cancellation near zero. Limit the logits to PyTorch's probability bounds.
    eps = torch.finfo(logits.dtype).eps
    limit = math.log((1 - eps) / eps)
    logits = logits.clamp(-limit, limit)
    near_zero = logits.abs() < 0.5
    safe = torch.where(near_zero, 1.0, logits)
    squared = logits.square()
    series = logits * (1 / 12 - squared * (1 / 720 - squared / 30240))
    centered_mean = torch.where(near_zero, series, 0.5 / (safe / 2).tanh() - 1 / safe)
    return (centered_mean / 0.99).clamp(-0.5, 0.5)


class WaveformModel(nn.Module):
    def __init__(self, model, samples):
        super().__init__()
        self.model = model
        hop = model.hopSize
        window = model.windowSize
        self.frames = math.ceil(samples / hop) + 1
        self.boundary_frame = round(samples / hop)
        self.hop = hop
        self.window = window
        self.left_pad = window // 2
        self.right_pad = (self.frames - 1) * hop + self.left_pad - samples

        # Gather contiguous hop-sized blocks to reproduce makeFrame without
        # tracing an unfold into a separate slice for every frame.
        blocks = torch.arange(self.frames)[:, None] + torch.arange(window // hop)
        self.register_buffer("frame_blocks", blocks)
        positions = torch.arange(self.frames)
        self.register_buffer("interval_lengths", (positions[:, None] - positions).abs().unsqueeze(-1))
        self.register_buffer("pitches", torch.tensor(model.targetMIDIPitch, dtype=torch.long))
        spectrum = model.framewiseFeatureExtractor.spectrogramExtractor
        windows = spectrum.win.unsqueeze(0)
        if spectrum.nExtraWins:
            windows = torch.cat((windows, spectrum.winGen.get().T), dim=0)
        self.register_buffer("windows", windows)

    def mel_features(self, waveform):
        padded = F.pad(waveform, (self.left_pad, self.right_pad))
        blocks = padded.reshape(waveform.shape[0], -1, self.hop)
        frames = blocks[:, self.frame_blocks].flatten(-2)
        centered = frames - frames.mean()
        frames = centered / (frames.std() + 1e-8)
        signal = (frames.unsqueeze(-2) * self.windows).unsqueeze(-1)
        # DFT uses the unnormalized FFT. Transkun uses orthonormal power.
        power = RealFFT.apply(signal).square().sum(-1) / self.window
        mel = power.mean(dim=0) @ self.model.framewiseFeatureExtractor.freq2mels
        eps = self.model.framewiseFeatureExtractor.eps
        return (((mel + eps).log() - math.log(eps)) / -math.log(eps)).transpose(-1, -2)

    def forward(self, waveform, start_frames):
        context = self.model.backbone(self.mel_features(waveform).unsqueeze(0), self.pitches)
        # Reuse the learned scoring projection. V2 scales interval scores by
        # length and uses zero skip scores. Keeping singleton scores separate
        # avoids exporting diag_embed and building a dense diagonal tensor.
        scorer = self.model.scorer
        width = scorer.size * scorer.expansionFactor
        query, key, singleton = scorer.map(context[0]).split((width, width, 1), dim=-1)
        scores = torch.einsum("ped,pbd->ebp", query / math.sqrt(width), key) * self.interval_lengths
        pitch, begin, end = decode_intervals(scores, singleton.squeeze(-1).T, start_frames)
        flat_context = context[0].flatten(0, 1)
        pitch_base = pitch * self.frames
        velocities, timing_logits, presence = note_attributes(
            self.model, flat_context[pitch_base + begin], flat_context[pitch_base + end],
        )
        intervals = torch.stack((self.pitches[pitch], begin, end), dim=-1)
        flags = torch.stack(((begin > 0) | (presence[:, 0] > 0),
                             (end < self.boundary_frame) | (presence[:, 1] > 0)), dim=-1)
        return intervals, velocities, timing_offsets(timing_logits), flags


def load_model(checkpoint, config_path):
    from transkun.ModelTransformer import Config, TransKun

    config_spec = json.loads(config_path.read_text(encoding="utf-8"))["Model"]
    if config_spec["module"] != "transkun.ModelTransformer" or config_spec["configClassName"] != "Config":
        raise ValueError("expected a Transkun V2 ModelTransformer config")
    config = Config()
    for name, value in config_spec["config"].items():
        if not hasattr(config, name):
            raise ValueError(f"unknown Transkun V2 config field: {name}")
        setattr(config, name, value)
    hop, window = config.hopSize, config.windowSize
    if hop <= 0 or window <= hop or window % (2 * hop):
        raise ValueError("expected an FFT window that is an even multiple of the hop size")
    if not config.useInnerProductScorer:
        raise ValueError("expected Transkun V2's inner-product interval scorer")

    model = TransKun(config).eval()
    state = torch.load(checkpoint, map_location="cpu", weights_only=True)
    model.load_state_dict(state["best_state_dict"] if "best_state_dict" in state else state["state_dict"])
    model.backbone.useGradientCheckpoint = False
    return model


def reference_predictions(model, waveform, starts, boundary_frame):
    from transkun.Util import makeFrame

    framed = makeFrame(waveform.unsqueeze(0), model.hopSize, model.windowSize)
    crf, context = model.processFramesBatch(framed)
    path = crf.decode(forcedStartPos=starts.tolist(), forward=False)
    rows = [(model.targetMIDIPitch[pitch], begin, end) for pitch, track in enumerate(path) for begin, end in track]
    intervals = torch.tensor(rows, dtype=torch.long).reshape(-1, 3)
    if not rows:
        return intervals, torch.empty(0, dtype=torch.long), torch.empty(0, 2), torch.empty(0, 2, dtype=torch.bool)

    endpoint_a, endpoint_b, _, _ = model.fetchIntervalFeaturesBatch(context, [path])
    velocities, timing_logits, presence = note_attributes(model, endpoint_a, endpoint_b)
    distribution = torch.distributions.ContinuousBernoulli(logits=timing_logits)
    offsets = ((distribution.mean - 0.5) / 0.99).clamp(-0.5, 0.5)
    flags = torch.stack(((intervals[:, 1] > 0) | (presence[:, 0] > 0),
                         (intervals[:, 2] < boundary_frame) | (presence[:, 1] > 0)), dim=-1)
    return intervals, velocities, offsets, flags


def verification_audio(samples, sample_rate):
    time = torch.arange(samples, dtype=torch.float32) / sample_rate
    audio = torch.zeros_like(time)
    for fraction, frequency in ((0.10, 261.63), (0.32, 329.63), (0.57, 392.0)):
        age = (time - fraction * samples / sample_rate).clamp_min(0)
        envelope = (1 - (-400 * age).exp()) * (-7 * age).exp()
        for harmonic in range(1, 5):
            audio += 0.3 / harmonic * envelope * (math.tau * harmonic * frequency * age).sin()
    return audio.unsqueeze(0)


def verify_onnx(path, model, waveform, starts, boundary_frame):
    import numpy as np
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = torch.get_num_threads()
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    stereo = torch.cat((waveform, 0.7 * waveform.roll(3, dims=-1)), dim=0)
    forced_starts = torch.arange(len(starts)) * boundary_frame // (len(starts) - 1)
    for name, audio, positions in (
        ("mono", waveform, starts),
        ("stereo with forced starts", stereo, forced_starts),
        ("silence", torch.zeros_like(waveform), starts),
    ):
        expected = reference_predictions(model, audio, positions, boundary_frame)
        actual = session.run(list(OUTPUT_NAMES), {"waveform": audio.numpy(), "start_frames": positions.numpy()})
        for label, result, reference in zip(OUTPUT_NAMES, actual, expected):
            if label == "timing_offsets":
                # Upstream's FP32 continuous Bernoulli mean can cancel near 0.5.
                np.testing.assert_allclose(result, reference.numpy(), atol=TIMING_TOLERANCE_FRAMES,
                                           rtol=0, err_msg=f"{name} {label}")
            else:
                np.testing.assert_array_equal(result, reference.numpy(), err_msg=f"{name} {label}")
        print(f"Verified {name} against PyTorch ({len(expected[0])} events).", flush=True)


@torch.no_grad()
def export_model(checkpoint, config, output, samples, verify):
    import onnx

    torch.set_num_threads(min(8, os.cpu_count() or 1))
    model = load_model(checkpoint, config)
    if samples is None:
        samples = math.ceil(model.segmentSizeInSecond * model.fs)
    if samples < model.hopSize:
        raise ValueError(f"chunk must contain at least one hop ({model.hopSize} samples)")
    wrapper = WaveformModel(model, samples).eval()
    waveform = verification_audio(samples, model.fs)
    starts = torch.zeros(len(model.targetMIDIPitch), dtype=torch.long)

    print(f"Exporting a {samples:,}-sample chunk at {model.fs:,} Hz ({wrapper.frames} frames).", flush=True)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".transkun-", dir=output.parent) as directory:
        staged = Path(directory) / "model.onnx"
        # The TorchScript exporter preserves the decoder's tensor loops as ONNX Loop nodes.
        torch.onnx.export(
            wrapper, (waveform, starts), staged, input_names=["waveform", "start_frames"],
            output_names=list(OUTPUT_NAMES), opset_version=17, dynamo=False, external_data=False,
            dynamic_axes={"waveform": {0: "channels"}, **{name: {0: "events"} for name in OUTPUT_NAMES}},
        )
        graph = onnx.load(staged)
        for value, columns in zip(graph.graph.output, (3, None, 2, 2)):
            if columns is not None:
                value.type.tensor_type.shape.dim[1].dim_value = columns
        onnx.helper.set_model_props(graph, {
            "model": "transkun-v2",
            "sample_rate": str(model.fs),
            "chunk_samples": str(samples),
            "frame_count": str(wrapper.frames),
            "hop_samples": str(model.hopSize),
            "window_samples": str(model.windowSize),
            "boundary_frame": str(wrapper.boundary_frame),
            "segment_hop_seconds": str(model.segmentHopSizeInSecond),
            "pitch_order": json.dumps(model.targetMIDIPitch),
        })
        onnx.save(graph, staged)
        del graph
        onnx.checker.check_model(str(staged), full_check=True)
        if verify:
            verify_onnx(staged, model, waveform, starts, wrapper.boundary_frame)
        staged.replace(output)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", nargs="?", type=Path, help="Local V2 .pt (default: bundled 2.0.pt)")
    parser.add_argument("--config", type=Path, help="Matching V2 .conf (default: bundled 2.0.conf)")
    parser.add_argument(
        "-o", "--output", type=Path, default=DEFAULT_OUTPUT,
        help="Output ONNX (default: tools/checkpoints/BS-Roformer-SW.onnx)",
    )
    parser.add_argument("--chunk-samples", type=int, help="Fixed chunk length (default: from model config)")
    parser.add_argument("--verify", action="store_true", help="Compare ONNX Runtime results against PyTorch")
    args = parser.parse_args(argv)

    pretrained = files("transkun.pretrained")
    checkpoint = args.checkpoint or Path(str(pretrained / "2.0.pt"))
    config = args.config or Path(str(pretrained / "2.0.conf"))
    output = args.output
    if output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")
    for path in (checkpoint, config):
        if not path.is_file():
            parser.error(f"input file does not exist: {path}")
        if path.resolve() == output.resolve() or (output.exists() and output.samefile(path)):
            parser.error(f"output would overwrite an input file: {path}")
    try:
        export_model(checkpoint, config, output, args.chunk_samples, args.verify)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Saved {output}")


if __name__ == "__main__":
    main()
