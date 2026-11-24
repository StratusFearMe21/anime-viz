"""FP32 Fourier transforms for CUDA-friendly and baseline ONNX exports."""

import math
from contextlib import contextmanager

import torch
from torch import nn


class FourierTransform(nn.Module):
    """Factor an N-point DFT into two stages of small batched matrix products."""

    def __init__(self, size, *, inverse=False):
        super().__init__()
        self.size = size
        # Minimize the size of the two dense Fourier matrices.
        self.radix = math.isqrt(size)
        while size % self.radix:
            self.radix -= 1
        self.columns = size // self.radix
        sign = 1 if inverse else -1
        for name, rows, bins, period in (
            ("first", self.columns, self.columns, self.columns),
            ("second", self.radix, self.radix, self.radix),
            ("twiddle", self.radix, self.columns, size),
        ):
            row = torch.arange(rows, dtype=torch.float64)
            bin_index = torch.arange(bins, dtype=torch.float64)
            phase = sign * (2 * math.pi / period) * row[:, None] * bin_index
            self.register_buffer(f"{name}_real", phase.cos().float())
            self.register_buffer(f"{name}_imag", phase.sin().float())

    def _preprocess(self, samples):
        # Decimate the input into radix subsequences. The last axis holds a
        # subsequence for the first batched matrix product.
        return samples.reshape(-1, self.columns, self.radix).transpose(1, 2)

    def _combine(self, real, imag):
        return (
            (real * self.twiddle_real - imag * self.twiddle_imag).transpose(1, 2),
            (real * self.twiddle_imag + imag * self.twiddle_real).transpose(1, 2),
        )

    def forward(self, samples):
        """One-sided transform of real frames, with real/imaginary pairs."""
        subsequences = self._preprocess(samples)
        real, imag = self._combine(subsequences @ self.first_real, subsequences @ self.first_imag)
        # Only the output rows needed for the nonnegative frequencies.
        bins = self.size // 2 + 1
        rows = (bins + self.columns - 1) // self.columns
        second_real = self.second_real[:, :rows]
        second_imag = self.second_imag[:, :rows]
        real_out = real @ second_real - imag @ second_imag
        imag_out = real @ second_imag + imag @ second_real
        return torch.stack((
            real_out.transpose(1, 2).flatten(1)[:, :bins],
            imag_out.transpose(1, 2).flatten(1)[:, :bins],
        ), dim=-1).reshape(list(samples.shape[:-1]) + [bins, 2])

    def inverse_real(self, spectrum):
        """Transform a full complex spectrum and return its real component."""
        real = self._preprocess(spectrum[..., 0])
        imag = self._preprocess(spectrum[..., 1])
        first_real = real @ self.first_real - imag @ self.first_imag
        first_imag = real @ self.first_imag + imag @ self.first_real
        real, imag = self._combine(first_real, first_imag)
        samples = real @ self.second_real - imag @ self.second_imag
        return samples.transpose(1, 2).reshape(spectrum.shape[:-1]) / self.size


class WindowedFourierTransform(nn.Module):
    """Frame already-padded PCM and return [batch, frames, bins, 2]."""

    def __init__(self, window, hop):
        super().__init__()
        self.hop = hop
        self.fft = FourierTransform(window.numel())
        self.register_buffer("window", window)
        self.register_buffer("sample_indices", torch.arange(window.numel()))

    def forward(self, waveform):
        frames = (waveform.shape[-1] - self.fft.size) // self.hop + 1
        starts = torch.arange(frames, device=waveform.device) * self.hop
        indices = starts[:, None] + self.sample_indices
        return self.fft(waveform[:, indices] * self.window)


@contextmanager
def baseline_stft_symbolic():
    """Lower scripted real STFT calls to a rank-three opset 17 signal."""
    from torch.onnx.symbolic_helper import parse_args

    @parse_args("v", "i", "i", "i", "v", "b", "b", "b", "b")
    def stft(graph, waveform, size, hop, win_size, window, normalized, onesided, complex_output, align):
        if win_size != size or normalized or not onesided or complex_output or align is not None:
            raise ValueError("expected a full, unnormalized, one-sided window")
        # The TorchScript exporter supplies rank-two signals by default.
        # ONNX STFT expects [batch, samples, real_or_complex].
        axis = graph.op("Constant", value_t=torch.tensor([-1]))
        signal = graph.op("Unsqueeze", waveform, axis)
        step = graph.op("Constant", value_t=torch.tensor(hop))
        length = graph.op("Constant", value_t=torch.tensor(size))
        spectrum = graph.op("STFT", signal, step, window, length, onesided_i=1)
        return graph.op("Transpose", spectrum, perm_i=[0, 2, 1, 3]).setType(
            waveform.type().with_sizes([None, size // 2 + 1, None, 2])
        )

    torch.onnx.register_custom_op_symbolic("aten::stft", stft, 17)
    try:
        yield
    finally:
        torch.onnx.unregister_custom_op_symbolic("aten::stft", 17)


class BaselineWindowedFourierTransform(nn.Module):
    """Export the pre-CUDA STFT operator with the same frame layout."""

    def __init__(self, window, hop):
        super().__init__()
        self.size = window.numel()
        self.hop = hop
        self.register_buffer("window", window)

    def forward(self, waveform):
        return torch.stft(
            waveform, self.size, self.hop, self.size, self.window,
            center=False, onesided=True, return_complex=False,
        ).transpose(1, 2)


class RealDFT(torch.autograd.Function):
    @staticmethod
    def forward(ctx, signal):
        return torch.view_as_real(torch.fft.rfft(signal.squeeze(-1)))

    @staticmethod
    def symbolic(graph, signal):
        return graph.op("DFT", signal, axis_i=-2, onesided_i=1)


class InverseDFT(torch.autograd.Function):
    @staticmethod
    def forward(ctx, spectrum):
        values = torch.view_as_complex(spectrum.contiguous())
        return torch.view_as_real(torch.fft.ifft(values))

    @staticmethod
    def symbolic(graph, spectrum):
        return graph.op("DFT", spectrum, axis_i=-2, inverse_i=1).setType(spectrum.type())


class BaselineFourierTransform(nn.Module):
    def forward(self, samples):
        return RealDFT.apply(samples.unsqueeze(-1))

    def inverse_real(self, spectrum):
        return InverseDFT.apply(spectrum)[..., 0]


def windowed_fourier(window, hop, optimized):
    transform = WindowedFourierTransform if optimized else BaselineWindowedFourierTransform
    return transform(window, hop)


def fourier(size, optimized, *, inverse=False):
    return FourierTransform(size, inverse=inverse) if optimized else BaselineFourierTransform()
