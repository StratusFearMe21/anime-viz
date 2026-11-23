# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "mdx23c-drum-separation @ git+https://github.com/xavriley/mdx23c-drum-separation.git@80ae44e3d2c091e7413512bfb2a2ec7c989a095c",
#     "adtof-pytorch @ git+https://github.com/xavriley/ADTOF-pytorch.git@85c192e78f716ea0b111cc8a5ee4a8f6a3a4f8a9",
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
"""Run the upstream CPU DrumSep and ADTOF models for the Rust parity test."""

import argparse
import json
from pathlib import Path

from adtof_pytorch import ADTOFFrameRNN, LABELS_5, PeakPicker, get_default_weights_path, load_pytorch_weights
from adtof_pytorch.audio import create_adtof_processor
from mdx23c import TFC_TDF_net, get_model_info
from mdx23c.config import _dict_to_namespace
from mdx23c.inference import demix
import numpy as np
import torch
import yaml


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model_dir", type=Path)
    parser.add_argument("work_dir", type=Path)
    parser.add_argument("threads", type=int)
    args = parser.parse_args()

    torch.set_num_threads(args.threads)
    torch.set_num_interop_threads(1)
    info = get_model_info("stems_from_kit")
    with (args.model_dir / info["config_file"]).open(encoding="utf-8") as stream:
        config = _dict_to_namespace(yaml.safe_load(stream))
    # The ONNX graph runs one window at a time. Use the same batch size for
    # upstream demix, whose edge-fade selection depends on the batch position.
    config.inference.batch_size = 1
    config.training.use_amp = False
    drumsep = TFC_TDF_net(config).eval()
    state = torch.load(
        args.model_dir / info["checkpoint_file"], map_location="cpu", weights_only=True, mmap=True,
    )
    state = state.get("state", state)
    state = state.get("state_dict", state)
    drumsep.load_state_dict(state, strict=True, assign=True)
    del state

    pcm = np.fromfile(args.work_dir / "input.f32", dtype="<f4").astype(np.float32, copy=False)
    reference_stems = demix(config, drumsep, pcm.reshape(-1, 2).T, "cpu", "mdx23c")
    for name, stereo in reference_stems.items():
        stereo.mean(axis=0).astype("<f4", copy=False).tofile(args.work_dir / f"reference_{name}.f32")

    processor = create_adtof_processor()
    adtof = ADTOFFrameRNN(n_bins=processor.get_n_bins()).eval()
    load_pytorch_weights(adtof, get_default_weights_path(), strict=True)
    picker = PeakPicker(fps=processor.fps)
    reference_peaks = {}
    with torch.inference_mode():
        for name, stem_pitch in zip(config.training.instruments, LABELS_5, strict=True):
            # Feed both ADTOF implementations the same separated mono PCM.
            pcm = np.fromfile(args.work_dir / f"native_{name}.f32", dtype="<f4").astype(np.float32, copy=False)
            features = processor.apply_filterbank(processor.compute_stft(pcm)).T
            activations = adtof(torch.from_numpy(features)[None, :, :, None])[0].numpy()
            activations.astype("<f4", copy=False).tofile(args.work_dir / f"{name}_activations.f32")
            onsets = picker.pick(activations)[0]
            reference_peaks[name] = [
                [round(time * processor.fps) for time in onsets[pitch]]
                if pitch in (stem_pitch, 47) else []
                for pitch in LABELS_5
            ]
    (args.work_dir / "peaks.json").write_text(json.dumps(reference_peaks), encoding="utf-8")


if __name__ == "__main__":
    main()
