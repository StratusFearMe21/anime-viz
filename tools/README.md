# Offline tools

From the repository root, install the locked dependencies with
`uv sync --project tools --locked`. Python 3.11 is selected by `.python-version`.

```sh
uv run --project tools --extra xpu --locked python tools/estimate_bpm.py song.flac
uv run --project tools python tools/mark_song_segments.py song.flac song.mid
uv run --project tools --extra xpu python tools/mark_song_segments.py song.flac --json
uv run --project tools --extra xpu --locked python tools/render_loudest_stems.py songs/song/song.flac
uv run --project tools python tools/extract_dance.py anime-dancing.mp4 assets/animations/anime-dancing.json --source-bpm 120
uv run --project tools python -m unittest discover -s tools -p 'test_mark_song_segments.py'
```

SongFormer downloads model code and weights on first use. Dance extraction also
requires FFmpeg's `ffprobe` on `PATH`. See the root README for options and details.

For Intel GPU inference, install the Intel GPU driver, then use the XPU extra:

```sh
uv sync --project tools --extra xpu --locked
uv run --project tools --extra xpu python tools/mark_song_segments.py song.flac song.mid --device xpu
```

Retain `--extra xpu` on later uv commands to keep the XPU builds installed.
Auto device selection tries CUDA, then XPU, MPS, and CPU. Only SongFormer
requires strictly more than 8 GiB of free CUDA VRAM; all other models attempt
available CUDA without a memory threshold, retaining fallback on runtime failure.

`--json` takes only the audio path and emits an array of `start`/`end`/`label`
objects to stdout, with diagnostics on stderr. It does not open a MIDI file.
The Rust `process` command uses this output to add section markers during merging.

The `tsumugi` submodule is a separate uv project. `process` syncs it with
`uv sync --locked`, then runs its specialized guitar, vocals, other and bass
models. `predict_stem_velocity.py` runs in that environment and pairs each MIDI
with its stem audio explicitly for velocity prediction. Piano and drum velocities
are preserved by passing their original transcriptions straight to the merge.
The Rust merge produces one instrument track for each stem, with separate tempo
and SongFormer metadata tracks. Guitar uses Electric Guitar (clean), vocals use
a Vocal Harmony track with Choir Aahs, bass uses Synth Bass 1, and other uses
Lead 1 (square), each on one melodic channel. Piano and drums also consolidate
into one track each while retaining their source instrument settings. All note
timing, pitches and velocities are preserved, and `loudest` markers share each
stem's single instrument track.
Tsumugi model weights are downloaded into its ignored `checkpoints/` directory.

Stem loudness analysis runs natively in Rust, using `symphonium`, `rayon` and `biquad`.
`LOUDNESS_INTERVAL_BEATS` in `src/process.rs` defaults to one quarter-note beat.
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
`uv run --project tools --extra xpu --locked python -m unittest discover -s tools -p 'test_render_loudest_stems.py'`.

Run all Python tests with:

```sh
uv run --project tools --extra xpu python -m unittest discover -s tools -p 'test_*.py'
```

After building the app, enable native pipeline tests with deterministic model
subprocesses by adding `OSCILI_PROCESS_BINARY="$PWD/target/debug/oscili-bevy"`
to the test command. These tests use temporary files and do not download models.

`estimate_bpm.py SONG` uses Essentia `TempoCNN` with the official
`deeptemp-k16-3` graph, majority aggregation, mono audio at 11,025 Hz, and the
final partial patch repeated. Leading silence below −80 dBFS is trimmed from the
analysis buffer. It emits `{"bpm": ..., "confidence": ..., "device": ...}` JSON,
with diagnostics on stderr. Confidence is the mean local prediction probability.
Invalid/silent audio, missing predictions, and model/download errors fail processing.

The 1.3 MB graph downloads on first use into ignored `tools/checkpoints/tempocnn/`.
Its pinned SHA-256 is verified before atomically replacing the cache. Supply
`--model PATH` for a local graph. The locked `essentia-tensorflow` wheel supplies
TensorFlow 2.5; compatible CUDA 11/cuDNN 8 wheels are included on Linux x86-64.

Device defaults to `auto`, preferring CUDA. The script probes Essentia's actual
TensorFlow runtime and exposes the NVIDIA wheel libraries before importing it.
`--device cuda` requires CUDA; `--device cpu` explicitly disables GPUs. Otherwise
`CUDA_VISIBLE_DEVICES` is preserved. CPU fallback works without an NVIDIA GPU;
SongFormer's XPU environment does not determine this choice.

The Rust `process` command reruns BPM estimation even with cached transcriptions
and embeds the BPM as a standard Tempo meta event during merging. The shared
high-resolution clock uses that tempo; notes and markers keep their original
seconds. Analysis failures preserve the previous merged companion. Playback uses
the first explicit MIDI tempo, doubled once for visuals when at or below 100 BPM
(including 100 → 200 BPM), without invoking Python. Missing tempo uses 120 BPM.
Manual visual BPM entries are used directly without doubling. These visual tempo
choices leave the MIDI file and note/marker timestamps unchanged.
