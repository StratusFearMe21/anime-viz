#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "mdx23c-drum-separation @ git+https://github.com/xavriley/mdx23c-drum-separation.git@80ae44e3d2c091e7413512bfb2a2ec7c989a095c",
#     "torch==2.15.0",
#     "onnx==1.23.2",
#     "onnxruntime==1.32.0",
# ]
#
# [tool.uv.sources]
# torch = { index = "pytorch-cpu", marker = "sys_platform != 'darwin'" }
#
# [[tool.uv.index]]
# name = "pytorch-cpu"
# url = "https://download.pytorch.org/whl/cpu"
# explicit = true
# ///
"""Export the five-stem MDX23C DrumSep model used by ADTOF Plus to ONNX."""

import argparse
import json
from pathlib import Path
import tempfile

from mdx23c import TFC_TDF_net
from mdx23c.config import _dict_to_namespace
from mdx23c.model_hub import download_model_files, get_model_info
import numpy as np
import onnx
import torch
from torch.nn import functional as F
import yaml


MODEL_KEY = "stems_from_kit"
STEMS = ("kick", "snare", "toms", "hh", "cymbals")
DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "mdx23c-drumsep.onnx"


class InverseDFT(torch.autograd.Function):
    @staticmethod
    def forward(ctx, spectrum):
        complex_spectrum = torch.view_as_complex(spectrum.contiguous())
        return torch.view_as_real(torch.fft.ifft(complex_spectrum))

    @staticmethod
    def symbolic(graph, spectrum):
        result = graph.op("DFT", spectrum, axis_i=-2, inverse_i=1)
        return result.setType(spectrum.type())


class WaveformSTFT:
    def __init__(self, upstream, samples):
        self.n_fft = upstream.n_fft
        self.hop = upstream.hop_length
        self.pad = self.n_fft // 2
        self.dim_f = upstream.dim_f
        self.window = upstream.window
        self.samples = samples
        self.frames = samples // self.hop + 1
        self.overlap = self.n_fft // self.hop
        squared_window = self.window.square().expand(self.frames, -1)
        self.envelope = self.overlap_add(squared_window)[self.pad : self.pad + samples]

    def __call__(self, waveform):
        padded = F.pad(waveform.reshape(2, self.samples), (self.pad, self.pad), mode="reflect")
        spectrum = torch.stft(
            padded, self.n_fft, hop_length=self.hop, window=self.window,
            center=False, return_complex=False,
        )
        # Preserve the upstream channel, real/imaginary, frequency, frame layout.
        return spectrum[:, :self.dim_f].permute(0, 3, 1, 2).reshape(1, 4, self.dim_f, self.frames)

    def overlap_add(self, frames):
        # Sum hop-sized blocks from consecutive frames at their waveform offsets.
        blocks = frames.unflatten(-1, (self.overlap, self.hop))
        shifted = [
            F.pad(blocks[..., offset, :], (0, 0, offset, self.overlap - 1 - offset))
            for offset in range(self.overlap)
        ]
        return sum(shifted[1:], shifted[0]).flatten(-2)

    def inverse(self, spectrum):
        spectrum = spectrum.reshape(len(STEMS), 2, 2, self.dim_f, self.frames)
        spectrum = spectrum.permute(0, 1, 4, 3, 2)
        # Restore the omitted high bins with zeros, then mirror the interior
        # bins with conjugation to reconstruct the full real-signal spectrum.
        positive = F.pad(spectrum, (0, 0, 0, self.pad + 1 - self.dim_f))
        interior = positive[..., 1:-1, :].flip(-2)
        negative = torch.stack((interior[..., 0], -interior[..., 1]), dim=-1)
        full_spectrum = torch.cat((positive, negative), dim=-2)
        frames = InverseDFT.apply(full_spectrum)[..., 0] * self.window
        waveform = self.overlap_add(frames)[..., self.pad : self.pad + self.samples]
        return (waveform / self.envelope).unsqueeze(0)


def load_config(path):
    with path.open(encoding="utf-8") as stream:
        config = _dict_to_namespace(yaml.safe_load(stream))
    audio = config.audio
    samples = getattr(config.inference, "chunk_size", audio.chunk_size)
    if (
        tuple(config.training.instruments) != STEMS
        or config.training.target_instrument
        or audio.sample_rate != 44100
        or audio.num_channels != 2
    ):
        raise ValueError("expected the five-stem, stereo 44.1 kHz MDX23C DrumSep configuration")
    if (
        audio.hop_length <= 0
        or audio.n_fft <= 0
        or audio.n_fft % (2 * audio.hop_length)
        or not 0 < audio.dim_f <= audio.n_fft // 2 + 1
        or samples <= audio.n_fft // 2
        or samples % audio.hop_length
    ):
        raise ValueError("expected a hop-aligned chunk and an FFT window that is an even multiple of the hop")
    scale = config.model.scale[0] ** config.model.num_scales
    if (samples // audio.hop_length + 1) % scale:
        raise ValueError(f"the chunk's STFT frame count must be divisible by {scale}")
    return config, samples


def verification_waveform(samples, sample_rate):
    time = torch.arange(samples, dtype=torch.float32) / sample_rate
    phase = time.remainder(0.5)
    kick = 0.6 * (2 * torch.pi * 63 * phase).sin() * (-36 * phase).exp()
    noise = torch.randn((2, samples), generator=torch.Generator().manual_seed(42))
    envelopes = (-140 * (time + 0.125).remainder(0.25)).exp()
    return (kick + 0.08 * noise * envelopes).unsqueeze(0)


def verify_onnx(path, model, waveform, threads):
    import onnxruntime as ort

    print("Running upstream PyTorch on the verification chunk.", flush=True)
    expected = model(waveform).numpy()
    print("Running ONNX Runtime on the same chunk.", flush=True)
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    actual, = session.run(["stems"], {"waveform": waveform.numpy()})
    if actual.shape != expected.shape:
        raise ValueError(f"expected output shape {expected.shape}, got {actual.shape}")
    for name, predicted, reference in zip(STEMS, actual[0], expected[0]):
        np.testing.assert_allclose(predicted, reference, rtol=3e-3, atol=2e-4, equal_nan=False, err_msg=name)
        error = np.max(np.abs(predicted - reference))
        print(f"Verified {name}, maximum waveform error {error:.3g}.", flush=True)


@torch.inference_mode()
def export_model(checkpoint, config_path, output, verify):
    threads = min(torch.get_num_threads(), 8)
    torch.set_num_threads(threads)
    config, samples = load_config(config_path)
    model = TFC_TDF_net(config).eval()
    state = torch.load(checkpoint, map_location="cpu", weights_only=True, mmap=True)
    state = state.get("state", state)
    state = state.get("state_dict", state)
    model.load_state_dict(state, strict=True, assign=True)
    del state
    waveform = verification_waveform(samples, config.audio.sample_rate)

    print(f"Exporting one stereo chunk of {samples:,} samples at {config.audio.sample_rate:,} Hz.", flush=True)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".mdx23c-", dir=output.parent) as directory:
        staged = Path(directory) / "model.onnx"
        upstream_stft = model.stft
        model.stft = WaveformSTFT(upstream_stft, samples)
        try:
            torch.onnx.export(
                model, (waveform,), staged, input_names=["waveform"], output_names=["stems"],
                opset_version=17, dynamo=False, external_data=False,
            )
        finally:
            model.stft = upstream_stft

        graph = onnx.load(staged)
        onnx.helper.set_model_props(graph, {
            "model": "mdx23c-drumsep",
            "sample_rate": str(config.audio.sample_rate),
            "chunk_samples": str(samples),
            "stem_names": json.dumps(STEMS),
            "num_overlap": str(config.inference.num_overlap),
        })
        onnx.save(graph, staged)
        del graph
        onnx.checker.check_model(str(staged), full_check=True)
        if verify:
            verify_onnx(staged, model, waveform, threads)
        staged.replace(output)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "checkpoint", nargs="?", type=Path,
        help="Local DrumSep checkpoint (default: the checkpoint cached by ADTOF Plus)",
    )
    parser.add_argument("--config", type=Path, help="Matching YAML for a local checkpoint")
    parser.add_argument(
        "-o", "--output", type=Path, default=DEFAULT_OUTPUT,
        help="Output ONNX (default: tools/checkpoints/mdx23c-drumsep.onnx)",
    )
    parser.add_argument("--verify", action="store_true", help="Compare all five stems against upstream PyTorch")
    args = parser.parse_args(argv)
    if args.output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")
    if args.checkpoint is None and args.config is not None:
        parser.error("--config requires a local checkpoint")
    try:
        if args.checkpoint is None:
            checkpoint, config = map(Path, download_model_files(MODEL_KEY))
        else:
            checkpoint = args.checkpoint
            config = args.config or checkpoint.with_name(get_model_info(MODEL_KEY)["config_file"])
        for path in (checkpoint, config):
            if not path.is_file():
                parser.error(f"input file does not exist: {path}")
            if args.output.resolve() == path.resolve() or (args.output.exists() and args.output.samefile(path)):
                parser.error(f"output would overwrite an input file: {path}")
        export_model(checkpoint, config, args.output, args.verify)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Saved {args.output}")


if __name__ == "__main__":
    main()
