# Offline tools

From the repository root, install the locked dependencies with
`uv sync --project tools --locked`. Python 3.11 is selected by `.python-version`.

```sh
uv run --project tools --extra xpu --locked python tools/track_beats.py song.flac
uv run --project tools python tools/mark_song_segments.py song.flac song.mid
uv run --project tools --extra xpu python tools/mark_song_segments.py song.flac --json
uv run --project tools --extra xpu --locked python tools/render_loudest_stems.py songs/song/song.flac
uv run --project tools python tools/extract_dance.py assets/animations/anime-dancing/anime-dancing.gif assets/animations/anime-dancer.json --source-bpm 120 --beat-targets-dir assets/animations/anime-dancing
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

Stem loudness analysis runs natively in Rust, using `rodio`, `rayon` and `biquad`.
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

`track_beats.py SONG` uses Beat This!'s `final0` model on the full, untrimmed audio.
Its upstream DBN postprocessor is configured for 105–215 BPM, with peak correction
disabled and quiet frames retained. This enforces a minimum of 105 BPM in the
beat grid instead of doubling tempo during playback. Round the maximum interval
down before configuring madmom to prevent nearest-frame rounding below the floor.
At 50 Hz, the longest allowed interval is 28 frames (0.56 seconds, about 107.1 BPM).
Neural inference follows
the CUDA → XPU → MPS → CPU dispatcher; DBN decoding uses CPU logits.

Output is `{"beats": [seconds, ...], "device": ...}` JSON, with progress on stderr.
At least two finite, increasing, nonnegative beats are required. Invalid audio,
invalid intervals and inference failures preserve the previous merged companion.
`--model PATH` uses local weights; the default checkpoint downloads into Torch's
checkpoint cache on first use. `beat-this==1.1.0` and a pinned upstream `madmom`
revision supporting Python 3.11/NumPy 2 are locked in the tools project.

Rust `process` reruns tracking even with cached stems/transcriptions. It writes
successive beat intervals as a standard MIDI tempo map at PPQ 1920 and converts
notes, controllers, time signatures, source markers and section starts through
that map without shifting their audio times. Native loudness comparisons follow
the same map. Detected beats align to quarter-note boundaries, with the opening tempo
accounting for the initial partial beat. Leading silence is preserved and the
final tempo extends through the tail, and rounding is corrected each beat to avoid drift. Playback uses the full
map for approaches, dancer phase and wipes, without Python, doubling or a manual
BPM control. Missing tempo/audio-only playback uses 120 BPM. Live-performance
recordings are supported; microphone streaming is outside this processing workflow.

Tests run without model downloads:
`tools/.venv/bin/python -m unittest discover -s tools -p 'test_track_beats.py'`.
