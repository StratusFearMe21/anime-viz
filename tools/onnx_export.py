"""Stage and publish a CUDA and pre-CUDA ONNX pair."""

from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory


def baseline_path(output):
    return output.parent / "baseline-pre-cuda" / output.name


def export_pair(output, export, verify=None, *, protected=()):
    from onnx_fourier import baseline_stft_symbolic

    baseline = baseline_path(output)
    if output.resolve() == baseline.resolve():
        raise ValueError("the CUDA and baseline graphs need distinct destinations")
    for destination in (output, baseline):
        if destination.exists() and not destination.is_file():
            raise ValueError(f"ONNX destination is not a file: {destination}")
        for source in protected:
            if destination.resolve() == source.resolve() or (
                destination.exists() and source.exists() and destination.samefile(source)
            ):
                raise ValueError(f"output would overwrite an input file: {source}")

    output.parent.mkdir(parents=True, exist_ok=True)
    baseline.parent.mkdir(parents=True, exist_ok=True)
    prefix = f".{output.stem}-"
    with (
        TemporaryDirectory(dir=output.parent, prefix=prefix) as cuda_directory,
        TemporaryDirectory(dir=baseline.parent, prefix=prefix) as baseline_directory,
    ):
        optimized_graph = Path(cuda_directory) / output.name
        baseline_graph = Path(baseline_directory) / baseline.name
        pairs = ((baseline_graph, baseline, False), (optimized_graph, output, True))
        sidecars = []
        for staged, destination, optimized in pairs:
            with nullcontext() if optimized else baseline_stft_symbolic():
                weights = export(staged, optimized)
            if weights is not None:
                sidecars.append((weights, destination.with_name(weights.name)))
        if verify is not None:
            verify(optimized_graph, baseline_graph)
        # A graph is visible only once its external data is in place.
        for staged, destination in sidecars:
            staged.replace(destination)
        for staged, destination, _ in pairs:
            staged.replace(destination)
            print(f"Saved {destination}", flush=True)
