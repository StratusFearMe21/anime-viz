#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "adtof-pytorch @ git+https://github.com/xavriley/ADTOF-pytorch.git@85c192e78f716ea0b111cc8a5ee4a8f6a3a4f8a9",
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
"""Export the pretrained ADTOF Plus drum onset network and audio frontend to ONNX."""

import argparse
from importlib.resources import files
import json
from pathlib import Path
import tempfile

from adtof_pytorch import ADTOFFrameRNN, FRAME_RNN_THRESHOLDS, LABELS_5, PeakPicker, load_pytorch_weights
from adtof_pytorch.audio import create_adtof_processor
import numpy as np
import onnx
import torch
from torch import nn
from torch.nn import functional as F


DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "adtof-plus.onnx"


class WaveformModel(nn.Module):
    def __init__(self, model, processor):
        super().__init__()
        self.model = model
        self.window_samples = processor.n_fft
        self.hop_samples = processor.hop_length
        self.register_buffer(
            "window", torch.from_numpy(np.hanning(self.window_samples).astype(np.float32)),
        )
        self.register_buffer("filterbank", torch.from_numpy(processor.filterbank.T.copy()))

    def forward(self, waveform):
        # The upstream librosa frontend uses centered, zero-padded Hann windows.
        half_window = self.window_samples // 2
        padded = F.pad(waveform, (half_window, half_window))
        spectrum = torch.stft(
            padded, self.window_samples, hop_length=self.hop_samples, window=self.window,
            center=False, return_complex=False,
        )
        # Match the upstream magnitude filterbank by dropping the Nyquist bin.
        magnitude = spectrum[:-1].square().sum(dim=-1).sqrt().T
        features = torch.log10(1 + magnitude @ self.filterbank)
        return self.model(features[None, :, :, None])[0]


def verify_onnx(path, model, processor):
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = torch.get_num_threads()
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    rng = np.random.default_rng(42)
    hop = processor.hop_length
    time = np.arange(157 * hop + 19, dtype=np.float32) / processor.sample_rate
    phase = np.mod(time, 0.25)
    # Alternate decaying bass hits with broadband transients.
    percussion = 0.8 * np.sin(2 * np.pi * 70 * phase) * np.exp(-48 * phase)
    percussion += 0.2 * rng.uniform(-1, 1, len(time)) * np.exp(-90 * np.mod(time + 0.125, 0.25))
    peak_picker = PeakPicker(fps=processor.fps)
    for name, waveform in (
        ("one sample", np.array([0.5], dtype=np.float32)),
        ("hop boundary", rng.uniform(-1, 1, hop).astype(np.float32)),
        ("silence", np.zeros(33 * hop - 1, dtype=np.float32)),
        ("percussion", percussion.astype(np.float32)),
    ):
        spectrogram = processor.apply_filterbank(processor.compute_stft(waveform)).T
        features = torch.from_numpy(spectrogram)[None, :, :, None]
        expected = model(features)[0].numpy()
        actual, = session.run(["activations"], {"waveform": waveform})
        expected_shape = (1 + len(waveform) // hop, len(LABELS_5))
        if actual.shape != expected_shape:
            raise ValueError(f"{name}: expected output shape {expected_shape}, got {actual.shape}")
        np.testing.assert_allclose(actual, expected, rtol=1e-4, atol=2e-5, err_msg=name)
        if peak_picker.pick(actual) != peak_picker.pick(expected):
            raise ValueError(f"{name}: ONNX and PyTorch picked different onsets")
        error = np.max(np.abs(actual - expected))
        print(f"Verified {name} ({len(actual)} frames), maximum activation error {error:.2g}.")


@torch.inference_mode()
def export_model(weights, output, verify):
    torch.set_num_threads(min(torch.get_num_threads(), 4))
    processor = create_adtof_processor()
    model = ADTOFFrameRNN(n_bins=processor.get_n_bins()).eval()
    load_pytorch_weights(model, str(weights), strict=True)
    wrapper = WaveformModel(model, processor).eval()

    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".adtof-", dir=output.parent) as directory:
        staged = Path(directory) / "model.onnx"
        torch.onnx.export(
            wrapper, (torch.zeros(100 * processor.hop_length),), staged,
            input_names=["waveform"], output_names=["activations"], opset_version=17,
            dynamo=False, external_data=False,
            dynamic_axes={"waveform": {0: "samples"}, "activations": {0: "frames"}},
        )
        graph = onnx.load(staged)
        onnx.helper.set_model_props(graph, {
            "model": "adtof-frame-rnn",
            "sample_rate": str(processor.sample_rate),
            "hop_samples": str(processor.hop_length),
            "window_samples": str(processor.n_fft),
            "pitch_order": json.dumps(LABELS_5),
            "peak_thresholds": json.dumps(FRAME_RNN_THRESHOLDS),
        })
        onnx.checker.check_model(graph, full_check=True)
        onnx.save(graph, staged)
        if verify:
            verify_onnx(staged, model, processor)
        staged.replace(output)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "-o", "--output", type=Path, default=DEFAULT_OUTPUT,
        help="Output ONNX (default: tools/checkpoints/adtof-plus.onnx)",
    )
    parser.add_argument(
        "--verify", action="store_true", help="Compare ONNX Runtime results against upstream PyTorch",
    )
    args = parser.parse_args(argv)
    if args.output.suffix.lower() != ".onnx":
        parser.error("output must have an .onnx extension")

    weights = Path(str(files("adtof_pytorch") / "data" / "adtof_frame_rnn_pytorch_weights.pth"))
    if not weights.is_file():
        parser.error(f"bundled ADTOF weights are missing: {weights}")
    if args.output.resolve() == weights.resolve() or (args.output.exists() and args.output.samefile(weights)):
        parser.error("output would overwrite the ADTOF weights")
    try:
        export_model(weights, args.output, args.verify)
    except Exception as error:
        parser.exit(1, f"error: {error}\n")
    print(f"Saved {args.output}")


if __name__ == "__main__":
    main()
