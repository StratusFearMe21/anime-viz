# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = ["audio-separator[cpu]==0.48.0", "audioread>=3", "torch==2.15.0"]
#
# [tool.uv.sources]
# torch = { index = "pytorch-cpu", marker = "sys_platform != 'darwin'" }
#
# [[tool.uv.index]]
# name = "pytorch-cpu"
# url = "https://download.pytorch.org/whl/cpu"
# explicit = true
# ///
"""Run the upstream Python separator on the inputs for the Rust parity test."""

import argparse
from pathlib import Path

from audio_separator.separator import Separator
import numpy as np
import soundfile as sf
import torch
import yaml


class LocalSeparator(Separator):
    def download_model_files(self, model_filename):
        # Supply the existing checkpoint and config through the regular loader.
        # Catalog retrieval and downloading are outside the parity test.
        checkpoint = Path(self.model_file_dir) / model_filename
        config = checkpoint.with_suffix(".yaml")
        for path in (checkpoint, config):
            if not path.is_file():
                raise FileNotFoundError(path)
        return model_filename, "MDXC", checkpoint.stem, str(checkpoint), str(config)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("model_dir", type=Path)
    parser.add_argument("output_dir", type=Path)
    parser.add_argument("chunk_samples", type=int)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()

    checkpoint = args.model_dir / "BS-Roformer-SW.ckpt"
    with checkpoint.with_suffix(".yaml").open(encoding="utf-8") as stream:
        config = yaml.load(stream, Loader=yaml.FullLoader)
    stems = config["training"]["instruments"]
    hop = config["model"]["stft_hop_length"]
    chunk = args.chunk_samples
    if chunk <= 0 or chunk % hop:
        raise ValueError(f"Expected chunk length to be a multiple of the checkpoint's hop ({hop})")

    audio, rate = sf.read(args.fixture, dtype="float32", always_2d=True)
    torch.set_num_threads(args.threads)
    torch.set_num_interop_threads(1)
    separator = LocalSeparator(
        model_file_dir=str(args.model_dir),
        output_dir=str(args.output_dir),
        sample_rate=rate,
        normalization_threshold=1.0,
        use_soundfile=True,
        mdxc_params={"override_model_segment_size": True, "segment_size": chunk // hop + 1, "overlap": 2},
    )
    separator.torch_device = torch.device("cpu")
    separator.onnx_execution_provider = ["CPUExecutionProvider"]
    separator.load_model(checkpoint.name)

    # A fixed-length ONNX export pads the short bumper. Give the dynamic
    # PyTorch model the same context and let the Rust test compare the unpadded samples.
    padded = np.pad(audio, ((0, max(0, chunk - len(audio))), (0, 0)))
    repeated = np.tile(audio, (max(2, chunk // len(audio) + 1), 1))
    for case, samples in (("bumper", padded), ("overlap", repeated)):
        path = args.output_dir / f"{case}.wav"
        # The upstream writer inherits the input WAV subtype, so use float32
        # to compare waveforms without an integer quantization step.
        sf.write(path, samples, rate, subtype="FLOAT")
        outputs = separator.separate(str(path), custom_output_names={stem: f"{case}_{stem}" for stem in stems})
        if set(outputs) != {f"{case}_{stem}.wav" for stem in stems}:
            raise RuntimeError(f"Unexpected output stems: {outputs}")


if __name__ == "__main__":
    main()
