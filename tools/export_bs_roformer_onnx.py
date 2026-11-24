#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "audio-separator[cpu]==0.48.0",
#     "audioread>=3",  # Imported by audio-separator but absent from its dependencies.
#     "torch==2.15.0",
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
"""Convert a python-audio-separator BS-Roformer-SW checkpoint to ONNX."""

import argparse
import json
import os
from pathlib import Path

from onnx_export import export_pair
from onnx_verification import Verification, add_verification_arguments


STEMS = ("bass", "drums", "other", "vocals", "guitar", "piano")
DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "BS-Roformer-SW.onnx"


def load_config(path):
    import yaml

    class ModelConfigLoader(yaml.SafeLoader):
        pass

    # The upstream YAML contains Python tuple tags for a few sequences.
    ModelConfigLoader.add_constructor(
        "tag:yaml.org,2002:python/tuple", lambda loader, node: tuple(loader.construct_sequence(node))
    )
    with path.open(encoding="utf-8") as stream:
        config = yaml.load(stream, Loader=ModelConfigLoader)
    model = config["model"]
    for key in ("freqs_per_bands", "multi_stft_resolutions_window_sizes"):
        if key in model:
            model[key] = tuple(model[key])
    if (
        tuple(config["training"]["instruments"]) != STEMS
        or config["audio"]["sample_rate"] != 44100
        or not model["stereo"]
        or model["num_stems"] != len(STEMS)
        or model.get("linear_transformer_depth", 0)
        or model.get("stft_normalized", False)
        or model["stft_win_length"] != model["stft_n_fft"]
        or model["stft_n_fft"] % (2 * model["stft_hop_length"])
    ):
        raise ValueError("expected the stereo six-stem BS-Roformer-SW model configuration")
    return config


def waveform_model(torch, model, samples, optimized):
    from torch import nn
    from torch.nn import functional as F

    from onnx_fourier import fourier, windowed_fourier

    class WaveformModel(nn.Module):
        def __init__(self):
            super().__init__()
            self.model = model
            self.n_fft = model.stft_kwargs["n_fft"]
            self.hop = model.stft_kwargs["hop_length"]
            self.overlap = self.n_fft // self.hop
            self.pad = self.n_fft // 2
            self.frames = samples // self.hop + 1
            self.bins = self.n_fft // 2 + 1
            self.bands = len(model.band_split.dim_inputs)
            self.width = model.band_split.to_features[0][1].out_features
            for axis, transformer, length in zip(("time", "freq"), model.layers[0], (self.frames, self.bands)):
                rotary = transformer.layers[0][0].rotary_embed
                positions = rotary.get_seq_pos(length, device=rotary.freqs.device, dtype=torch.float32)
                angles = positions[:, None] * rotary.freqs[None, :]
                self.register_buffer(f"{axis}_cos", angles.cos().repeat_interleave(2, dim=-1))
                self.register_buffer(f"{axis}_sin", angles.sin().repeat_interleave(2, dim=-1))
            window = model.stft_window_fn()
            self.stft = windowed_fourier(window, self.hop, optimized)
            self.ifft = fourier(self.n_fft, optimized, inverse=True)
            self.register_buffer("window", window)
            envelope = self.overlap_add(window.square().expand(self.frames, -1))
            self.register_buffer("window_envelope", envelope[self.pad : self.pad + samples])

        @staticmethod
        def rotate(tensor, cos, sin):
            # Full-head rotary embedding, using explicit real/imag indexing to
            # avoid the TorchScript exporter's negative-axis unbind lowering.
            even = tensor[..., ::2]
            odd = tensor[..., 1::2]
            rotated = torch.stack((-odd, even), dim=-1).flatten(-2)
            return tensor * cos + rotated * sin

        def transform(self, features, transformer, cos, sin, batch, length):
            for attention, feed_forward in transformer.layers:
                normalized = attention.norm(features)
                qkv = attention.to_qkv(normalized).reshape(batch, length, 3, attention.heads, -1)
                qkv = qkv.permute(2, 0, 3, 1, 4)
                query = self.rotate(qkv[0], cos, sin)
                key = self.rotate(qkv[1], cos, sin)
                attended = F.scaled_dot_product_attention(query, key, qkv[2])
                gates = attention.to_gates(normalized).transpose(1, 2).unsqueeze(-1).sigmoid()
                attended = (attended * gates).transpose(1, 2).flatten(2)
                features = features + attention.to_out(attended)
                features = features + feed_forward(features)
            return transformer.norm(features)

        def overlap_add(self, frames):
            # Split each FFT frame into hop-sized blocks. Align and sum blocks
            # from consecutive frames to reconstruct the waveform.
            blocks = frames.unflatten(-1, (self.overlap, self.hop))
            shifted = [
                F.pad(blocks[..., offset, :], (0, 0, offset, self.overlap - 1 - offset))
                for offset in range(self.overlap)
            ]
            return sum(shifted[1:], shifted[0]).flatten(-2)

        def forward(self, waveform):
            padded = F.pad(waveform.reshape(2, samples), (self.pad, self.pad), mode="reflect")
            # The mask network expects frequency, channel, then real/imaginary.
            spectrum = self.stft(padded)
            spectrum = spectrum.permute(1, 2, 0, 3)
            features = self.model.band_split(spectrum.flatten(1).unsqueeze(0))

            for time_transformer, freq_transformer in self.model.layers:
                by_band = features.transpose(1, 2).reshape(self.bands, self.frames, self.width)
                by_band = self.transform(by_band, time_transformer, self.time_cos, self.time_sin, self.bands, self.frames)
                by_frame = by_band.transpose(0, 1)
                by_frame = self.transform(by_frame, freq_transformer, self.freq_cos, self.freq_sin, self.frames, self.bands)
                features = by_frame.unsqueeze(0)
            features = self.model.final_norm(features)

            masks = torch.stack([estimate(features) for estimate in self.model.mask_estimators], dim=1)
            masks = masks.reshape(len(STEMS), self.frames, self.bins, 2, 2)
            real, imag = spectrum[..., 0], spectrum[..., 1]
            mask_real, mask_imag = masks[..., 0], masks[..., 1]
            real, imag = real * mask_real - imag * mask_imag, real * mask_imag + imag * mask_real

            # Restore conjugate symmetry for the inverse DFT. DC and Nyquist
            # each occur once. Their imaginary components do not affect the real output.
            positive = torch.stack((real, imag), dim=-1)
            negative = torch.stack((real[:, :, 1:-1].flip(2), -imag[:, :, 1:-1].flip(2)), dim=-1)
            spectrum = torch.cat((positive, negative), dim=2).permute(0, 3, 1, 2, 4)
            time_frames = self.ifft.inverse_real(spectrum) * self.window
            audio = self.overlap_add(time_frames)[..., self.pad : self.pad + samples]
            return (audio / self.window_envelope).reshape(1, len(STEMS), 2, samples)

    return WaveformModel().eval()


def verify_onnx(session, model, waveform):
    import numpy as np

    expected = model(waveform).numpy()
    (actual,) = session.run(["stems"], {"waveform": waveform.numpy()}, "stereo chunk")
    np.testing.assert_allclose(actual, expected, rtol=3e-3, atol=2e-4, equal_nan=False)
    print(f"ONNX Runtime verified against PyTorch (max absolute error {np.max(np.abs(actual - expected)):.3g}).", flush=True)


def export_model(checkpoint, config_path, output, chunk_samples, verification):
    import onnx
    import torch
    from audio_separator.separator.uvr_lib_v5.roformer.bs_roformer import BSRoformer

    config = load_config(config_path)
    hop = config["model"]["stft_hop_length"]
    if chunk_samples is None:
        chunk_samples = hop * (config["inference"]["dim_t"] - 1)
    if chunk_samples <= config["model"]["stft_n_fft"] // 2 or chunk_samples % hop:
        raise ValueError(f"chunk size must be a multiple of {hop} greater than half the FFT size")

    torch.set_num_threads(min(8, os.cpu_count() or 1))
    model = BSRoformer(**config["model"]).eval()
    state = torch.load(checkpoint, map_location="cpu", weights_only=True, mmap=True)
    model.load_state_dict(state, strict=True, assign=True)
    del state
    waveform = 0.1 * torch.randn((1, 2, chunk_samples), generator=torch.Generator().manual_seed(0))

    print(f"Exporting one stereo chunk of {chunk_samples} samples at 44,100 Hz.", flush=True)
    @torch.no_grad()
    def write_graph(staged, optimized):
        wrapper = waveform_model(torch, model, chunk_samples, optimized)
        torch.onnx.export(
            wrapper, (waveform,), staged, input_names=["waveform"], output_names=["stems"],
            opset_version=17, dynamo=False, external_data=False,
        )
        graph = onnx.load(staged)
        onnx.helper.set_model_props(graph, {
            "sample_rate": "44100",
            "chunk_samples": str(chunk_samples),
            "stem_names": json.dumps(STEMS),
        })
        onnx.save(graph, staged)
        del graph
        onnx.checker.check_model(str(staged), full_check=True)

    @torch.no_grad()
    def verify_pair(staged, baseline):
        print("Comparing all six stems with the original PyTorch model.", flush=True)
        session = verification.session(
            staged, baseline, torch.get_num_threads(), rtol=3e-3, atol=2e-4,
        )
        verify_onnx(session, model, waveform)

    export_pair(
        output, write_graph, verify_pair if verification.enabled else None,
        protected=(checkpoint, config_path),
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", type=Path, help="Local BS-Roformer-SW.ckpt")
    parser.add_argument("--config", type=Path, help="Matching YAML (default: beside the checkpoint)")
    parser.add_argument(
        "-o", "--output", type=Path, default=DEFAULT_OUTPUT,
        help="Output ONNX (default: tools/checkpoints/BS-Roformer-SW.onnx)",
    )
    parser.add_argument("--chunk-samples", type=int, help="Fixed input chunk length (default: from the YAML)")
    add_verification_arguments(parser)
    args = parser.parse_args(argv)

    config = args.config or args.checkpoint.with_suffix(".yaml")
    output = args.output
    for path in (args.checkpoint, config):
        if not path.is_file():
            parser.error(f"input file does not exist: {path}")
        if path.resolve() == output.resolve() or (output.exists() and output.samefile(path)):
            parser.error(f"output would overwrite an input file: {path}")
    if output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")
    try:
        export_model(args.checkpoint, config, output, args.chunk_samples, Verification(args))
    except Exception as error:
        parser.exit(1, f"error: {error}\n")


if __name__ == "__main__":
    main()
