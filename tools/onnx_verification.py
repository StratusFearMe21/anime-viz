"""Run exporter parity checks with an optional previous ONNX graph."""

from pathlib import Path


class Verification:
    def __init__(self, args):
        self.enabled = args.verify or args.verify_cuda or args.verify_baseline is not None
        self.cuda = args.verify_cuda
        self.baseline_dir = args.verify_baseline

    def session(self, staged, baseline, threads, *, rtol=0, atol=0, tolerances=None):
        baselines = [("baseline export", open_session(baseline, threads))]
        if self.baseline_dir is not None:
            path = self.baseline_dir / staged.name
            if not path.is_file():
                raise ValueError(f"previous ONNX graph does not exist: {path}")
            baselines.append(("previous ONNX graph", open_session(path, threads)))
        candidate = open_session(staged, threads, cuda=self.cuda)
        return ParitySession(candidate, baselines, rtol, atol, tolerances or {})


def add_verification_arguments(parser):
    parser.add_argument("--verify", action="store_true", help="Compare both exports and check upstream PyTorch parity")
    parser.add_argument("--verify-cuda", action="store_true", help="Verify using ONNX Runtime CUDA with TF32 disabled")
    parser.add_argument(
        "--verify-baseline", type=Path, metavar="DIR",
        help="Also compare against the same-named previous ONNX graph in DIR using ONNX Runtime CPU",
    )


def open_session(path, threads, *, cuda=False):
    import onnxruntime as ort

    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    providers = ["CPUExecutionProvider"]
    if cuda:
        if "CUDAExecutionProvider" not in ort.get_available_providers():
            raise RuntimeError("CUDA verification requires onnxruntime-gpu with CUDAExecutionProvider")
        providers.insert(0, ("CUDAExecutionProvider", {
            "use_tf32": "0",
            "arena_extend_strategy": "kSameAsRequested",
            "cudnn_conv_algo_search": "HEURISTIC",
        }))
    session = ort.InferenceSession(str(path), sess_options=options, providers=providers)
    if cuda and session.get_providers()[0] != "CUDAExecutionProvider":
        raise RuntimeError("ONNX Runtime could not initialize CUDAExecutionProvider")
    # Individual shape/control operations can still be assigned to the CPU.
    session.disable_fallback()
    return session


class ParitySession:
    def __init__(self, candidate, baselines, rtol, atol, tolerances):
        self.candidate = candidate
        self.baselines = baselines
        self.default_tolerance = (rtol, atol)
        self.tolerances = tolerances
        for label, baseline in baselines:
            for get_tensors in ("get_inputs", "get_outputs"):
                before = self.tensor_contract(getattr(baseline, get_tensors)())
                after = self.tensor_contract(getattr(candidate, get_tensors)())
                if before != after:
                    raise ValueError(f"{label} has different {get_tensors.removeprefix('get_')}")
            if baseline.get_modelmeta().custom_metadata_map != candidate.get_modelmeta().custom_metadata_map:
                raise ValueError(f"{label} has different metadata")

    @staticmethod
    def tensor_contract(tensors):
        # Symbolic dimension names can change without altering the shape.
        return [
            (tensor.name, tensor.type, tuple(dim if isinstance(dim, int) else None for dim in tensor.shape))
            for tensor in tensors
        ]

    def run(self, names, inputs, case):
        import numpy as np

        names = names or [output.name for output in self.candidate.get_outputs()]
        actual = self.candidate.run(list(names), inputs)
        for label, baseline in self.baselines:
            expected = baseline.run(list(names), inputs)
            for name, result, target in zip(names, actual, expected, strict=True):
                error = f"{case}: {name} vs. {label}"
                if np.issubdtype(result.dtype, np.floating):
                    rtol, atol = self.tolerances.get(name, self.default_tolerance)
                    np.testing.assert_allclose(
                        result, target, rtol=rtol, atol=atol, equal_nan=False, err_msg=error,
                    )
                else:
                    np.testing.assert_array_equal(result, target, err_msg=error)
            print(f"Verified {case} against the {label}.", flush=True)
        return actual
