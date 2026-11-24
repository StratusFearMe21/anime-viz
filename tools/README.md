# Offline tools

From the repository root, install the authoring dependencies with
`uv sync --project tools --locked`. The project selects Python 3.11.

```sh
uv run --project tools --locked python tools/render_loudest_stems.py songs/song/song.flac
uv run --project tools --locked python tools/extract_dance.py assets/animations/anime-dancing/anime-dancing.gif assets/animations/anime-dancer.json --source-bpm 120 --beat-targets-dir assets/animations/anime-dancing
```

Dance extraction requires FFmpeg's `ffprobe` on `PATH`.

`oscili-process COMMAND` and `oscili-bevy process COMMAND` run the same full
pipeline and individual inference commands.
The exporters below prepare the models for ONNX Runtime.
[MIDI companions and required models](../README.md#midi-companions).

## CUDA export and parity

Each exporter writes a CUDA-friendly FP32 graph in `tools/checkpoints/` and
a same-named FP32 baseline in `tools/checkpoints/baseline-pre-cuda/`. With
`--output PATH`, it writes the baseline under `baseline-pre-cuda/` in the
chosen output's parent directory. Keep each SongFormer graph beside its own
`.data` file. Both graphs use the same weights, inputs, outputs, and metadata.
The CUDA-friendly graphs use batched Fourier matrix products or fused CQT
convolutions. The baseline graphs use standard ONNX STFT or DFT operators.
[Automatic provider fallback](../README.md#onnx-runtime-execution-providers).

`--verify` compares the two staged graphs on CPU and checks upstream PyTorch
parity. `--verify-cuda` runs the optimized graph on CUDA with TF32 disabled
and the staged baseline on CPU. `--verify-baseline DIR` also compares with a
previous ONNX graph of the same name in `DIR` on CPU. The exporter publishes
the pair after the requested checks pass.

Use an `onnxruntime-gpu` installation compatible with the CUDA and cuDNN on
your system. For the standalone uv exporters, install the GPU wheel into a
separate directory and expose it through `PYTHONPATH`. This keeps the original
exporter environment intact and makes Python import the GPU wheel first.
The following command verifies the newly exported pair.

```sh
uv pip install --python 3.12 --target /tmp/oscili-ort-gpu-312 --no-deps onnxruntime-gpu==1.32.0
PYTHONPATH=/tmp/oscili-ort-gpu-312 uv run --python 3.12 --script tools/export_beat_this_onnx.py \
  --verify-cuda
```

Use the same options with the model-specific commands below. Build the
GPU wheel overlay for the Python version selected by the exporter environment.
[ONNX Runtime CUDA requirements](https://onnxruntime.ai/docs/execution-providers/CUDA-ExecutionProvider.html)

Stem loudness analysis runs natively in Rust, using `rodio`, `rayon` and `biquad`.
`LOUDNESS_INTERVAL_BEATS` in `crates/oscili-process/src/process.rs` defaults to one quarter-note beat.
Only piano, guitar, other and bass participate; drums and vocals are excluded
from decoding, ranking, comparison duration and marker selection. All six stems
still undergo transcription and merging. It compares eligible stem K-weighted
mean-square energy over each beat interval, without gain normalization or decibel
conversion.
Each channel is filtered separately at its native sample rate, retaining filter
state across intervals. These beat-based scores do not use LUFS gating or
standard LUFS windows. Analysis adds a `loudest`
Marker to each selected stem on the first interval and whenever pair membership
changes. It reruns with cached transcriptions and needs no Python helper.

`render_loudest_stems.py SONG [MIDI]` mixes the existing stem audio according to
these markers, without rerunning analysis or transcription. MIDI defaults to the
song's same-basename companion. Stem files named
`<song>_(<stem>)_BS-Roformer-SW.{wav,flac,mp3,ogg,oga}` are read from the MIDI's
directory, or `--stems-dir PATH`. Only selected stems are required. Track names
map Piano, Electric Guitar (clean), Vocal Harmony, Lead 1 (square), and Synth
Bass 1 to piano, guitar, vocals, other, and bass. Drums stay silent; vocal
selections are supported for older MIDI. Reprocess to regenerate selections
without vocals.

Each simultaneous pair replaces the previous selection until the next pair or
the song's end. The complete MIDI tempo map/SMPTE clock controls switching,
rounded to audio samples without crossfades. The tool preserves leading silence,
song duration, sample rate and channel count, resampling stems and converting
mono/stereo when needed. Short stems are padded with silence. It holds the mix
and one decoded stem in memory and requires no model downloads.
Output defaults to `<song>.loudest.wav` beside the MIDI; `--output PATH.wav`
overrides it. Float32 WAV preserves stem gains and summed peaks above full scale
without normalization or integer clipping. Missing/invalid marker pairs fail
with an error; reprocess older MIDI without markers. Input song, MIDI and stem
files cannot be overwritten, and failed renders preserve any previous output.
See the root README for explicit-path examples. Test with
`uv run --project tools --locked python -m unittest discover -s tools -p 'test_render_loudest_stems.py'`.

Run the authoring tools' tests from the repository root.

```sh
uv run --project tools --locked python -m unittest discover -s tools -p 'test_*.py'
```

## Export Beat This! final0 to ONNX

From the repository root, run the exporter in its standalone CPU environment.
It uses the official `final0` weights from the Torch cache and downloads them
on first use. Pass `--checkpoint PATH` to use a local copy of `final0`.
[Upstream model documentation](https://github.com/CPJKU/beat_this#available-models).

```sh
uv run --python 3.12 --script tools/export_beat_this_onnx.py --verify
```

The single-file FP32 opset 17 export defaults to
`tools/checkpoints/beat-this-final0.onnx`. Use `--output` to select another path.
The exporter checks the graph before replacing the destination. `--verify`
compares both outputs with upstream PyTorch, including at the minimum input
length and on both sides of the first chunk boundary.

| Tensor | Type | Shape | Meaning |
| --- | --- | --- | --- |
| `waveform` | float32 | `[samples]` | Mono PCM at 22,050 Hz, at least 513 samples |
| `beat_logits` | float32 | `[frames]` | Beat logits at 50 frames per second |
| `downbeat_logits` | float32 | `[frames]` | Downbeat logits on the same frame grid |

The graph includes the upstream log-mel frontend, inference in windows of up
to 1,500 frames with six-frame borders, and `keep_first` overlap handling. Each
output has `1 + samples // 441` frames. Decode, downmix and resample audio before
inference. The Rust `beats` subcommand and `track_beats` function accept mono
or stereo audio, handle conversion to 22,050 Hz, and use a native DBN to decode
beat and downbeat times. Use `beats --logits` or `infer_beats` to access the
graph outputs. [Native inference and parity test](../README.md#track-beats-with-onnx-runtime).

## Export SongFormer to ONNX

From the repository root, use the locked `models` dependency group with ONNX
and ONNX Runtime added for the export. The converter runs on CPU and uses the
official Hugging Face `ASLP-lab/SongFormer` snapshot. `--revision` selects a different
checkpoint revision. Set `HF_HUB_OFFLINE=1` to use a cached snapshot and the
cached upstream MusicFM Conformer configuration.
[Hugging Face model](https://huggingface.co/ASLP-lab/SongFormer).

```sh
uv run --project tools --locked --group models --with onnx --with onnxruntime \
  python tools/export_songformer_onnx.py --verify
```

`--output` defaults to `tools/checkpoints/songformer.onnx`. Keep the generated
`.data` file next to the graph when copying or deploying it. The exporter checks
the graph before replacing the destination. `--verify` compares logits in CPU
ONNX Runtime with the original Hugging Face PyTorch model at the minimum input
size, on a short waveform, and on one crossing the 30-second chunk boundary.

The FP32 opset 17 graph includes the mel frontend, MuQ, MusicFM and the
SongFormer section classifier. It encodes the full input window and its
30-second local pieces, then combines their embeddings as in upstream inference.

| Tensor | Type | Shape | Meaning |
| --- | --- | --- | --- |
| `waveform` | float32 | `[1, samples]` | Mono PCM at 24,000 Hz, 2,160 samples through 420 seconds |
| `function_logits` | float32 | `[1, frames, 128]` | Section class logits. The upstream dataset mask sets unused classes to `-inf`. |
| `boundary_logits` | float32 | `[1, frames]` | Section boundary logits at approximately 8.333 frames per second |

Read the class IDs, window and hop durations, and frame rate from the ONNX
metadata. Decode and resample audio before inference. For songs over 420 seconds,
run successive windows and place the logits on the song's timeline using
`int(window_start_seconds * frame_rate)`. Where frames overlap, average the
function logits and keep the latest boundary logits. Apply upstream boundary
peak picking, section label averaging and edge rules to the assembled logits to
obtain timed section labels. [Native SongFormer usage](../README.md#analyze-song-sections-with-onnx-runtime).

## Export BS-Roformer-SW to ONNX

The converter uses a standalone CPU environment managed by uv. Provide the
local `BS-Roformer-SW.ckpt` and its matching `BS-Roformer-SW.yaml` from
python-audio-separator.

```sh
uv run --python 3.12 --script tools/export_bs_roformer_onnx.py \
  /tmp/audio-separator-models/BS-Roformer-SW.ckpt --verify
```

By default, the converter reads `BS-Roformer-SW.yaml` beside the checkpoint and
writes `tools/checkpoints/BS-Roformer-SW.onnx`. Override the paths with `--config`
and `--output`. The converter checks the ONNX graph before replacing the
destination. Add `--verify` to compare all six outputs on a deterministic
waveform in ONNX Runtime and PyTorch.

The single-file FP32 opset 17 model includes the Fourier transforms and takes
one fixed-length, 44.1 kHz stereo waveform per call.

| Tensor | Shape | Contents |
| --- | --- | --- |
| `waveform` | `[1, 2, samples]` | Float32 PCM with nominal range −1 to 1, left and right channels |
| `stems` | `[1, 6, 2, samples]` | Float32 PCM in bass, drums, other, vocals, guitar, piano order |

The default `samples` is 409,600, calculated from the YAML as
`model.stft_hop_length * (inference.dim_t - 1)`. Use `--chunk-samples` to export
a different fixed length in multiples of 512, greater than 1,024. The file's
metadata records `sample_rate`, `chunk_samples` and `stem_names`. For full-song
separation, the caller resamples, pads, and passes overlapping chunks, then
blends the outputs and trims to the original length.

## Export Tsumugi to ONNX

Initialize the `tools/tsumugi` submodule, then run the exporter from the
repository root. uv adds ONNX and ONNX Runtime to the locked Tsumugi environment
for the command.

```sh
uv run --project tools/tsumugi --locked --with onnx==1.23.2 --with onnxruntime==1.32.0 \
  python tools/export_tsumugi_onnx.py \
    --type guitar_v1_5 --type vocal_harmony_v1_5 --type other_v1_5 --type bass_v2 --verify
```

Repeat `--type` to export several upstream V1 variants in one run. Without a
`--type` argument, the exporter selects `default`. The exporter uses cached
weights in `tools/tsumugi/checkpoints` and downloads missing official weights
from Hugging Face. Transcription-only files default to
`tools/checkpoints/tsumugi-<type>.onnx`. For a single variant, `--checkpoint`
selects a local V1 checkpoint and `--output` selects another destination.
The exporter checks the graph before publishing it. `--verify` also compares
ONNX Runtime CPU results against upstream PyTorch for a full window, a padded
window with forced start frames, and an empty window.

The single-file FP32 opset 17 graph includes the harmonic CQT frontend, neural
backbone, Semi-CRF Viterbi decoding, and boundary and instrument prediction.
The window length defaults to the checkpoint's training window. For `default`,
`bass`, and `guitar` this is 176,400 samples at 22,050 Hz (8 seconds), with a
512-sample hop. `--chunk-samples` selects a different fixed length.

| Tensor | Type | Shape | Contents |
| --- | --- | --- | --- |
| `waveform` | Float32 | `[1, 2, chunk_samples]` | Stereo PCM in the nominal range −1 to 1. Duplicate mono and zero-pad a short window |
| `valid_audio_samples` | Int64 | Scalar | Sample count before padding. Pass `chunk_samples` for a full window |
| `start_frames` | Int64 | `[pitch_count * pitch_slots]` | First frame to decode for each pitch and slot. Pass zeros for an independent window |
| `intervals` | Int64 | `[notes, 4]` | MIDI pitch, zero-based slot, start frame, inclusive end frame |
| `boundary_flags` | Bool | `[notes, 2]` | Whether the onset and offset occur in this window |
| `timing_offsets` | Float32 | `[notes, 2]` | Start and end refinements in the range 0–1 frames |
| `instrument_logits` | Float32 | `[notes, instrument_classes]` | One score per instrument class, in metadata order |

`start_frames` and output rows use ascending pitch and slot order, with notes
in each slot ordered by start frame. All outputs share a dynamic note count,
which can be zero. The metadata includes the sample rate, chunk size, frame
hop, pitch range, slots, and a JSON array of instrument classes in logit order.
To compute a window-relative boundary time in seconds, add its refinement to
its frame and multiply by `hop_samples / sample_rate`. The caller decodes and
resamples audio, stitches overlapping windows, selects instruments, and writes
MIDI.
The native library and CLI handle whole-track inference with
[`oscili-process transcribe-tsumugi`](../README.md#transcribe-with-tsumugi-and-onnx-runtime).

### Return velocities with note intervals

First [export the velocity graph](#export-tsumugi-velocity-prediction-to-onnx).
Pass that file to `--velocity-model` when exporting a transcription variant.
The combined baseline uses the paired velocity baseline when available.
For a standalone velocity input, both graphs embed the supplied file.

```sh
uv run --project tools/tsumugi --locked --with onnx==1.23.2 --with onnxruntime==1.32.0 \
  python tools/export_tsumugi_onnx.py --type guitar \
    --velocity-model tools/checkpoints/tsumugi-velocity.onnx --stem guitar --verify
```

This writes `tools/checkpoints/tsumugi-guitar-with-velocity-guitar.onnx` by
default. `--stem guitar` embeds class ID `2` and records the class name and ID
in the model metadata. `--stem` accepts `bass`, `drums`, `guitar`, `other`,
`piano`, `vocals`, and `unknown`. Omit `--stem` to expose `stem_class_id` as a
scalar `Int64` input and use the default filename `tsumugi-guitar-with-velocity.onnx`.
The combined graph adds an `Int64[notes]` `velocities` output.
Each velocity is in the range 1–127 and follows the corresponding `intervals`
row. Pass an isolated stereo stem. The graph turns refined frame positions into
seconds, selects the highest-scoring instrument's MIDI program and percussion
flag, and passes those queries and the same audio to the velocity graph. The
velocity pass uses valid audio samples and retains enough zero padding for its
minimum input length. The two graphs must use the same sample rate and ONNX opset.
`--verify` also checks that the combined graph returns the same velocities as
the standalone graph given those queries.

These velocities describe window-local intervals, including continuations. For
whole-song transcription with the combined graph, pass an export with `--stem`
to [`oscili-process transcribe-tsumugi`](../README.md#transcribe-with-tsumugi-and-onnx-runtime).
It keeps the onset interval's velocity when stitching a note. The upstream
two-pass workflow predicts velocity on finalized notes in nonoverlapping
eight-second windows, so the different context can change velocity values.

## Export Tsumugi velocity prediction to ONNX

Initialize the pinned `tools/tsumugi` submodule and run from the repository root.

```sh
uv run --project tools/tsumugi --locked --with onnx==1.23.2 --with onnxruntime==1.32.0 \
  python tools/export_tsumugi_velocity_onnx.py --verify
```

The exporter uses `tools/tsumugi/checkpoints/best_velocity_model.pth` and
downloads the official weights from Hugging Face if missing. `--checkpoint`
accepts a local velocity checkpoint and `--output` changes the default
`tools/checkpoints/tsumugi-velocity.onnx` destination. The exporter checks the
graph before publishing it. `--verify` compares logits, expected velocities,
and rounded MIDI velocities against upstream PyTorch in CPU ONNX Runtime.

The single-file FP32 opset 17 graph includes the harmonic CQT, acoustic
backbone, local energy features, and note-conditioned velocity head for one
isolated stem. The sample and note axes are dynamic. Use Tsumugi's 8-second
windowing, giving each window only notes whose onsets fall inside it. For short
final windows, pass the available samples. The official checkpoint requires at
least 16,385 samples for the CQT reflection padding. The graph records this
minimum, sample rate, frame hop, and class IDs in its metadata.

| Tensor | Type | Shape | Contents |
| --- | --- | --- | --- |
| `waveform` | Float32 | `[2, samples]` | Stereo PCM at 22,050 Hz for the official checkpoint. Duplicate mono |
| `note_start_seconds` | Float32 | `[notes]` | Onset time relative to the window start |
| `note_end_seconds` | Float32 | `[notes]` | End time relative to the window start. May extend beyond the window |
| `note_pitch` | Int64 | `[notes]` | MIDI pitch in the range 0–127 |
| `note_program` | Int64 | `[notes]` | Zero-based General MIDI program |
| `note_is_drum` | Int64 | `[notes]` | 1 for percussion, 0 for melodic notes |
| `stem_class_id` | Int64 | Scalar | 0 bass, 1 drums, 2 guitar, 3 other, 4 piano, 5 vocals, 6 unknown |
| `velocity_logits` | Float32 | `[notes, 127]` | Logit for each velocity from 1 through 127 |
| `velocity_expected` | Float32 | `[notes]` | Mean of the predicted velocity distribution |
| `velocities` | Int64 | `[notes]` | Expected velocities rounded to nearest with ties to even and clipped to 1–127 |

Output rows follow the input note order. The caller reads and resamples audio,
assembles the note queries, and writes velocities back to MIDI.

## Export Transkun to ONNX

Run the exporter from the repository root in its standalone uv CPU environment.

```sh
uv run --python 3.12 --script tools/export_transkun_onnx.py \
  --output tools/checkpoints/transkun-2.0.onnx --verify
```

The exporter uses the Transkun 2.0.1 package's bundled `2.0.pt` weights and
`2.0.conf` configuration. To use another V2 checkpoint, pass its `.pt` path
and select its matching `.conf` with `--config`. The exporter defaults to
`tools/checkpoints/transkun-2.0.onnx`, the path used by the piano stage.
The exporter checks the graph
before replacing the destination. `--verify` compares intervals, velocities,
and boundary flags exactly against PyTorch and allows 0.005 frames of timing
error for differences in floating-point evaluation (about 0.12 ms at 44.1 kHz).

The single-file FP32 opset 17 graph includes waveform framing, log-mel features,
the transformer, backward Semi-CRF Viterbi decoding, and the two event attribute
heads. It takes one fixed-length chunk per call. The bundled config uses
705,600 samples at 44,100 Hz (16 seconds), with a 1,024-sample frame hop. Use
`--chunk-samples` to set a different length of at least one frame hop.

| Tensor | Type | Shape | Contents |
| --- | --- | --- | --- |
| `waveform` | Float32 | `[channels, samples]` | Mono or stereo PCM in the nominal range −1 to 1 |
| `start_frames` | Int64 | `[90]` | First frame to decode per event type, from `0` through `frame_count - 1`. Pass all zeros for an independent chunk |
| `intervals` | Int64 | `[events, 3]` | MIDI pitch or pedal ID, start frame, end frame |
| `velocities` | Int64 | `[events]` | Most likely velocity in the range 0–127 |
| `timing_offsets` | Float32 | `[events, 2]` | Start and end refinements in fractional frames, each in the range −0.5 to 0.5 |
| `boundary_flags` | Bool | `[events, 2]` | Whether the event has an onset and an offset in the chunk |

The `pitch_order` metadata gives the order of `start_frames` and the grouping
of output rows. The order is `-64` (sustain), `-67` (soft pedal), then MIDI
pitches 21–108. Each group is ordered by start frame. All four outputs have
the same event count, which can be zero. To compute a local time in seconds,
add the endpoint's timing offset to its frame and multiply by
`hop_samples / sample_rate`. The file also records `chunk_samples`, `frame_count`,
`window_samples`, `boundary_frame`, and `segment_hop_seconds`.
As in Transkun's song-level inference, `boundary_frame` is the chunk length
divided by the hop and rounded to the nearest frame. The offset flag is
predicted for events that end at or beyond that boundary.

The caller handles audio file decoding, resampling, song-level padding and
chunk stitching, and MIDI writing. To reproduce Transkun's whole-song behavior,
use the overlapping windows and boundary handling from its
[`transcribe` implementation](https://github.com/Yujia-Yan/Transkun/blob/main/transkun/ModelTransformer.py).
The native CLI handles this workflow with `oscili-process transcribe`.
[Native transcription usage](../README.md#transcribe-piano-with-onnx-runtime)

## Export MDX23C DrumSep to ONNX

Run the exporter from the repository root in its standalone uv CPU environment.

```sh
uv run --python 3.12 --script tools/export_mdx23c_onnx.py --verify
```

The exporter uses the ADTOF Plus cache for `drumsep_5stems_mdx23c_jarredou.ckpt`
and `config_mdx23c_drumsep2025.yaml`, fetching them from the upstream mirror
if needed. You can also pass a local checkpoint and select its matching YAML
with `--config`. The exporter checks the single-file FP32 opset 17 graph before
publishing it to `tools/checkpoints/mdx23c-drumsep.onnx`. Use `--output` to
select another path. `--verify` compares every stem waveform with upstream
PyTorch in ONNX Runtime. [Upstream model files](https://huggingface.co/xavriley/source_separation_mirror/tree/main)

| Tensor | Type | Shape | Contents |
| --- | --- | --- | --- |
| `waveform` | Float32 | `[1, 2, samples]` | One stereo drum-kit chunk at 44,100 Hz |
| `stems` | Float32 | `[1, 5, 2, samples]` | Stereo kick, snare, toms, hi-hat, and cymbals waveforms |

The standard chunk has 523,776 samples per channel. The graph includes the
centered, reflect-padded Hann STFT, the TFC-TDF network and the inverse STFT.
Metadata records `sample_rate`, `chunk_samples`, the YAML `stem_names`
(`kick`, `snare`, `toms`, `hh`, `cymbals`), and `num_overlap` (4 by
default). The caller decodes and resamples audio, pads and blends overlapping
chunks, and assembles whole-track stems. [Upstream chunking and overlap](https://github.com/xavriley/mdx23c-drum-separation/blob/80ae44e3d2c091e7413512bfb2a2ec7c989a095c/mdx23c/inference.py).

## Export ADTOF Plus to ONNX

Run the exporter from the repository root in its standalone uv CPU environment.

```sh
uv run --python 3.12 --script tools/export_adtof_onnx.py --verify
```

The exporter uses the bundled Frame_RNN weights from the pinned ADTOF PyTorch
package. It checks the single-file FP32 opset 17 graph before publishing it to
`tools/checkpoints/adtof-plus.onnx`. Use `--output` to select another path.
`--verify` compares activations and peak-picked onsets with upstream PyTorch
in ONNX Runtime on several input lengths, including silence.

| Tensor | Type | Shape | Contents |
| --- | --- | --- | --- |
| `waveform` | Float32 | `[samples]` | One nonempty mono drum stem at 44,100 Hz, in the nominal PCM range −1 to 1 |
| `activations` | Float32 | `[frames, 5]` | Onset probabilities in kick, snare, toms, hi-hat, and cymbals order |

The graph applies the centered, zero-padded 2,048-sample Hann STFT and log-frequency
filterbank before Frame_RNN. There are `1 + floor(samples / 441)` output frames,
and frame `i` is centered at `i / 100` seconds. The `pitch_order` metadata stores
the column order `[35, 38, 47, 42, 49]`, and `peak_thresholds` stores the matching
upstream thresholds `[0.22, 0.24, 0.32, 0.22, 0.30]`.

Run inference on each full stem to preserve the bidirectional network's context.
The caller handles file decoding, resampling, kit and stem separation, onset
peak picking, Essentia-style equal-loudness analysis for velocities and
hi-hat and cymbal classification, and MIDI assembly. See [ADTOF Plus](https://github.com/xavriley/adtof_plus_drum_transcription)
and [ADTOF PyTorch's peak picker](https://github.com/xavriley/ADTOF-pytorch/blob/85c192e78f716ea0b111cc8a5ee4a8f6a3a4f8a9/src/adtof_pytorch/post_processing.py).
Run both exports together with [`oscili-process transcribe-drums`](../README.md#transcribe-drums-with-onnx-runtime).
