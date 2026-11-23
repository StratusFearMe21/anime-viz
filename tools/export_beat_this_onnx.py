#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "beat-this==1.1.0",
#     "torch==2.15.0",
#     "torchaudio==2.11.1",
#     "rotary-embedding-torch==0.9.2",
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
"""Export Beat This! final0 from mono PCM to beat and downbeat logits."""

import argparse
from pathlib import Path
import tempfile

from beat_this.inference import load_model, split_predict_aggregate
from beat_this.preprocessing import LogMelSpect
import numpy as np
import onnx
from rotary_embedding_torch import RotaryEmbedding
import torch
from torch import nn, Tensor
from torch.nn import functional as F


DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "beat-this-final0.onnx"
SAMPLE_RATE = 22_050
WINDOW_FRAMES = 1500
BORDER_FRAMES = 6
HOP_FRAMES = WINDOW_FRAMES - 2 * BORDER_FRAMES
OUTPUT_NAMES = ("beat_logits", "downbeat_logits")


class LogMelFrontend(nn.Module):
    def __init__(self, upstream):
        super().__init__()
        mel = upstream.spect_class
        self.fft_size = mel.spectrogram.n_fft
        self.hop_samples = mel.spectrogram.hop_length
        self.log_multiplier = upstream.log_multiplier
        self.register_buffer("window", mel.spectrogram.window)
        self.register_buffer("filterbank", mel.mel_scale.fb)

    def forward(self, waveform: Tensor) -> Tensor:
        # Use the upstream centered, reflect-padded Hann frontend. ONNX STFT
        # takes real/imaginary pairs and needs explicit frame-length normalization.
        half_window = self.fft_size // 2
        padded = F.pad(waveform.unsqueeze(0), (half_window, half_window), mode="reflect")
        spectrum = torch.stft(
            padded, self.fft_size, hop_length=self.hop_samples,
            window=self.window, center=False, return_complex=False,
        )[0]
        magnitude = spectrum.square().sum(dim=-1).sqrt() / (self.fft_size ** 0.5)
        return torch.log1p(self.log_multiplier * (magnitude.T @ self.filterbank))


class ChunkModel(nn.Module):
    def __init__(self, model):
        super().__init__()
        self.model = model

    def forward(self, spectrogram):
        logits = self.model(spectrogram.unsqueeze(0))
        return torch.cat((logits["beat"], logits["downbeat"]), dim=0)


class WaveformModel(nn.Module):
    def __init__(self, frontend, chunk_model):
        super().__init__()
        self.frontend = frontend
        self.chunk_model = chunk_model
        self.window_frames = WINDOW_FRAMES
        self.border_frames = BORDER_FRAMES
        self.hop_frames = HOP_FRAMES

    def forward(self, waveform: Tensor) -> tuple[Tensor, Tensor]:
        spectrogram = self.frontend(waveform)
        frames = spectrogram.size(0)
        border = self.border_frames
        hop = self.hop_frames
        padded = F.pad(spectrogram, (0, 0, border, border))
        chunks = (frames + hop - 1) // hop
        logits = waveform.new_zeros((2, 0))
        for index in range(chunks):
            # Align the last full window to the end. Earlier windows own any
            # overlapping logits, and each window discards its six-frame borders.
            start = index * hop
            window_start = min(start, max(0, frames - hop))
            prediction = self.chunk_model(padded[window_start:window_start + self.window_frames])
            begin = border + start - window_start
            logits = torch.cat((logits, prediction[:, begin:-border]), dim=1)
        return logits[0], logits[1]


def export_graph(path, model, frontend):
    # Keep rotary positions tied to each chunk's dynamic length during tracing.
    rotary_modules = [module for module in model.modules() if isinstance(module, RotaryEmbedding)]
    original_cache_settings = [module.cache_if_possible for module in rotary_modules]
    try:
        for module in rotary_modules:
            module.cache_if_possible = False
        example = torch.zeros(64, frontend.filterbank.shape[1])
        chunk_model = torch.jit.trace(ChunkModel(model).eval(), example, check_trace=False)
    finally:
        for module, cache_if_possible in zip(rotary_modules, original_cache_settings, strict=True):
            module.cache_if_possible = cache_if_possible

    graph = torch.jit.script(WaveformModel(frontend, chunk_model).eval())
    torch.onnx.export(
        graph, (torch.zeros(SAMPLE_RATE),), path, opset_version=17,
        dynamo=False, external_data=False,
        input_names=["waveform"], output_names=list(OUTPUT_NAMES),
        dynamic_axes={"waveform": {0: "samples"}, **{name: {0: "frames"} for name in OUTPUT_NAMES}},
    )


def verify_onnx(path, model, upstream, frontend):
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = torch.get_num_threads()
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    generator = torch.Generator().manual_seed(42)
    hop = frontend.hop_samples
    for name, samples in (
        ("minimum input", frontend.fft_size // 2 + 1),
        ("short waveform", 103 * hop + 11),
        ("last single-chunk frame count", HOP_FRAMES * hop - 1),
        ("first two-chunk frame count", HOP_FRAMES * hop),
        ("overlapping chunks", (2 * HOP_FRAMES + 23) * hop + 137),
    ):
        time = torch.arange(samples, dtype=torch.float32) / SAMPLE_RATE
        phase = time.remainder(0.24)
        waveform = 0.2 * torch.sin(2 * torch.pi * 72 * phase) * torch.exp(-35 * phase)
        waveform += 0.02 * torch.randn(samples, generator=generator)
        expected = split_predict_aggregate(
            spect=upstream(waveform), chunk_size=WINDOW_FRAMES, border_size=BORDER_FRAMES,
            overlap_mode="keep_first", model=model,
        )
        actual = session.run(list(OUTPUT_NAMES), {"waveform": waveform.numpy()})
        maximum_error = 0.0
        for key, logits in zip(("beat", "downbeat"), actual, strict=True):
            if logits.shape != (samples // hop + 1,):
                raise ValueError(f"{name}: unexpected {key} logits shape {logits.shape}")
            reference = expected[key].numpy()
            np.testing.assert_allclose(logits, reference, rtol=1e-3, atol=1e-3, err_msg=f"{name}: {key}")
            maximum_error = max(maximum_error, np.max(np.abs(logits - reference)))
        print(f"Verified {name} ({len(actual[0])} frames), maximum logit error {maximum_error:.2g}.", flush=True)


@torch.no_grad()
def export_model(checkpoint, output, verify):
    torch.set_num_threads(min(torch.get_num_threads(), 4))
    upstream = LogMelSpect(sample_rate=SAMPLE_RATE)
    frontend = LogMelFrontend(upstream).eval()
    model = load_model(str(checkpoint), device="cpu")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".beat-this-", dir=output.parent) as directory:
        staged = Path(directory) / "model.onnx"
        export_graph(staged, model, frontend)
        graph = onnx.load(staged)
        onnx.helper.set_model_props(graph, {
            "model": "beat-this-final0",
            "sample_rate": str(SAMPLE_RATE),
            "frame_rate": str(SAMPLE_RATE // frontend.hop_samples),
            "hop_samples": str(frontend.hop_samples),
            "min_samples": str(frontend.fft_size // 2 + 1),
            "chunk_frames": str(WINDOW_FRAMES),
            "border_frames": str(BORDER_FRAMES),
            "overlap_mode": "keep_first",
        })
        onnx.checker.check_model(graph, full_check=True)
        onnx.save(graph, staged)
        if verify:
            verify_onnx(staged, model, upstream, frontend)
        staged.replace(output)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--checkpoint", type=Path, help="Local final0 checkpoint (default: Torch cache or download)",
    )
    parser.add_argument(
        "-o", "--output", type=Path, default=DEFAULT_OUTPUT, help="ONNX destination (default: %(default)s)",
    )
    parser.add_argument(
        "--verify", action="store_true", help="Compare CPU ONNX Runtime logits against upstream PyTorch",
    )
    args = parser.parse_args(argv)
    if args.output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")

    cached = Path(torch.hub.get_dir()) / "checkpoints" / "beat_this-final0.ckpt"
    checkpoint = args.checkpoint or (cached if cached.is_file() else None)
    if checkpoint is not None:
        if not checkpoint.is_file():
            parser.error(f"checkpoint does not exist: {checkpoint}")
        if args.output.exists() and args.output.samefile(checkpoint):
            parser.error("output would overwrite the checkpoint")
    try:
        export_model(checkpoint or "final0", args.output, args.verify)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Saved {args.output}")


if __name__ == "__main__":
    main()
