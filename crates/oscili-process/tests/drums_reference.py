# /// script
# requires-python = ">=3.11,<3.13"
# dependencies = [
#     "mdx23c-drum-separation @ git+https://github.com/xavriley/mdx23c-drum-separation.git@80ae44e3d2c091e7413512bfb2a2ec7c989a095c",
#     "adtof-pytorch @ git+https://github.com/xavriley/ADTOF-pytorch.git@85c192e78f716ea0b111cc8a5ee4a8f6a3a4f8a9",
#     "torch==2.15.0",
#     "essentia==2.1b6.dev1389",
#     "soundfile",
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
"""Run upstream DrumSep, ADTOF and Essentia for the Rust parity test."""

import argparse
import json
import math
from pathlib import Path

from adtof_pytorch import ADTOFFrameRNN, LABELS_5, PeakPicker, get_default_weights_path, load_pytorch_weights
from adtof_pytorch.audio import create_adtof_processor
import essentia.standard as es
from mdx23c import TFC_TDF_net, get_model_info
from mdx23c.config import _dict_to_namespace
from mdx23c.inference import demix
import numpy as np
import soundfile
import torch
import yaml


def drum_loudness(path, pcm):
    # Exercise the real EqloudLoader on the exact mono samples passed to Rust.
    soundfile.write(path, pcm, 44_100, subtype="FLOAT")
    filtered = es.EqloudLoader(filename=str(path), replayGain=-3)()
    window = es.Windowing(type="hann")
    measure = es.Loudness()
    levels = []
    frames = es.FrameGenerator(filtered, frameSize=1024, hopSize=441, startFromZero=True)
    for frame in frames:
        loudness = measure(window(frame))
        levels.append(10 * math.log10(loudness) if loudness > 0 else -90.0)
    return np.array(levels)


def drum_notes(name, peaks, levels, sample_count):
    # ADTOF Plus pitch and velocity mapping on shared onset frames.
    loudest = max(levels)
    velocity_curve = np.zeros(len(levels), dtype=int)
    if loudest > -90:
        relative = (np.clip(levels, -90, loudest) + 90) / (loudest + 90)
        if name in ("kick", "snare"):
            relative = np.clip(relative, 0.33, 1) ** 1.75
        velocity_curve = (relative * 127).astype(int)
    notes = []
    for pitch, frames in zip(LABELS_5, peaks, strict=True):
        for index, frame in enumerate(frames):
            if frame * 441 >= sample_count:
                break
            key = pitch
            if index + 1 < len(frames) and pitch in (42, 49):
                tail = levels[frame:min(frame + 15, frames[index + 1])] + 90
                if tail.size:
                    sustained = min(tail) > 0.75 * max(tail)
                    if pitch == 42 and sustained:
                        key = 46
                    if pitch == 49 and not sustained:
                        key = 51
            start = max(0, frame - 2)
            nearby = levels[start:frame + 2]
            velocity = 40
            if nearby.size:
                peak = start + np.argmax(nearby)
                velocity = int(max(velocity_curve[max(0, peak - 1):peak + 2])) or 40
            notes.append((frame, key, velocity))
    return notes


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
    reference_notes = {}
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
            levels = drum_loudness(args.work_dir / f"{name}.wav", pcm)
            levels.astype("<f4").tofile(args.work_dir / f"{name}_loudness.f32")
            reference_notes[name] = drum_notes(name, reference_peaks[name], levels, len(pcm))
    (args.work_dir / "peaks.json").write_text(json.dumps(reference_peaks), encoding="utf-8")
    (args.work_dir / "notes.json").write_text(json.dumps(reference_notes), encoding="utf-8")


if __name__ == "__main__":
    main()
