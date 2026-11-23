#!/usr/bin/env python3
"""Export the Hugging Face SongFormer checkpoint from mono PCM to ONNX logits."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

import torch
from torch import nn

MODEL_ID = "ASLP-lab/SongFormer"
REVISION = "a75880ed1b7375ac71860ec6c4fc9c899cf99515"
DEFAULT_OUTPUT = Path(__file__).resolve().parent / "checkpoints" / "songformer.onnx"
SAMPLE_RATE = 24_000
LOCAL_SAMPLES = 30 * SAMPLE_RATE
MIN_CHUNK_SAMPLES = 1025  # Upstream skips pieces of at most 1,024 samples.
MIN_WINDOW_SAMPLES = 2160  # Three encoder frames for the section head's stride-three convolution.
HIDDEN_LAYER = 10
OUTPUT_NAMES = ("function_logits", "boundary_logits")


def load_model(revision):
    from huggingface_hub import snapshot_download
    from transformers import AutoModel

    snapshot = Path(snapshot_download(
        repo_id=MODEL_ID, revision=revision,
        allow_patterns=["*.py", "*.json", "model.safetensors"],
    ))
    # Upstream imports bundled modules by their top-level names and loads JSON
    # files relative to this directory.
    sys.path.insert(0, str(snapshot))
    os.environ["SONGFORMER_LOCAL_DIR"] = str(snapshot)
    model = AutoModel.from_pretrained(
        snapshot, trust_remote_code=True, use_safetensors=True, low_cpu_mem_usage=False,
    ).eval()
    return model, snapshot.name


class MelSpectrogram(nn.Module):
    """Use the upstream mel filters with an ONNX-compatible real/imaginary STFT."""

    def __init__(self, frontend):
        super().__init__()
        mel = frontend.mel_stft
        spectrogram = mel.spectrogram
        self.register_buffer("window", spectrogram.window)
        self.fft_size = spectrogram.n_fft
        self.hop_size = spectrogram.hop_length
        self.mel_scale = mel.mel_scale
        self.to_db = frontend.amplitude_to_db

    def forward(self, waveform):
        spectrum = torch.stft(
            waveform, self.fft_size, self.hop_size, window=self.window,
            return_complex=False,
        )
        power = spectrum.square().sum(dim=-1)
        return self.to_db(self.mel_scale(power))[..., :-1]


class RotaryPositions(nn.Module):
    """Compute the Conformer positions afresh for each dynamic waveform length."""

    def __init__(self, positions):
        super().__init__()
        self.register_buffer("inv_freq", positions.inv_freq)

    def forward(self, hidden):
        steps = torch.arange(hidden.shape[1], device=hidden.device).type_as(self.inv_freq)
        frequencies = steps[:, None] * self.inv_freq
        angles = torch.cat((frequencies, frequencies), dim=-1)
        return torch.stack((angles.cos(), angles.sin()))[:, :, None, None, :].type_as(hidden)


class AudioEncoder(nn.Module):
    def __init__(self, encoder):
        super().__init__()
        feature = "melspec_2048"
        self.mel = MelSpectrogram(encoder.preprocessor_melspec_2048)
        self.mean = encoder.stat[f"{feature}_mean"]
        self.std = encoder.stat[f"{feature}_std"]
        self.conv = encoder.conv
        self.layers = encoder.conformer.layers[:HIDDEN_LAYER]
        self.positions = RotaryPositions(encoder.conformer.embed_positions)

    def forward(self, waveform):
        hidden = self.conv((self.mel(waveform) - self.mean) / self.std)
        positions = self.positions(hidden)
        # Transformers collects hidden_states[10] before layer 11 and the
        # final normalization. The rest of either pretrained encoder is unused.
        for layer in self.layers:
            hidden = layer(hidden, relative_position_embeddings=positions)[0]
        return hidden


class AudioEmbeddings(nn.Module):
    def __init__(self, model):
        super().__init__()
        self.musicfm = AudioEncoder(model.musicfm)
        self.muq = AudioEncoder(model.muq.model)

    def forward(self, waveform):
        return self.musicfm(waveform), self.muq(waveform)


class SectionHead(nn.Module):
    def __init__(self, model, dataset_id):
        super().__init__()
        self.head = model.songformer
        self.register_buffer("dataset_ids", torch.tensor([dataset_id]))
        self.register_buffer("label_mask", torch.tensor(model.dataset_id2label_mask[dataset_id]))

    def forward(self, embeddings):
        logits = self.head.forward_func({
            "input_embeddings": embeddings, "dataset_ids": self.dataset_ids, "masks": None,
        })
        function_logits = logits["function_logits"].masked_fill(self.label_mask, -torch.inf)
        return function_logits, logits["boundary_logits"]


class SongFormerWindow(nn.Module):
    def __init__(self, encoder, head, hop_samples):
        super().__init__()
        self.encoder = encoder
        self.head = head
        self.hop_samples = hop_samples
        self.local_samples = LOCAL_SAMPLES
        self.min_chunk_samples = MIN_CHUNK_SAMPLES

    def forward(self, waveform):
        # The first iteration encodes the global context. The same ONNX Loop
        # body then encodes the 30-second local pieces without copying weights.
        length = waveform.size(1)
        local_length = min(length, self.hop_samples)
        chunk_count = (
            local_length + self.local_samples - self.min_chunk_samples
        ) // self.local_samples
        musicfm_pieces: list[torch.Tensor] = []
        muq_pieces: list[torch.Tensor] = []
        for index in range(1 + chunk_count):
            start = max(0, (index - 1) * self.local_samples)
            end = length if index == 0 else min(local_length, start + self.local_samples)
            musicfm, muq = self.encoder(waveform[:, start:end])
            musicfm_pieces.append(musicfm)
            muq_pieces.append(muq)
        musicfm_global, muq_global = musicfm_pieces[0], muq_pieces[0]
        del musicfm_pieces[0]
        del muq_pieces[0]
        musicfm_local = torch.cat(musicfm_pieces, dim=1)
        muq_local = torch.cat(muq_pieces, dim=1)
        local_frames = min(musicfm_local.size(1), muq_local.size(1))
        global_frames = min(musicfm_global.size(1), muq_global.size(1))
        frames = min(local_frames, global_frames)
        embeddings = torch.cat((
            musicfm_local[:, :frames], muq_local[:, :frames],
            musicfm_global[:, :frames], muq_global[:, :frames],
        ), dim=-1)
        return self.head(embeddings)


def reference_logits(model):
    """Capture original Hugging Face logits on both sides of a 30-second split."""
    examples = []
    random = torch.Generator().manual_seed(0)
    for samples in (MIN_WINDOW_SAMPLES, 3 * SAMPLE_RATE, 31 * SAMPLE_RATE + 137):
        time = torch.arange(samples, dtype=torch.float32) / SAMPLE_RATE
        waveform = (0.12 * torch.sin(2 * torch.pi * 220 * time)
                    + 0.08 * torch.sin(2 * torch.pi * 330 * time)
                    + 0.02 * torch.randn(samples, generator=random))
        captured = []
        infer = model.songformer.infer

        def capture(*args, **kwargs):
            result = infer(*args, **kwargs)
            captured.append(tuple(result[1][name].numpy() for name in OUTPUT_NAMES))
            return result

        with patch.object(model.songformer, "infer", side_effect=capture):
            model(waveform.numpy())
        (expected,) = captured
        examples.append((waveform[None].numpy(), expected))
    return examples


def export_graph(model, dataset_id, path):
    from x_transformers import x_transformers

    def trace_size(tensor, pattern):
        # The upstream size helper calls int() on JIT's symbolic dimensions.
        axis = {"b [h] n d": 1, "b h [i] d": 2, "b h [j] d": 2,
                "b h [n] d": 2, "b n d -> n": 1}[pattern]
        return tensor.size(axis)

    # Trace the neural components and script the audio slicing so the final
    # partial local piece and the output length remain dynamic in ONNX.
    waveform = torch.zeros(1, SAMPLE_RATE)
    encoder = torch.jit.trace(AudioEmbeddings(model).eval(), waveform, check_trace=False)
    embeddings = torch.zeros(1, 25, model.songformer.config.input_dim_raw)
    with patch.object(x_transformers, "size", trace_size):
        head = torch.jit.trace(SectionHead(model, dataset_id).eval(), embeddings, check_trace=False)
    graph = torch.jit.script(SongFormerWindow(encoder, head, model.config.hop_size * SAMPLE_RATE).eval())
    torch.onnx.export(
        graph, (waveform,), str(path), dynamo=False, opset_version=17,
        input_names=["waveform"], output_names=list(OUTPUT_NAMES),
        dynamic_axes={"waveform": {1: "samples"}, **{name: {1: "frames"} for name in OUTPUT_NAMES}},
    )


def pack_weights(graph, graph_path, output_name):
    """Pack PyTorch's external initializers into one content-addressed file."""
    from onnx.external_data_helper import ExternalDataInfo, set_external_data, uses_external_data

    digest = hashlib.sha256()
    packed = graph_path.parent / "weights.tmp"
    external_tensors = []
    with packed.open("wb") as weights:
        for tensor in graph.graph.initializer:
            if not uses_external_data(tensor):
                continue
            data = ExternalDataInfo(tensor)
            offset = weights.tell()
            with (graph_path.parent / data.location).open("rb") as source:
                source_offset = data.offset or 0
                remaining = data.length
                if remaining is None:
                    remaining = source.seek(0, os.SEEK_END) - source_offset
                source.seek(source_offset)
                while remaining:
                    block = source.read(min(remaining, 8 * 1024 * 1024))
                    if not block:
                        raise ValueError(f"Truncated ONNX initializer {tensor.name}")
                    digest.update(block)
                    weights.write(block)
                    remaining -= len(block)
            external_tensors.append((tensor, offset, weights.tell() - offset))
    if not external_tensors:
        return None
    location = f"{output_name}.{digest.hexdigest()[:16]}.data"
    for tensor, offset, length in external_tensors:
        # ONNX's helper requires a raw_data field when setting external data.
        tensor.raw_data = b""
        set_external_data(tensor, location, offset=offset, length=length)
        tensor.ClearField("raw_data")
    target = packed.with_name(location)
    packed.rename(target)
    return target


def verify(path, examples, threads):
    import numpy as np
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    for waveform, expected in examples:
        actual = session.run(list(OUTPUT_NAMES), {"waveform": waveform})
        for name, got, want in zip(OUTPUT_NAMES, actual, expected, strict=True):
            np.testing.assert_allclose(got, want, rtol=3e-3, atol=3e-3, err_msg=name)
        print(f"Verified {waveform.shape[1] / SAMPLE_RATE:.3f} s waveform against Hugging Face PyTorch", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-o", "--output", type=Path, default=DEFAULT_OUTPUT, help="ONNX destination")
    parser.add_argument("--revision", default=REVISION, help="Hugging Face revision (default: %(default)s)")
    parser.add_argument("--verify", action="store_true", help="Compare ONNX Runtime CPU with upstream PyTorch")
    parser.add_argument("--threads", type=int, default=8, help="CPU inference threads (default: %(default)s)")
    args = parser.parse_args()
    if args.threads < 1:
        parser.error("--threads must be positive")

    import onnx

    torch.set_num_threads(args.threads)
    output = args.output.absolute()
    print(f"Loading {MODEL_ID} at {args.revision} on CPU", flush=True)
    with torch.no_grad():
        model, revision = load_model(args.revision)
        from dataset.label2id import DATASET_LABEL_TO_DATASET_ID, ID_TO_LABEL

        dataset_id = DATASET_LABEL_TO_DATASET_ID["SongForm-HX-8Class"]
        config = model.config
        labels = {
            index: ID_TO_LABEL[index]
            for index, masked in enumerate(model.dataset_id2label_mask[dataset_id])
            if not masked
        }
        examples = reference_logits(model) if args.verify else []
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=output.parent, prefix=".songformer-") as directory:
            path = Path(directory) / "export.onnx"
            print("Exporting the two audio encoders and section classifier", flush=True)
            export_graph(model, dataset_id, path)
            del model
            graph = onnx.load(path, load_external_data=False)
            function_output, boundary_output = graph.graph.output
            function_shape = function_output.type.tensor_type.shape.dim
            function_shape[0].dim_value = 1
            function_shape[2].dim_value = config.num_classes
            boundary_output.type.tensor_type.shape.dim[0].dim_value = 1
            weights = pack_weights(graph, path, output.name)
            onnx.helper.set_model_props(graph, {
                "model_id": MODEL_ID, "revision": revision,
                "sample_rate": str(SAMPLE_RATE), "local_window_seconds": str(LOCAL_SAMPLES // SAMPLE_RATE),
                "min_window_samples": str(MIN_WINDOW_SAMPLES),
                "window_seconds": str(config.win_size), "hop_seconds": str(config.hop_size),
                "frame_rate": str(config.frame_rates), "dataset_id": str(dataset_id),
                "labels": json.dumps(labels), "local_maxima_filter_size": str(config.local_maxima_filter_size),
                "rule_post_processing": json.dumps(not config.no_rule_post_processing),
            })
            onnx.save(graph, path)
            onnx.checker.check_model(str(path))
            if examples:
                verify(path, examples, args.threads)
            if weights is not None:
                final_weights = output.with_name(weights.name)
                os.replace(weights, final_weights)
                print(f"Wrote {final_weights}", flush=True)
            os.replace(path, output)
    print(f"Wrote {output}", flush=True)


if __name__ == "__main__":
    main()
