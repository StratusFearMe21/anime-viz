# Oscili Bevy

A Bevy music visualizer for desktop and browser with MIDI-synchronized geometry
and an animated outline dancer.

The root Cargo package provides the `oscili-bevy` application. It plays audio
with its MIDI companion. The default `processing` feature adds the ONNX Runtime
pipeline from the standalone `oscili-process` package. Playback, export and
processing share MIDI support through `oscili-media`, which also provides
offline PCM resampling for export and processing.

## Prerequisites

- [rustup](https://rustup.rs/) and nightly Rust. Install the toolchain with `rustup toolchain install nightly --profile minimal --component rustfmt --component clippy`.
- On macOS, Xcode or its command line tools (`xcode-select --install`). The default Apple linker is sufficient.
- An editor with rust-analyzer support is recommended.

`rust-toolchain.toml` selects nightly Rust and includes rustfmt and Clippy.

Bevy's `debug` and `dynamic_linking` features are opt-in and disabled in
`Cargo.toml`. The development commands below enable them explicitly with
`--features "bevy/dynamic_linking bevy/debug"`. Use the explicit nightly commands
with `RUSTFLAGS="-Z threads=22"` to override the older 16-thread rustflags in
`.cargo/config.toml`.

Processing songs requires locally exported ONNX models. Initialize the pinned
Tsumugi submodule when preparing the Tsumugi exports.

```sh
GIT_LFS_SKIP_SMUDGE=1 git submodule update --init --recursive tools/tsumugi
```

See [MIDI companions](#midi-companions) for the required models.

## YouTube import API

Start the API from the workspace root with `yt-dlp` and its audio
post-processing tools (FFmpeg and FFprobe) on `PATH`. The API decodes the
resulting Opus directly in `oscili-process`. Put the
[processing models](#midi-companions) in `tools/checkpoints`, or set
`--models-dir` or `OSCILI_MODELS_DIR` to use another directory.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-web
```

Send one YouTube video URL as JSON to `POST /songs/youtube`.

```sh
curl -N http://localhost:3000/songs/youtube \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://www.youtube.com/watch?v=VIDEO_ID"}'
```

Replace `VIDEO_ID` with the video's ID. The response is an SSE stream with
JSON data in each event.

- `progress` reports the `download`, `postprocess`, and `process` stages.
  Download updates include `percent` when available. Processing updates include
  `task_id`, `task`, `completed`, `total` (null for indeterminate work), and
  `status` (`started`, `running`, or `finished`).
- `complete` is the final event on success. Its `opus_url` and `midi_url` are
  paths relative to the server origin. Both files are immediately available by
  GET, including byte-range requests.
- `error` is the final event if a download or processing job fails. Its
  `error.chain` describes the failure. Unsupported URLs return HTTP 400
  before the stream starts, with the diagnostic report directly in the JSON body.

The Wasm player and server share their JSON request, response, SSE payload,
and diagnostic types through [`oscili-web-schema`](crates/oscili-web-schema).
Deserialize each SSE event's JSON data into `ImportProgress`,
`ImportComplete`, or `ImportError` according to the event name.

The API stores the downloaded audio as
`songs/<basename>/<basename>.opus` under its working directory. The basename
uses the YouTube title and video ID. The API writes these files beside the Opus.

- `<basename>.mid` contains the synchronized MIDI companion.
- `<basename>.json` contains the full YouTube `title` and `channel` and a
  `thumbnail_url` relative to the server origin. The channel is `null` when
  YouTube omits it. The thumbnail URL is `null` when the song has no thumbnail.
- When available, the thumbnail is saved as `<basename>.jpg` and scaled to fit
  within 320 × 320 pixels. It preserves the original aspect ratio and leaves
  smaller images at their size. After import completes, GET on `thumbnail_url`
  serves the JPEG as `image/jpeg`.

The API removes the intermediate stem audio and MIDI caches after publishing
the companion. Imports share one ONNX Runtime environment per server process.
Jobs continue if the client disconnects.

`GET /songs` returns a JSON array of songs sorted by title. Each entry comes
from its song directory's `<basename>.json` and includes `title`, `channel`,
`thumbnail_url`, `opus_url`, and `midi_url`. The catalog's existing `opus_url`
field points to the song's audio in its original format. It accepts WAV, FLAC,
MP3, Ogg Vorbis, and Ogg Opus (`.wav`, `.flac`, `.mp3`, `.ogg`, `.oga`, `.opus`),
with case-insensitive audio extensions. The media URLs are relative to the
server origin and support byte ranges. A song appears when its audio and MIDI
are present, including when `thumbnail_url` is `null`. If there are no completed
songs, the response is `[]`. Rust clients can deserialize it as `Vec<SongListEntry>`.

## Run

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug"
```

This opens the Oscili window. Click **Play…** in the toolbar, select an MP3, WAV, Ogg/Vorbis, or FLAC file, and the song will play through Bevy's native audio backend. The picker opens in the application's current working directory; files can be selected from anywhere on disk. Selecting another song replaces the current track once loading succeeds; cancelling the picker leaves playback alone. Loading progress, playback completion, and file errors appear in the window. Close the window to exit.

Use `--no-default-features` for a playback-only build that opens the window
directly and ignores command-line arguments. It loads the working directory's
`oscili.toml` and falls back to built-in settings. Add `--features cli` to
enable `--config FILE`. The `video-export` and `processing` features each
enable `cli` automatically.

Press **Space** to pause or resume the song and all its visuals, including in
fullscreen. Space stays available for typing while a text field or menu has
keyboard focus. Enable **Settings → Playback → Start songs paused** to load future
songs paused, then press Space to begin. This setting defaults to off and does
not change the current song's playback state. Use **Save settings** to retain it.

**Settings → Playback** has a seek bar above the speed control, with a
**Play/Pause** button alongside it and elapsed/total song time. Drag or click
the bar to jump forward or backward. Seeking keeps the current speed and paused
state, clears old visual effects, and aligns MIDI, the dancer and scene colors
with the new position. Times refer to the original recording at every speed.
After the song finishes, Play restarts it; the bar can also restart from another
position. Controls are disabled until a song is loaded.

**Settings → Playback → Playback speed** changes music and visuals live from
**0.25× to 2.00×**, defaulting to **1.00×**. Pitch changes with speed: 0.5× is
half speed and an octave lower; 2× is double speed and an octave higher. The
setting also applies to subsequently loaded songs; **Save settings** retains it
across launches.
Playback-category and global resets restore normal speed. Changing it while
paused keeps the song paused and applies the new rate on resume.

MIDI timestamps and tempo maps stay on the original song clock. MIDI and visuals
share one playback clock, so changing speed needs no song reprocessing and
does not restart the song or replay notes. Preroll preserves its remaining
musical distance when speed changes; finishing animations retain the last played
speed after the audio ends. Second-based visual envelopes follow playback speed.
During playback, the shared clock advances with Bevy's elapsed real time at the
selected speed and corrects against new audio playhead readings. Repeated readings
do not repeatedly pull it toward stale audio time. **Settings → Playback** exposes
the shared correction scale (0.08 seconds) and direct catch-up frame threshold
(0.1 seconds); their TOML keys are now top-level `clock_correction_seconds` and
`smoothing_frame_limit`, rather than dancer settings. Export feeds the same clock
with exact frame timestamps and bypasses smoothing.

The first build compiles the engine and takes considerably longer than subsequent builds.

Use the explicit command above so the required compiler flags are applied.

Development builds optimize project code at level 1 and dependencies at level 3, as recommended by the setup guide. `Cargo.lock` records the resolved dependencies and should be committed.

By default, Oscili renders continuously, including when another window has focus, and uses
`AutoVsync` to synchronize presentation with the display refresh rate, retaining
the platform fallback when unsupported. Presentation mode is fixed. Actual
performance depends on GPU, physical window resolution and compositor. All artwork
retains HDR, 4× MSAA and the existing bloom settings by default. Rendering settings
expose supported MSAA levels, tone mapping and redraw policies. Bevy's `3d` and
`ui` features are disabled: artwork uses the `2d` renderer and the interface uses
`bevy_egui` without its Bevy UI integration. `tonemapping_luts` remains enabled
explicitly to support every tone mapping option. The egui pass explicitly follows
scene postprocessing so the toolbar stays crisp with tone mapping enabled.

By default, the short systems in `PreUpdate`, `Update`, `PostUpdate`, and render preparation
run sequentially to reduce worker scheduling overhead for this small scene.
The renderer still runs on its own thread, independently of the main application
and audio threads; asynchronous loading and offline processing retain their
worker pools. System ordering and deferred commands are preserved.
**Settings → Rendering → Parallel frame scheduling** switches both main and
render preparation schedules together between frames.

On a hybrid Linux laptop, an inherited GPU selection can force integrated
graphics. For example, select this machine's RTX 4060 Laptop GPU with
`MESA_VK_DEVICE_SELECT='10de:28a0!'` before the run command; other machines need
their own Vulkan vendor/device IDs. The startup log names the actual adapter.
For this machine, the NVIDIA/X11 launch command is:

```sh
env -u WAYLAND_DISPLAY MESA_VK_DEVICE_SELECT='10de:28a0!' RUSTFLAGS="-Z threads=22" cargo +nightly run --offline --features "bevy/dynamic_linking bevy/debug"
```

X11/XWayland and native Wayland can have different presentation overhead;
compare both on your compositor if frame times remain high.

An opt-in native playback benchmark uses the normal app and a local audio/MIDI
pair, discards five seconds of warmup, measures fifteen seconds, then closes.
It reports average FPS, frame-time percentiles, physical resolution, and the
percentage of frames within the 180/360 FPS budgets:

```sh
OSCILI_BENCHMARK_SONG="/absolute/path/to/song.flac" RUSTFLAGS="-Z threads=22" cargo +nightly test --offline --features "bevy/dynamic_linking bevy/debug" player::tests::native_playback_frame_times -- --ignored --exact --nocapture
```

Use the same song, GPU, window size and display backend for comparisons.
`OSCILI_BENCHMARK_FULL_OUTLINE=1` enables interior strokes,
`OSCILI_BENCHMARK_BLOOM=0` disables bloom, and
`OSCILI_BENCHMARK_GPU_TIMINGS=1` adds GPU pass diagnostics (with profiling
overhead). `OSCILI_BENCHMARK_PARALLEL_SCHEDULES=1` restores
the previous parallel system scheduling for comparison. CPU performance
counters are not required. `OSCILI_BENCHMARK_STAR=1` injects stage changes during
playback to visually check continuously animated star transitions; omit it for
comparisons of the song's original workload.

The project uses Bevy 0.20's native audio backend, with `bevy_egui` 0.43 for the toolbar and `rfd` for native file dialogs. Bevy's built-in `AudioSource` loader and Symphonia decoder handle playback, and `AudioSink` provides the playback position and transport controls. Format features select Symphonia for MP3, FLAC, Ogg/Vorbis and WAV; Bevy handles conversion to the audio device's sample rate and channels. Offline processing and export use Rodio's Symphonia backend for WAV, FLAC, MP3 and Ogg/Vorbis. Offline processing also decodes Ogg Opus directly. Both convert sample rates with a shared `fixed-resample` FFT filter tuned toward SoXR HQ, with delay compensation and rounded frame counts.

## Run or deploy with Trunk

Install [Trunk](https://github.com/trunk-rs/trunk/releases) and start the
[YouTube import API](#youtube-import-api) on port 3000. From the repository root,
add the browser target to nightly and start Trunk in a separate terminal.

```sh
rustup target add --toolchain nightly wasm32-unknown-unknown
RUSTFLAGS="-Z threads=22" trunk serve
```

Open `http://localhost:8080` in a browser with WebGL2 and click **Start Oscili**
to enable audio. The browser uses HDR and bloom when its graphics device
supports the corresponding float render targets. Antialiasing options depend
on the sample counts available for the active color and depth formats.

Click **Play…** in the toolbar to open the egui song library. The scrollable list
shows titles, channels and available thumbnails. Select a song to load its
audio and MIDI and start playback. To import a new song, click **Add Song**
below the list, type or paste a YouTube link and click **Import**. The dialog
stays open through download, processing, and media loading. It closes when the
song is ready or shows an error if the import fails. Browser playback uses Web
Audio to decode the song and starts automatically after the MIDI visual lead-in.
**Save settings** uses browser storage. MP4 export is available from the desktop
CLI.

Build the static bundle with

```sh
RUSTFLAGS="-Z threads=22" trunk build --release
```

To serve the browser bundle and the song API together, run
`RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-web` from the workspace
root and open `http://localhost:3000/`. The server reads `dist/web/` from its
working directory and serves existing `.gz` copies to clients that accept gzip.
Browsers can cache the bundle's JavaScript and Wasm files for up to one year,
including gzip copies.

Publish the contents of `dist/web/` over HTTPS and route `/songs` and its
subpaths on the same origin to the API. Forward the import event stream without
buffering it. `trunk serve` proxies these routes to port 3000 for local
development. Trunk's generated loader decompresses the release bundle in the
browser. For a subpath deployment, pass `--public-url` with the full path prefix,
such as `--public-url /oscili/`, and keep the API routes at the origin root.

The Kubernetes deployment in `crates/oscili-web/helmfile.yaml` routes HTTPS
through the Gateway to a Service with a manually managed EndpointSlice. Set
`upstream.address` and `upstream.port` in the chart values to the IPv4 address
and HTTP port of the Oscili web server reachable from the cluster.

## Export MP4 video

The `video-export` Cargo feature provides the `render` subcommand and its
hardware H.264 encoder, AAC encoder, and MP4 muxer. It is enabled by default.
Use `--no-default-features` to build without export. You can render a song and
its same-basename MIDI companion without opening a window.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac --resolution 1280x720 --fps 30 --audio-bitrate 256K --video-bitrate 8M --output song.mp4
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac --config show.toml --output show.mp4
```

Defaults are **1920×1080**, **60 FPS**, **192K AAC**, **10M H.264**, and **out.mp4**. `--output` also accepts
`-o`. Resolution uses `WIDTHxHEIGHT`; both dimensions must be even, between 2
and 16384, and supported by the GPU. FPS accepts integers from 1 to 240.

`--scale-factor FACTOR` sets how many output pixels make up one logical pixel.
The default divides the shorter output edge by 1080 and rounds to the nearest
0.5, with a minimum of 0.5. That gives 1.0 at 1080p, 1.5 at 1440p, 2.0 at 4K,
and 4.0 at 8K. Use a finite positive number to override it. For example,
`--resolution 3840x2160 --scale-factor 1.5` renders a 2560×1440 logical scene
into a 3840×2160 MP4. Higher factors make fixed-width strokes and other
logical-pixel measurements larger in the output.

`--audio-bitrate` and `--video-bitrate` use [FFmpeg-style bitrate units](https://ffmpeg.org/ffmpeg-codecs.html#Codec-Options):
plain numbers are bits per second, `K` means 1,000, `M` means 1,000,000, and `G`
means 1,000,000,000. Lowercase `k` is also accepted, as are decimal values such as `2.5M`.
Bitrates must be positive, finite and at most 4,294,967,295 bits/s. The audio value
is the total across all channels. By default AAC uses CBR; H.264 uses the requested
average VBR target with a peak limit of twice that rate and a two-second buffer.
Actual file bitrates depend on the content. Unsupported hardware rate settings
or AAC sample-rate/channel/bitrate combinations report an error; lower the
requested rate when needed. The specified defaults are 192,000 bits/s for audio
and 5,000,000 bits/s for video.

Use `--target-size 100MB` to calculate the H.264 bitrate from a desired total
MP4 size and the song's duration:

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac --target-size 100MB -o song.mp4
```

Sizes accept bytes, decimal `KB`/`MB`/`GB` (also `K`/`M`/`G`), or binary
`KiB`/`MiB`/`GiB`, ignoring case. Fractions such as `2.5MiB` are accepted and
rounded to whole bytes. The budget reserves 2% (at least 16 KiB) for MP4 metadata
and encoder variation, subtracts CBR audio including AAC priming/padding, and
uses the remainder for video. Audio defaults to 192K; `--audio-bitrate` can
change that budget. Video uses VBR with the calculated average as its peak and
a 100 ms buffer to limit bursts in short clips. Resolution, FPS, audio sample
rate/channels, profile and preset keep their selected values.

Target size is approximate: hardware encoding and content complexity can produce
smaller or larger files. This is not a guaranteed upload-size limit. The command
prints the calculated video bitrate and the actual completed size. A size too
small for audio and overhead, or requiring an unsupported bitrate, reports an
error. `--target-size` conflicts with explicit `--video-bitrate`,
`--video-max-bitrate`, `--video-rate-control`, and `--audio-vbr` options.

`render --help` lists the encoder controls. These options affect export only:

| Argument | Values and behavior |
| --- | --- |
| `--video-rate-control MODE` | `vbr` (default), `cbr`, `disabled`, `encoder-default`. `--video-bitrate` supplies the VBR average or CBR rate; it is unused in the last two modes. |
| `--video-max-bitrate RATE` | VBR peak, at least `--video-bitrate`; defaults to twice that rate. Uses the same bitrate units. Only valid with VBR. |
| `--video-profile PROFILE` | `baseline`, `main`, `high`. Omit for the highest device-supported profile. |
| `--video-preset PRESET` | `high-quality` (default), `balanced`, `low-latency`. Quality/latency hint. |
| `--audio-vbr QUALITY` | FDK VBR quality 1–5: very low, low, medium, high, very high. Replaces CBR and conflicts with an explicit `--audio-bitrate`. VBR MP4 bitrate metadata is unspecified rather than a CBR target. |
| `--audio-sample-rate HZ` | Resample to 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200 or 96000 Hz. Omit for the automatic rate policy below. |
| `--audio-channels CHANNELS` | `mono` or `stereo`. Omit to preserve the source. Stereo-to-mono averages the two channels; mono-to-stereo duplicates the channel. |

For example, use CBR video and VBR audio resampled to 44.1 kHz mono:

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac --video-rate-control cbr --video-bitrate 8M --video-profile high --audio-vbr 4 --audio-sample-rate 44100 --audio-channels mono -o song.mp4
```

Device support still determines which video profiles and rate-control modes can
be used. Presets are hints that a backend may ignore. Without `--target-size`,
VBR/CBR uses a fixed two-second buffer (VideoToolbox selects its own CBR window), with the default
usage hint and encoder-selected keyframe interval and reference limit. The GPU
converter supports only BT.709 limited-range NV12, so color space/range stay
fixed. MP4 stores SPS/PPS separately and raw AAC packets, so inline stream headers
and AAC transport stay fixed too. AAC's audio object type remains MPEG-4 AAC-LC;
other object types need different codec configuration and timing support (the
locked FDK wrapper also forces SBR off).

Export uses the saved appearance settings from `oscili.toml` or `--config FILE`,
including bloom, backgrounds, palettes and the dancer, with the toolbars hidden. It renders the
original song at 1× speed; the saved pause and playback-speed settings do not
affect export. Frames advance at exact source-song timestamps independently of
rendering speed. Opening-note approaches are simulated before frame zero without
adding silence to the output. The video ends with the song, with no trailing
animation. Missing or invalid MIDI produces a warning and dancer-only visuals,
as in native playback. Run `process` separately to generate a companion.

H.264 video encoding uses `gpu-video` 0.5 with **Metal/VideoToolbox on macOS**
and **Vulkan Video on Linux/Windows**. Export creates one video-capable device
and passes its same wgpu device, queue and adapter to Bevy. Frames stay in GPU
memory: the complete HDR scene is rendered to RGBA, converted to BT.709
limited-range NV12 on the GPU, and written directly into encoder-owned input
textures. On macOS these are two IOSurface-backed Metal plane textures shared
with VideoToolbox; Vulkan uses a single NV12 texture. Both paths preserve the
sRGB/unorm views so conversion reads the original display RGB values.

Encoding allows up to three frames in flight; completion callbacks deliver
compressed chunks, and finalization flushes all pending frames before checking
timestamps/counts and finishing the MP4. There is no CPU pixel readback, CPU
RGB→NV12 conversion or frame re-upload. Only compressed H.264 data reaches the
CPU for MP4 writing. Bevy and `gpu-video` share wgpu 30 and the same native device.
AAC audio encoding remains on the CPU.

macOS requires a Metal device and a hardware H.264 VideoToolbox encoder supported
by `gpu-video`; the OS frameworks ship with macOS. Build with Xcode or its Command
Line Tools, then use the same `render` command shown above. Linux/Windows require
a GPU/driver with Vulkan H.264 encoding and renderable NV12 textures. Missing
hardware support reports an error; there is no software video fallback.

On hybrid Linux systems select the encoding GPU explicitly. For this machine's
RTX 4060 Laptop GPU, use the requested environment for video encoding:

```sh
MESA_VK_DEVICE_SELECT=10de:28a0! ANV_DEBUG=video-decode,video-encode RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug video-export" -- render path/to/song.flac
```

The application retains the inherited adapter policy. `MESA_VK_DEVICE_SELECT` can
hide other GPUs, and Mesa's driver may require its video debug options to expose
video capabilities. Use the vendor/device IDs appropriate for other machines.

Audio is decoded natively and encoded as **AAC-LC with `fdk-aac`**; `mp4` writes
both tracks. No FFmpeg executable, Python environment, inference models, display
server or audio output device is needed. Mono and stereo files are supported.
Without `--audio-sample-rate`, the source sample rate is retained whenever AAC
supports it, including 64, 88.2 and 96 kHz. Unsupported source rates are resampled
to 48 kHz. Explicit rates are applied
with the same `fixed-resample` converter. CBR limits are checked against the selected
output rate and channel count. MP4 edit lists compensate for AAC encoder delay and
padding to preserve synchronization and the original duration. Building FDK's
bundled library requires a C/C++ compiler in addition to the native Bevy tools.

Exports support progressive browser playback: the MP4 playback index (`moov`)
is placed before the media, and roughly one-second audio/video chunks are
interleaved by decode time. A native finalization pass copies the compressed
chunks without re-encoding, preserving audio timing and video quality. Browsers
can start playback while the file downloads; HTTP byte-range support also allows
seeking into parts of the file that have not downloaded yet.

Video and audio progress bars are shown in a terminal. The video bar includes the
rendered timestamp (`HH:MM:SS.mmm`) and average speed relative to realtime
(for example, `3.2× realtime`). Speed measures completed video seconds per wall
second, excluding scene warmup and MIDI preroll. Export writes temporary
files beside the destination and replaces an existing output only after
successful encoding and muxing. A failed export preserves the previous output.

## MIDI companions

The standalone CLI and the Bevy app share the same native ONNX Runtime pipeline.
Both accept mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, and Ogg Opus. The
Ogg Opus decoder supports one logical stream with channel mapping family 0 and
returns 48 kHz PCM with header gain and gapless trimming. The `processing`
Cargo feature adds the Bevy app's `process` subcommand and is enabled by default.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- process path/to/song.flac
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug processing" -- process path/to/song.flac
```

Every named `oscili-process` command is also available as
`oscili-bevy process COMMAND` with the same arguments. Run
`oscili-bevy process --help` to list them and
`oscili-bevy process COMMAND --help` for a command's options. For example,
`oscili-bevy process beats song.flac --model tools/checkpoints/beat-this-final0.onnx`
prints beat and downbeat timestamps. `oscili-bevy process process SONG` also
runs the full pipeline.

The full pipeline shows an overall progress bar on stderr. The bar advances as
pipeline steps finish, including when cached stages are reused. The active
model shows a chunk or window count when available and a spinner for
indeterminate work such as loading model weights.

Put the following exports in `tools/checkpoints` relative to the working
directory, or select another directory with `--models-dir PATH`. The exporters
also write matching baseline graphs under `baseline-pre-cuda/` in that
directory. Keep each SongFormer graph beside its external weights. The FP32
exports use CUDA-friendly Fourier and CQT operations and support the shared
[ONNX Runtime provider order](#onnx-runtime-execution-providers).
[Re-export and verify on CUDA](tools/README.md#cuda-export-and-parity).
`--threads N` sets the CPU inference thread count, which defaults to available
parallelism capped at eight.

| Stage | Model files | Export instructions |
| --- | --- | --- |
| Six-stem separation | `BS-Roformer-SW.onnx` | [BS-Roformer-SW](#export-bs-roformer-sw-to-onnx) |
| Piano | `transkun-2.0.onnx` | [Transkun V2](#export-transkun-to-onnx) |
| Drums | `mdx23c-drumsep.onnx`, `adtof-plus.onnx` | [DrumSep](#export-mdx23c-drumsep-to-onnx), [ADTOF](#export-adtof-plus-to-onnx) |
| Guitar | `tsumugi-guitar_v1_5.onnx` | [Tsumugi](#export-tsumugi-to-onnx) |
| Vocals | `tsumugi-vocal_harmony_v1_5.onnx` | [Tsumugi](#export-tsumugi-to-onnx) |
| Other | `tsumugi-other_v1_5.onnx` | [Tsumugi](#export-tsumugi-to-onnx) |
| Bass | `tsumugi-bass_v2.onnx` | [Tsumugi](#export-tsumugi-to-onnx) |
| Guitar, vocals, other, and bass velocities | `tsumugi-velocity.onnx` | [Tsumugi velocity](#export-tsumugi-velocity-prediction-to-onnx) |
| Beats | `beat-this-final0.onnx` | [Beat This!](#export-beat-this-final0-to-onnx) |
| Song sections | `songformer.onnx` and its external weights | [SongFormer](#export-songformer-to-onnx) |

The command copies the source audio into `songs/<basename>/` under the
working directory. New stems are stored as float32 WAVs. It also recognizes
existing stems with the song's original extension. Existing stems are reused
and separation runs when any are missing. Piano transcriptions are cached as
`<song>_(piano)_BS-Roformer-SW.mid`. Drum transcriptions using equal-loudness
analysis are cached as `<song>_(drums)_BS-Roformer-SW.adtof-plus.mid`. Tsumugi
caches each finalized transcription as `<song>_(<stem>)_BS-Roformer-SW.tsumugi-<variant>.mid` to
distinguish different transcription models. The merge uses the piano and drum
transcriptions with their original Transkun and ADTOF Plus pipeline velocities.
For guitar, vocals, other, and bass, a separate velocity pass scores finalized
notes in nonoverlapping eight-second audio windows, using the source stem's
class ID from the velocity model's metadata. It writes a `.velocity.mid` copy
of each of those transcriptions for the merge. Updated stem audio invalidates
its transcription, and updated transcriptions invalidate their velocity cache.

Beat This! tracks beats in the full song with the native DBN decoder's 105–215
BPM range. SongFormer finds sections on the same timeline.
After all stages succeed, all six stem MIDIs are merged into
`songs/song/song.mid`, beside the copied audio. The merge writes a standard MIDI
tempo map from successive beat intervals at 1,920 ticks per quarter note (PPQ),
retaining tempo changes and drift in recorded live performances. Detected beats
align to quarter-note boundaries; the opening tempo accounts for the initial
partial beat while preserving leading silence. The last detected tempo continues
through the tail. Notes, velocities, controllers, source markers and SongFormer
section starts retain their original audio times to within half a MIDI tick.
Tempo rounding is corrected at each beat to avoid accumulating drift.
The first track contains the global tempo and time-signature map. Duplicate
stem time signatures are removed; genuine changes retain their original times.
Missing initial time signatures use 4/4. Conflicting signatures at the same time
are reported as a merge error.
Each stem is consolidated into one instrument track, giving at most six
instrument tracks plus the separate global tempo and SongFormer metadata tracks:

| Stem | Output track | Instrument |
| --- | --- | --- |
| Piano | Piano | Original source instrument settings |
| Drums | Drums | Original source kit, MIDI channel 10 |
| Guitar | Electric Guitar (clean) | GM program 27 (zero-based) |
| Vocals | Vocal Harmony | Choir Aahs, GM program 52 (zero-based) |
| Other | Lead 1 (square) | GM program 80 (zero-based) |
| Bass | Synth Bass 1 | GM program 38 (zero-based) |

Guitar, vocals, other, and bass each use one melodic channel. Their original
program/bank selections and instrument names are replaced with the selected
instrument and bank 0 at tick zero. Piano retains its source instrument settings
and remaps source channels independently; drums use channel 10. All stems retain
every note's pitch, velocity, and original time, including MIDI split across
sequential tracks or using tempo changes. The merge reports an error if more
than MIDI's 15 melodic channels are needed.

Processing also compares four audio stems (piano, guitar, other, and bass)
over consecutive beat intervals starting at song time zero. Drums and vocals
are excluded from decoding, ranking, comparison duration, and `loudest` marker
selection. All six stems still undergo transcription and are merged into MIDI.
Rust decodes the eligible stems with `rodio`
and analyzes them in parallel with `rayon`. Each channel passes through the
BS.1770 K-weighting shelf and high-pass filters using `biquad`, then stems are
ranked by average squared filtered amplitude across samples and channels.
This reduces very low-frequency contributions and emphasizes higher frequencies
to better approximate perceived prominence. Original stem gain is preserved;
stereo channels are filtered separately and squared before averaging so they
cannot cancel. Filter coefficients follow each stem's native sample rate
(minimum 3364 Hz), with state retained across beat boundaries. Scores stay in
linear energy units, without decibel conversion, loudness gating or standard
LUFS measurement windows.
The interval is controlled by `LOUDNESS_INTERVAL_BEATS` in
[`crates/oscili-process/src/process.rs`](crates/oscili-process/src/process.rs), defaulting to `1.0` quarter-note beat; fractional
values such as `0.5` are supported. Boundaries follow the complete rounded tempo map stored
in the MIDI, including changes in beat length. Leading silence is retained, shorter stems are padded with silence,
and the last partial interval of the longest eligible stem is included. Exact ties
use the order piano, guitar, other, bass, including when all eligible stems
are silent.

At tick zero and whenever the selected pair changes, both selected stems receive
one standard Marker meta event (`FF 06`) with the exact text `loudest` at the
interval's start. A change in rank within the same pair emits no markers. Each
marker is on the single track containing all notes for that stem.
The most recent two simultaneous
`loudest` markers describe the current pair until the next change; no exit markers
are emitted. SongFormer and existing source markers remain intact. Playback
uses `loudest` markers to drive the moving background notes described below.

Beat tracking, section analysis, stem loudness analysis, and the merged MIDI are regenerated on each successful run.
Processing replaces the companion atomically after a successful merge. Reprocess
existing songs to regenerate their tempo map, sections and K-weighted `loudest`
markers using the cached stems and transcriptions.

The CLI keeps stem caches by default. Pass `--cleanup-stems` to delete the
stem audio, transcriptions, and velocity MIDI caches used by the run after
the merged companion is written. The copied song and merged MIDI remain
available. A processing failure before publication leaves the caches available
for a retry.

Put a MIDI file beside the song with the same basename, for example `music/song.flac` and `music/song.mid`. The player tries `.mid`, `.midi`, `.MID`, and `.MIDI`, in that order. It loads the companion in the background alongside the audio before starting playback. That task also prepares release pairings, sorted note approaches, note counts and preroll timing. Restarts reuse those immutable tables and the loaded audio without repeating preparation. Missing or unreadable MIDI is reported in the window and the audio still plays.

`midly` converts note ticks to their original timestamps in seconds. Parallel
tracks share the timing map; sequential tracks play consecutively; SMPTE timing
is also supported. A note-on with zero velocity is treated as a note-off. The
complete MIDI tempo map also drives visual timing, without playback-time doubling.
Newly processed companions contain the tracked beats; reprocess older companions
to replace their constant tempo. Missing tempo metadata uses a 120 BPM fallback.


The engine dispatches `MidiNoteEvent` messages from Bevy's `AudioSink::position()`, converted to source-song seconds, once per engine frame. Each event carries the song entity, song time, MIDI track, channel, key, velocity, and note-on/off kind. Gameplay systems can use `MessageReader<MidiNoteEvent>` to react to these messages.

Note-ons spawn `MidiNoteEntity` entities for gameplay, and note-offs remove the matching held note. These entities are children of the song, so finishing or replacing it removes the remaining held notes and pending timeline.

## Export Beat This! final0 to ONNX

```sh
uv run --python 3.12 --script tools/export_beat_this_onnx.py --verify
```

The exporter uses the official `final0` checkpoint and writes
`tools/checkpoints/beat-this-final0.onnx`. The graph converts 22,050 Hz mono PCM
into 50 Hz beat and downbeat logits. `--verify` compares both outputs against
upstream PyTorch in CPU ONNX Runtime. See the [export options and tensor format](tools/README.md#export-beat-this-final0-to-onnx).

## Track beats with ONNX Runtime

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- beats song.flac \
  --model tools/checkpoints/beat-this-final0.onnx > beats.json
```

The command accepts mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, and Ogg Opus, then downmixes
and resamples with `fixed-resample`. It requires at least 513 samples at 22,050 Hz after
conversion. The JSON contains `beats` and `downbeats` in seconds from the start
of the input. Use `--logits` to print JSON with `frame_rate` (50), `beat_logits`,
and `downbeat_logits`. [Default execution provider order](#onnx-runtime-execution-providers).

The DBN evaluates 3- and 4-beat bars over 105–215 BPM with tempo transition
lambda 100, observation lambda 16, up to 60 tempo hypotheses before switching
to logarithmic spacing, threshold 0, and peak correction off. The 105 BPM floor rounds down to at most
28 frames between beats at 50 Hz. Override the defaults with `--beats-per-bar`,
`--min-bpm`, `--max-bpm`, `--transition-lambda`, `--observation-lambda`,
`--num-tempi`, `--threshold`, or `--correct`. Peak correction can shift beats
off the DBN's tempo-constrained grid.

Call `oscili_process::track_beats` with an `Audio`, a caller-owned ONNX Runtime
environment, and `BeatDbnOptions`. Use `BeatThis::load` and `BeatThis::track` to
reuse the model, `BeatThis::load_cpu` to select CPU, or `BeatThis::from_session`
to supply a configured session. `infer_beats` and `BeatThis::infer` return raw
logits, and `BeatLogits::decode` runs the CPU DBN on logits you already have.
These APIs work with `default-features = false`.

The CPU parity test sends the stereo piano fixture through `BeatThis::infer`
and feeds the same resampled mono PCM to upstream PyTorch `final0`. Both output
tensors must agree within `1e-4` absolute error at every frame. Decoded beat
and downbeat timestamps must match madmom exactly with both default and custom
DBN settings.
[Piano fixture](crates/oscili-process/tests/fixtures/piano.wav).

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  beat_this::tests::matches_upstream_beat_this_on_piano -- --ignored --exact --nocapture
```

The test uses the locked `models` group and the cached `final0` checkpoint.
Set `OSCILI_BEAT_THIS_ONNX` to use a different export, or
`OSCILI_BEAT_THIS_PYTHON` to use a Python interpreter with Beat This! and madmom
from the locked tools `models` group.

## Export BS-Roformer-SW to ONNX

Use the cached `BS-Roformer-SW.ckpt` and `BS-Roformer-SW.yaml` from
python-audio-separator. The converter runs in its own CPU environment.

```sh
uv run --python 3.12 --script tools/export_bs_roformer_onnx.py \
  /tmp/audio-separator-models/BS-Roformer-SW.ckpt --verify
```

By default, the converter reads the YAML beside the checkpoint and writes
`tools/checkpoints/BS-Roformer-SW.onnx`. Use `--config` and `--output` to select
other paths.
`--verify` compares all six stem waveforms against PyTorch in ONNX Runtime.
See [the ONNX input and output format](tools/README.md#export-bs-roformer-sw-to-onnx)
for chunk sizes, tensor shapes and stem order.

## Export Transkun to ONNX

Export Transkun V2 with the same bundled weights used by the piano transcription
stage. The graph converts one PCM chunk into decoded note and pedal intervals,
with velocities, fractional timing offsets, and onset and offset flags.

```sh
uv run --python 3.12 --script tools/export_transkun_onnx.py \
  --output tools/checkpoints/transkun-2.0.onnx --verify
```

The exporter defaults to `tools/checkpoints/transkun-2.0.onnx`, the path used
by the piano stage. See the
[export options and tensor format](tools/README.md#export-transkun-to-onnx).

## Export MDX23C DrumSep to ONNX

Export the five-stem kit separator used by ADTOF Plus. The graph separates a
stereo 44.1 kHz drum-kit chunk into kick, snare, toms, hi-hat, and cymbals.

```sh
uv run --python 3.12 --script tools/export_mdx23c_onnx.py --verify
```

The default output is `tools/checkpoints/mdx23c-drumsep.onnx`. See the
[export options and tensor format](tools/README.md#export-mdx23c-drumsep-to-onnx).

## Export ADTOF Plus to ONNX

Export the pretrained Frame_RNN onset detector used by the drum transcription
stage. The graph converts a mono 44.1 kHz drum stem to five onset probabilities
per frame at 100 frames per second.

```sh
uv run --python 3.12 --script tools/export_adtof_onnx.py --verify
```

The default output is `tools/checkpoints/adtof-plus.onnx`. See the
[export options and tensor format](tools/README.md#export-adtof-plus-to-onnx).

## Transcribe drums with ONNX Runtime

Pass an isolated mono or stereo drum stem and the two ONNX exports to
`transcribe-drums`.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- \
  transcribe-drums drums.wav \
  --drumsep-model tools/checkpoints/mdx23c-drumsep.onnx \
  --adtof-model tools/checkpoints/adtof-plus.onnx --output drums.mid
```

The CLI resamples to 44.1 kHz, separates the kit with overlapping DrumSep
windows, and runs ADTOF on each complete mono stem. It applies ADTOF's onset
peak picker and reproduces Essentia's equal-loudness analysis for velocities
and hi-hat and cymbal classification. The analysis applies the legacy
ReplayGain setting, a Yulewalk and Butterworth filter cascade, and a normalized
Hann window with Stevens' loudness power law. The CLI writes one General MIDI
percussion track on channel 10.
The output retains the input timeline, including leading silence. The CLI
publishes MIDI atomically after a successful transcription.

Library callers can use `oscili_process::transcribe_drums` with an `Audio` and
a caller-owned ONNX Runtime environment. Use `DrumTranscriber::load` and
`DrumTranscriber::transcribe` to reuse both sessions across inputs.
`DrumTranscriber::load_cpu` and `DrumTranscriber::from_sessions` support explicit
provider selection. `DrumTranscription` exposes timed notes and `write_midi`.
The library is available with `default-features = false`.

The CPU parity test uses
[`bumper_drums.wav`](crates/oscili-process/tests/fixtures/bumper_drums.wav).
It compares all five blended mono DrumSep waveforms, then feeds the same
separated PCM to both ADTOF implementations and compares frame activations and
picked onsets. It also compares the loudness curve against Essentia and
requires matching pitches and velocities on the shared onset frames. Set
`OSCILI_DRUMSEP_MODEL_DIR` to the upstream checkpoint and YAML directory.
The Python reference uses uv by default. Set `OSCILI_DRUMS_PYTHON` to use an
interpreter with the reference script's dependencies, including Essentia.

```sh
OSCILI_DRUMSEP_ONNX="$PWD/tools/checkpoints/mdx23c-drumsep.onnx" \
OSCILI_ADTOF_ONNX="$PWD/tools/checkpoints/adtof-plus.onnx" \
OSCILI_DRUMSEP_MODEL_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/mdx23c_models/stems_from_kit" \
RUSTFLAGS="-Z threads=22" cargo +nightly test --offline -p oscili-process \
  drums::tests::matches_upstream_drum_models_on_bumper -- --ignored --exact --nocapture
```

## Export Tsumugi to ONNX

Export the four transcription checkpoints for `process` from the pinned
Tsumugi submodule. The exporter downloads absent checkpoints.

```sh
uv run --project tools/tsumugi --locked --with onnx==1.23.2 --with onnxruntime==1.32.0 \
  python tools/export_tsumugi_onnx.py \
    --type guitar_v1_5 --type vocal_harmony_v1_5 --type other_v1_5 --type bass_v2 --verify
```

Each `tools/checkpoints/tsumugi-<variant>.onnx` file returns note intervals,
boundary flags, timing offsets, and instrument scores for one stereo PCM
window. See the [transcription tensor format](tools/README.md#export-tsumugi-to-onnx)
and [export the standalone velocity graph](#export-tsumugi-velocity-prediction-to-onnx)
for the separate velocity pass.

## Export Tsumugi velocity prediction to ONNX

Export the official velocity checkpoint from the pinned Tsumugi project. The
graph predicts MIDI velocities from one isolated stereo stem and its existing
note timings, pitches, and programs.

```sh
uv run --project tools/tsumugi --locked --with onnx==1.23.2 --with onnxruntime==1.32.0 \
  python tools/export_tsumugi_velocity_onnx.py --verify
```

The output defaults to `tools/checkpoints/tsumugi-velocity.onnx`. See the
[export options and tensor format](tools/README.md#export-tsumugi-velocity-prediction-to-onnx).

## Export SongFormer to ONNX

Export the official Hugging Face checkpoint with both audio encoders and the
section classifier. The graph accepts 24 kHz mono PCM and returns section and
boundary logits for one analysis window. Run the exporter with optional ONNX
Runtime parity verification as shown in the tools guide.
[Export command and tensor format](tools/README.md#export-songformer-to-onnx).

## Analyze song sections with ONNX Runtime

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- sections song.flac \
  --model tools/checkpoints/songformer.onnx > sections.json
```

Keep the model's external `.data` file beside the graph. The command accepts
mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, and Ogg Opus and outputs an array of `start`,
`end`, and `label` objects in original audio seconds. Progress goes to stderr.
The final section ends at the source audio duration.
[Default execution provider order](#onnx-runtime-execution-providers).

The library exposes `oscili_process::analyze_song_sections` for one-shot
analysis of an `Audio` with a caller-owned ONNX Runtime environment. Use
`SongFormer::load` and `SongFormer::analyze` to reuse the model across songs.
`SongFormer::load_cpu` selects CPU explicitly, and `SongFormer::from_session`
accepts a caller-configured session. The library is available with
`default-features = false`.

The CPU parity test compares the native library and pinned Hugging Face model
on the full [earth fixture](crates/oscili-process/tests/fixtures/earth.wav).
Both receive the same 24 kHz mono PCM. The test checks section labels and
boundaries to within one microsecond. The final native endpoint must equal the
source duration, while the upstream endpoint is checked within one model frame.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  songformer::tests::matches_upstream_songformer_on_earth -- --ignored --exact --nocapture
```

Set `OSCILI_SONGFORMER_ONNX` to use another copy of the export. Set
`OSCILI_SONGFORMER_PYTHON` to reuse a Python interpreter with the locked tools
`models` dependencies. The reference uses the pinned Hugging Face weights.

## Transcribe with Tsumugi and ONNX Runtime

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- transcribe-tsumugi \
  guitar.flac --model tools/checkpoints/tsumugi-guitar_v1_5.onnx --output guitar.mid
```

Pass a Tsumugi export through `--model`. The CLI reads mono or stereo WAV,
FLAC, MP3, Ogg/Vorbis, and Ogg Opus. It resamples to the model rate, stitches overlapping
predictions on the source timeline, and atomically writes one MIDI track per
predicted instrument. If there are more than 15 melodic instruments, the MIDI
uses additional ports. Transcription-only exports write velocity 100. A
combined export built with `--stem` predicts velocities for the isolated stem.
The library keeps the onset interval's predicted velocity when joining notes
across windows.

Library callers can use `oscili_process::transcribe_tsumugi` with `Audio` and a
caller-owned ONNX Runtime environment. Use `Tsumugi::load` and
`Tsumugi::transcribe` to reuse a session across tracks, `Tsumugi::load_cpu` to
select CPU, or `Tsumugi::from_session` to provide a configured session. The library
works with `default-features = false`. `TsumugiTranscription` exposes timed notes
with instrument names and General MIDI programs and writes MIDI to any
`std::io::Write`.

The CPU parity tests use the four standalone exports from `process` and the
pinned upstream PyTorch checkpoints. They feed both implementations the same
resampled PCM. Use `bumper_guitar.wav` for `guitar_v1_5`, `bumper.wav`
for `vocal_harmony_v1_5`, `bumper_other.wav` for `other_v1_5`, and
`bumper_bass.wav` for `bass_v2`. An additional guitar case exercises overlapping
windows. The tests
compare note counts, pitches, slots, and instrument names and programs exactly
and allow up to 0.25 ms of onset or offset error.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  tsumugi::tests::matches_upstream_ -- --ignored --nocapture --test-threads=1
```

Put the eight-second [standalone exports](#export-tsumugi-to-onnx) under
`tools/checkpoints` or set `OSCILI_TSUMUGI_ONNX_DIR` to their directory. The
reference uses the cached transcription checkpoints and the synced uv
environment in `tools/tsumugi`. Set `OSCILI_TSUMUGI_PYTHON` to use an existing
Python interpreter from that environment.

## Predict MIDI velocities with ONNX Runtime

Pair an isolated stem with its MIDI transcription on the same timeline. Pass
the stem class and the [Tsumugi velocity export](#export-tsumugi-velocity-prediction-to-onnx).

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- \
  predict-velocity guitar.wav --midi guitar.mid --stem guitar \
  --model tools/checkpoints/tsumugi-velocity.onnx --output guitar.velocity.mid
```

The CLI publishes a new MIDI file atomically. Only positive Note On velocities
for matched notes starting within the audio are updated. Timing, pitches,
controllers, and release velocities are preserved byte for byte. Use `--stem`
with `bass`, `drums`, `guitar`, `other`, `piano`, `vocals`, or `unknown`.

The library's `predict_tsumugi_velocity` function takes an `Audio`, the source
MIDI bytes, and a caller-owned ONNX Runtime environment, then returns updated
MIDI bytes. Use `TsumugiVelocity::load` and `predict` to reuse the session for
multiple stems, `load_cpu` for CPU-only inference, or `from_session` for a
caller-configured session. These APIs work with `default-features = false`.

The implementation uses the MIDI tempo map or SMPTE clock and the model's
nonoverlapping eight-second windows. It resamples to the model rate with `fixed-resample`,
duplicates mono, and zero-pads short windows only when needed to reach the
model's minimum CQT input length.

The CPU parity tests generate MIDI with the same four standalone Tsumugi
transcription models and Bumper fixtures. Each test sends the same
resampled PCM and MIDI to native inference and upstream PyTorch. The
guitar fixture is repeated at the eight-second boundary to put notes in a full
window and a short tail. The tests require exact agreement on MIDI velocities
and verify that all other MIDI bytes match the input template.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  tsumugi_velocity::tests::matches_upstream_ -- --ignored --nocapture --test-threads=1
```

Use the standard exports under `tools/checkpoints`, or set `OSCILI_TSUMUGI_ONNX_DIR`
to the export directory and `OSCILI_TSUMUGI_VELOCITY_ONNX` to a specific velocity
export. The reference uses the cached `best_velocity_model.pth` and the synced
uv environment in `tools/tsumugi`. Set `OSCILI_TSUMUGI_PYTHON` to use an
existing Python interpreter from that environment.

## Transcribe piano with ONNX Runtime

Run native transcription on a mono or stereo piano stem using the exported model.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- transcribe \
  piano.flac --model tools/checkpoints/transkun-2.0.onnx --output piano.mid
```

The CLI accepts WAV, FLAC, MP3, Ogg/Vorbis, and Ogg Opus. It resamples to the model rate
with `fixed-resample`, decodes overlapping chunks, and writes piano notes and pedal changes
at their original song times. The destination is replaced atomically after
successful inference and MIDI serialization. Transcription and separation
share the same [execution provider order](#onnx-runtime-execution-providers).

Library callers can use `oscili_process::transcribe_piano` with `Audio` and an
application-owned ONNX Runtime environment, or load `Transkun` once and call
`Transkun::transcribe` for each track. `Transkun::load_cpu` selects CPU inference
explicitly. `PianoTranscription` exposes timed events
and can write MIDI to any `std::io::Write`. The library API is available with
`default-features = false`.

To compare native transcription with upstream Transkun, run the parity test
with the default 16-second ONNX export. It decodes the supplied stereo
[piano fixture](crates/oscili-process/tests/fixtures/piano.wav) once and feeds
the same samples to both implementations. Event counts, pitches, pedal IDs,
and velocities must match exactly. Onsets and offsets must agree within 0.25 ms.

```sh
OSCILI_TRANSKUN_ONNX="$PWD/tools/checkpoints/transkun-2.0.onnx" \
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  transcription::tests::matches_upstream_transkun -- --ignored --exact --nocapture
```

Set `OSCILI_TRANSKUN_PYTHON` to reuse the exporter's Python interpreter.

## Separate stems with ONNX Runtime

The `oscili-process` workspace member separates a song using the exported
BS-Roformer-SW model. Run it from the workspace root.

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-process -- \
  separate song.flac --model tools/checkpoints/BS-Roformer-SW.onnx --output-dir stems
```

The CLI accepts mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, and Ogg Opus files. It converts
the full track to 44.1 kHz with Rodio and blends overlapping inference chunks.
It writes six float32 WAVs named `song_(bass)_BS-Roformer-SW.wav` and so on,
preserving the input rate, channel count and frame count, including for 48 kHz
input.

Applications can depend on `oscili-process` with `default-features = false`
and use `Audio` and `BsRoformer` with an application-owned ONNX Runtime
environment.

Pass a `&dyn ProgressReporter` to inference functions and reusable session
methods. A reporter creates `ProgressTask` handles that accept increments and
finish on success. Use `&NoProgress` for silent inference or enable the
`indicatif` feature to pass a `MultiProgress` directly.

The `cli` feature exposes shared command arguments and execution in
`oscili_process::cli`, which both executables use.

The parity test uses `bumper.wav` to compare all six Rust stems with
`python-audio-separator` in CPU float32, including a repeated fixture that
exercises overlap blending. Run it with the matching local checkpoint, YAML
and ONNX export, plus FFmpeg on `PATH`.

```sh
OSCILI_BS_ROFORMER_MODEL_DIR=/tmp/audio-separator-models \
OSCILI_BS_ROFORMER_ONNX="$PWD/tools/checkpoints/BS-Roformer-SW.onnx" \
RUSTFLAGS="-Z threads=22" cargo +nightly test -p oscili-process --no-default-features --lib \
  separation::tests::matches_python_audio_separator_on_bumper -- --ignored --exact --nocapture
```

The test invokes uv for the Python reference. Set `OSCILI_SEPARATOR_PYTHON` to
reuse an interpreter with the converter's installed dependencies.

### ONNX Runtime execution providers

All native ONNX models in `oscili-process` use the same defaults in the CLI
and library. On macOS, the order is **CoreML → CPU**. The prebuilt ONNX Runtime
for macOS targets Apple silicon. [CoreML execution provider](https://onnxruntime.ai/docs/execution-providers/CoreML-ExecutionProvider.html) · [Prebuilt ONNX Runtime targets](https://github.com/pykeio/ort/blob/v2.0.0-rc.15/ort-sys/build/download/dist.tsv)

Supported Linux and Windows builds try **CUDA → OpenVINO → CPU**. CUDA
requires a compatible driver, CUDA, and cuDNN. It runs in FP32 with TF32
disabled. [CUDA execution provider requirements](https://onnxruntime.ai/docs/execution-providers/CUDA-ExecutionProvider.html)

Automatic inference sends the requested ONNX graph to CUDA. OpenVINO, CoreML,
and CPU use the same filename in the adjacent `baseline-pre-cuda/` directory
when that copy exists. For example, the CPU fallback for
`tools/checkpoints/songformer.onnx` is
`tools/checkpoints/baseline-pre-cuda/songformer.onnx`. Keep each graph's
external weights beside that graph. If the baseline copy is absent, the
other providers open the requested graph.

If a provider cannot open or validate its graph, Oscili tries the next
provider. If an accelerator returns an inference error, Oscili retries the
failed chunk with the next available provider and reuses the replacement
session. Explicit CPU loaders open the exact path passed by the caller.

To enable OpenVINO, set `OSCILI_OPENVINO_EP` to the standalone plugin library
from the OpenVINO EP package. Keep the package's runtime libraries alongside the
plugin. Oscili also looks beside the executable for
`libonnxruntime_providers_openvino_plugin.so` on Linux or
`onnxruntime_providers_openvino_plugin.dll` on Windows. OpenVINO prefers a GPU
over a CPU and requests FP32 inference. `--threads` sets the CPU thread count.
[OpenVINO plugin setup](https://github.com/onnxruntime/onnxruntime-ep-openvino/blob/main/docs/QuickStart.md)

## Render the loudest stems

[`tools/render_loudest_stems.py`](tools/render_loudest_stems.py) creates an audio
mix containing only the two stems selected by the processed MIDI's `loudest`
markers at each moment. Run `process` first to generate the markers and cached
stem audio, then run:

```sh
uv run --project tools --locked python tools/render_loudest_stems.py songs/song/song.flac
# Explicit MIDI and output paths:
uv run --project tools --locked python tools/render_loudest_stems.py path/to/song.flac songs/song/song.mid --output path/to/loudest.wav
```

The optional MIDI argument defaults to a same-basename companion beside the
song (`.mid`, `.midi`, `.MID`, then `.MIDI`). Stem audio defaults to the MIDI's
directory; `--stems-dir PATH` overrides it. Files must use the processing cache
names `<song>_(<stem>)_BS-Roformer-SW` with a WAV, FLAC, MP3, or Ogg extension.
Only stems appearing in the selections need to exist, with one audio file per
selected stem. The generated instrument track names identify piano, guitar,
other and bass, independently of track order or MIDI channels. The renderer also
recognizes vocal selections in older MIDI; reprocess those songs to exclude vocals.

Each simultaneous pair replaces the previous pair, starting at tick zero and
lasting until the next pair or the song's end. Drums are excluded. Switching
uses the MIDI's complete tempo map (or SMPTE clock), rounded to the nearest
audio sample, without crossfades. Notes and SongFormer markers do not gate the
audio. Missing or malformed `loudest` markers report an error; older companions
need reprocessing.

The default output is `<song>.loudest.wav` beside the MIDI, a 32-bit floating-point
WAV retaining the stems' original gains, including summed peaks above full scale.
The mix keeps the input song's sample rate, channel count, leading silence and
full duration. Stems are resampled as needed; mono/stereo conversion follows the
song's layout. Shorter stems are padded with silence and longer stems truncated.
The tool holds the mix and one decoded stem in memory. It uses the existing
NumPy, SoundFile and SciPy dependencies without running inference. Successful
writes atomically replace the output; errors leave an existing output untouched.
The song, MIDI and cached stem files are protected from being overwritten.

```sh
uv run --project tools --locked python -m unittest discover -s tools -p 'test_render_loudest_stems.py'
```

## Song segment markers

The processing pipeline writes SongFormer labels such as `intro`, `verse`,
and `chorus` as standard MIDI Marker events
(`FF 06`). It puts each marker at its section's start in the
`Oscili SongFormer segments` track. Playback uses those markers to trigger scene
transitions. The standalone `sections` command outputs the labels and time
ranges as JSON. [Analyze song sections with ONNX Runtime](#analyze-song-sections-with-onnx-runtime).

## Geometric visuals

The default idle scene shows the dancer against a black background.

Background notes are moving pitch regions. Turn off **Settings → Background →
Enable background note segments** to stop spawning new regions. Existing regions
finish their travel and fade normally; re-enabling applies to future notes.

The 12 source regions are ordered **C, C♯, D, D♯, E, F, F♯, G, G♯, A, A♯, B**.
Landscape and square windows use vertical strips ordered left to right. Automatic
layout uses horizontal strips when the window is taller than it is wide, with C
at the bottom and B at the top. Settings can force either layout or adjust the
aspect threshold. These source regions are positions, with no persistent strips,
divider lines or labels.

Each note-on from a currently dominant melodic track (selected by the latest
simultaneous `loudest` markers) creates an independent moving region at its pitch
class (`MIDI key % 12`) when its original MIDI duration meets **Settings → Background
→ Minimum note duration**. The default minimum is **0.2 seconds**, adjustable from
`0`–`60` seconds; zero allows every positive duration. The threshold includes notes
exactly at the minimum and is checked before the travel multiplier. Changes apply
to new notes. Shorter notes, notes without a finite, positive matching MIDI duration,
drums, note-offs and unselected tracks are skipped.
Selection is checked at the note's original onset, so a slow frame does not apply
a later track selection to older notes. Repeated and simultaneous notes remain
independent.

All notes use the current palette's first hue and saturation with **10% OKHSL
source lightness** and start at **100% opacity**.
**Settings → Background → Note lightness** adjusts this initial lightness live
from 0%–100%, before applying the overlap brightness boost.
An isolated note retains its source color. Each additional overlapping note adds
**10 percentage points of Oklab lightness** at full opacity by default: two notes add `0.10` to
Oklab L, three add `0.20`, and so on. **Settings → Background → Overlap brightness
boost** adjusts this increment live from `0`–`100`; zero disables overlap
brightening. The Oklab color axes stay fixed until RGB gamut clipping, and lightness
caps at 100% (white). The real background defaults to **`#000000`** and remains
visible between notes and through fading notes. Background color edits do not
affect the notes' source colors. Fading notes gradually reduce their contribution
to overlap brightening.

**Settings → Background → Edge brightness boost** adds extra Oklab lightness to
the **short ends**: top and bottom in landscape, left and right in portrait.
The default is **10 percentage points**, adjustable live from `0`–`100`; zero
disables the boost. **Edge brightness coverage** sets the total percentage of
the note covered by the inward falloff. It defaults to **50% total**: **25% from
each short end**, leaving the middle half at its usual lightness. Coverage is
adjustable live from `0%`–`100%`; zero disables the effect, while 100% lets the
two falloffs meet at the center. The long sides keep their usual lightness.
Edge and overlap boosts add
together before color conversion and use the note's existing opacity fade.

**Settings → Background → Fade-out duration** controls a linear fade from full
opacity at note onset to zero, defaulting to **1 beat**. The range is `0`–`64`
beats; zero disables fading. Each note captures its fade duration when it spawns.
The fade follows the full MIDI tempo map, including tempo changes, and freezes
with playback. A note disappears when it finishes fading or traveling offscreen,
whichever happens first.

With the default direction split, **C, C♯, D, D♯, E, F** move right in landscape
and up in portrait; **F♯, G, G♯, A, A♯, B** move left or down. Each rectangle spans
the screen's cross axis and one-twelfth of the pitch axis. Its path starts at the
source region and reaches fully offscreen after the original MIDI note duration multiplied by
**Settings → Background → Travel duration multiplier**. The default is **4.0×**:
a one-second note has a four-second travel path. The range is `0.001×`–`64×`; changes
apply to new notes, while active notes retain their captured travel duration.
**Movement easing** defaults to **Quadratic out** and applies live without resetting
clocks. Travel time is independent of MIDI tempo changes. Resizing and orientation
changes preserve each note's travel phase.

Moving regions freeze with the audio source during pauses, finish their travel after
playback ends, and clear on seek or replacement. They draw behind the dancer and
foreground shapes and share scene bloom. MIDI without `loudest` markers and
audio-only songs leave the background at its selected idle color.

With the default bass cutoff, each melodic note below MIDI key 48 / C3 launches a circle from
a point along the line from screen center toward the dancer's interpolated beat target. Drum outlines
use that same point. Each shape captures its spawn position and expands around that fixed
origin while the dancer continues moving. The target follows the dancer's scale,
tempo, playback speed, pauses and seeks, including while the dancer is hidden.
Note effects sample the target at each note's original onset through the full
MIDI tempo map, so ring bursts and triangle arrivals share the same hit position,
including notes caught up after a delayed frame. The red guide shows the current
displayed dance target.
In **Settings → Note shapes**, **Ring spawn distance** controls the position along
that line: **0%** is screen center, **100%** is the dancer's point, and the default
**50%** is halfway between them. It applies live to new bass/drum rings.
This percentage applies when the circle lock is off.
Enable **Lock spawn point to circle** to place the origin at the intersection of
the line toward the dancer and a circle centered on screen. **Spawn circle radius**
sets its radius in logical pixels, from **0–2048 px**, default **100 px**.
The lock defaults to on. While locked, the radius controls the distance; the
percentage slider is disabled and its value is retained for unlocking.
**Show ring spawn point** draws a red dot at the current origin and the full
red line toward the dancer's point. With the circle lock enabled, it also shows
the circle and extends the line when needed to reach the intersection. The circle
shares the cached Lyon mesh renderer used by bass rings and drum polygons;
radius edits scale the mesh while its red stroke stays 2 logical pixels wide.
The line remains visible at 0% and 100%. This defaults to off. These settings reset with Note shapes
or the global reset.
Percussion hits on MIDI channel 10 select expanding regular polygons
with 3–9 sides, assigned in ascending MIDI-pitch order:

| MIDI key | Drum | Shape |
| --- | --- | --- |
| 35 | Kick | Triangle (3 sides) |
| 38 | Snare | Square (4 sides) |
| 42 | Closed hi-hat | Pentagon (5 sides) |
| 46 | Open hi-hat | Hexagon (6 sides) |
| 47 | Tom | Heptagon (7 sides) |
| 49 | Cymbal/crash | Octagon (8 sides) |
| 51 | Ride cymbal | Nonagon (9 sides) |
| Any other key | Fallback | Heart |

The same drum pitch always selects the same shape across songs. Each drum shape
gets its own random rotation at spawn and keeps that orientation as it expands.
All outlines share a common outer radius. Unrecognized drum pitches use Heart;
low melodic notes keep their circles. **Circle / heart segments** in Note shapes
controls curved outline detail, with a minimum of 32 segments for hearts.

Bass and drum shapes use velocity for brightness. Their expansion distance is
independent of velocity: the starting radius is 9.5% of the shorter window
dimension, and the target defaults to half the window diagonal.
**Settings → Note shapes → Bass end fraction of diagonal** controls that target.
The target is at least the **Minimum bass retirement radius** (default **300 logical
pixels**), half the shorter window dimension, and the starting radius.
Sizing controls and resizing update active shapes without restarting their timing.
Expansion, stroke taper and fading use the same window-size distances as rings
spawned at screen center. Off-center rings continue expanding past nearby edges
with the same lifetime as centered rings.

Bass and drum rings start with a thick stroke and thin linearly as they expand.
**Settings → Note shapes → Bass / drum maximum stroke** sets the starting width
(default **18 logical pixels**), and **Bass / drum minimum stroke** sets the final
width (default **4 logical pixels**). **Minimum stroke reached by** selects
1%–100% of the travel from the ring's starting radius to half the shorter window dimension.
The default **100%** reaches the minimum at that edge; **50%** reaches it halfway
through that travel. The width stays at the minimum afterward, including during
the rest of expansion and fading. Width controls and resizing apply live.
Later notes do not retrigger the taper or widen existing rings. Chords launch one
shape per note, each retaining its own expansion, color and rotation.

Incoming triangles, diamonds, bass circles and drum shapes use cached Lyon outline meshes.
Outgoing triangles retain a closed outline and render their deforming strokes
analytically on a shared quad. This keeps logical-pixel stroke widths consistent
while the base widens and the nose flattens or passes through it. Growth, motion,
colors and stroke animation reuse the same geometry.

Settings → Note shapes has independent **Outgoing growth easing** and **Outgoing
movement easing** controls, both defaulting to Bevy's `CircularOut`. Growth drives
both changes together: the base corners spread apart, while the nose retracts
toward their base plane. The base stays perpendicular to the original heading.
Movement continues along that heading past the captured hit point toward the opposite edge.

**Push nose past base** is off by default, so the nose flattens toward the base.
Enable it to continue through the base into an inward point. **Nose depth past
base** controls the final depth, from **0–2×** the triangle's initial nose-to-base
distance; the default is **0.5×**. Both settings apply live, and retraction always
follows the same growth curve as the widening base.

**Outgoing travel duration** defaults to **3.4 visual beats**, independent of the
triangle's one-beat approach. The outgoing phase captures that duration, its
hit position, heading and its initial size. Duration edits apply to new phases;
curve and nose edits apply live. **Outgoing base span / window diagonal** defaults
to 1; the base never shrinks below its original width. The travel endpoint accounts
for the retracted nose, stroke joins and **Outgoing exit margin** (24 logical pixels),
so the entire shape clears the screen before it retires.

Bass/drum outlines retain their own **Bass / drum expansion easing** control,
defaulting to `CircularOut`, and a 6.3-beat expansion duration. Progress uses the
musical beats elapsed since the note onset divided by the phase's captured beat
count, followed by its easing curves. Tempo changes continuously affect deformation
and movement. At a steady 120 BPM, a 3.4-beat outgoing phase lasts 1.7 seconds.

**Outgoing starting stroke** and **Outgoing ending stroke** independently set the
width at the center and at the end of travel. Both default to **2 logical pixels**
and allow **0.5–40 px**. Width follows movement progress, so the triangle can thin
or thicken as it crosses the screen. Both controls apply live without restarting
travel. Incoming triangles and diamonds share the **Triangle / diamond stroke** control.
Active effects retain a shared copy of the song's tempo map, so final effects
continue correctly after completion using real-time advancement and the map's
final tempo. Pausing freezes their audio source position and musical progress.
**Fade begins** and **Fade gone by** use fractions of the distance from screen center
to the nearest window edge, defaulting to **75%/95%**, at every spawn distance. Both thresholds account for
half the current stroke width plus **Additional fade stroke margin** (default
**2 logical pixels**). The fade end extends as needed so a ring reaches both the
window edge and its minimum retirement radius before disappearing. Fade depends
on the current radius; fade controls and resizing apply live.
Rings retire when their radius reaches the faded-out threshold.
Growth and movement clamp at their endpoints; completed outgoing shapes retire at their
captured duration deadline.

Other note-ons launch outline triangles from the left or right half of the screen
perimeter. Each half includes its vertical edge and the matching halves of the
top and bottom edges.
Successive triangles alternate **left, right, left, right**, starting on the left
for each new song. Simultaneous notes alternate individually, and section changes,
pausing and seeking preserve the sequence. Bass/drum approaches do not consume a turn.

Position uses the pitch's **percentile across the full SongFormer segment**, shared
by both halves. The distribution counts all nonzero-velocity note-ons across all
tracks, including bass and drums. Repeated pitches contribute once per note-on;
velocity does not weight the distribution. Equal pitches share their average rank,
rescaled so the segment's lowest pitch starts at bottom center and highest at top
center. Percentile measures distance along the chosen half-perimeter: from bottom
center, around its bottom corner, up the side and around its top corner to top
center. The midpoint stays at the middle of the vertical edge. Edge distances use
logical pixels, so wider windows allocate more of the range to the top/bottom
edges. This spreads dense pitch ranges over more perimeter instead of spacing by
semitone distance. Empty or single-pitch segments use the side's midpoint. Note
colors use the track gradient described below.

The distribution comes from the segment containing the note's onset, even when
its triangle launches before that segment begins. Repeated section labels still
start new distributions; without section markers, the whole song shares one.
Resizing recalculates the point along the same half-perimeter, retaining the pitch
percentile and arrival deadline, including in portrait windows.

Each starts **one musical beat before its note**, with the launch
timestamp calculated through the tempo map. **Settings → Note shapes → Incoming
movement easing** controls its approach progress and defaults to **Linear**.
Edits apply live, while the one-beat approach keeps its original note-onset
arrival deadline. Before launch, the animation calculates where the ring spawn
point will be at that note's onset, including tempo changes and the dance loop.
The triangle aims at that predicted point, using the selected percentage distance
or circle intersection. Resizing and spawn-setting edits update its incoming
destination while preserving the note's deadline.
It then continues past the captured hit position while its base expands and its
nose retracts, keeping its connected triangle outline. Its hit position, heading
and initial size remain fixed through later resizing,
while the target base span and exit distance follow the viewport.
Note-offs do not interrupt the outgoing animation.

**Settings → Note shapes → Enable diamonds** restores the expanding center-hit
diamonds and is **off by default**. Each non-bass, non-drum note spawns a centered,
axis-aligned diamond at note onset, independently
of the incoming/outgoing triangle toggles. Diamonds expand from **16 px** to
**(window width + height) / 2 + 24 px**, using **CircularOut** easing over
**3.4 musical beats**. Their duration, easing, starting radius, end fraction and
edge margin are editable. They share the **Triangle / diamond stroke** control
and the note's track color and velocity brightness. Disabled diamonds do not spawn.
Existing diamonds finish normally; re-enabling applies to future note onsets.
They freeze on pause, finish after audio completion and clear on seek or song replacement.

**Settings → Note shapes → Enable triangles** and **Enable outgoing triangles**
control spawning for the two phases independently; both default to enabled.
Turning off triangles skips new incoming flights while enabled outgoing animations
still start at each note's onset, without an invisible incoming entity. Turning off
outgoing triangles skips new outgoing phases at onset. Existing phases finish normally,
and re-enabling applies to future launches or onsets. Bass circles
and all drum shapes have a separate **Enable bass rings** toggle in the same
category, including triangular drum outlines. It defaults to enabled; turning it off
skips new bass/drum outlines while existing ones finish normally. Re-enabling applies
to future hits. Dancer bass flashes continue independently.

During `process`, the native Beat This! implementation runs the `final0` model
on the full, untrimmed audio. The CPU DBN decoder uses a 105 BPM minimum, which
its 20 ms frame grid rounds to a slowest representable tempo of about 107.1 BPM.
Peak correction is disabled to keep intervals within the tempo bounds. Quiet
frames are retained to avoid gaps. Inference errors and invalid beat grids
preserve the previous merged MIDI.

The standalone `beats` command outputs beat and downbeat timestamps.
[Track beats with ONNX Runtime](#track-beats-with-onnx-runtime).

Playback follows every companion MIDI tempo change. Note approaches span one
musical beat through the tempo map; the dancer, scene wipes, expanding shapes
integrate beats across changes, including frame hitches.
In-flight triangles keep their arrival deadlines. The bottom toolbar has no BPM adjustment.
Audio-only songs use 120 BPM.

Click the fullscreen icon at the top right of the toolbar on desktop or in the
browser. Both toolbars and any open Settings panel hide while fullscreen is
active. Press **Esc** to exit fullscreen and bring them back.

Playback includes enough visual lead-in for early notes, allowing even notes at time zero to travel in for a full beat. The lead-in uses a real-time deadline at the selected playback speed, and the animations then follow the shared playback clock, corrected against Bevy's `AudioSink::position()` in source-song seconds, with arrivals resolved on rendering frames. Final outgoing triangles finish their travel and bass circles finish expanding after audio completion; selecting another song clears the previous scene.

Replaying or replacing a song starts its visuals from the beginning with a fresh
Bevy audio sink. Finished-song replay reuses the loaded audio asset. MIDI and
dancer updates consume the same shared clock in original song seconds, with
rate/seek anchors preserving the audio input through speed changes and seeking.
Seeks reset the shared clock at the acknowledged destination; replacing or
replaying a song discards its previous clock history.

Pausing freezes the note shapes, moving background notes, scene transitions and dancer,
including the dancer's bass brightness effect. Resuming continues from the same
playhead without replaying MIDI events. A pause during the visual lead-in also
holds the audio start; resuming completes the remaining lead-in first.

Every successfully loaded song shuffles these ten palettes and starts with the
first palette in its shuffled order. Stage transitions visit each palette once
before repeating that order for the rest of the song. Loading or replaying a
song creates a fresh shuffle; pausing and resuming keep the current order.
By default, the shuffle keeps visually similar palettes apart, including the transition
from the last palette back to the first. It compares the three matching color
roles in Oklab, weighting the background/dancer color at 50% and each note color
at 25%. `palettes.minimum_distance` in `VisualSettings` controls the minimum
separation (default `0.22`). Colors and distance weights are editable in
Settings → Palettes. Color edits apply live; revised distance rules apply when
the next song loads, preserving the current song's order.
Every palette still appears once per cycle. If
future palette or threshold edits make that separation impossible, the shuffle
uses the largest feasible distance below the target.

| Palette | Background / dancer | Color 2 / first track | Color 3 / last track |
| --- | --- | --- | --- |
| Neon | Cyan `#00E5FF` | Hot pink `#FF4FA3` | Gold `#FFD166` |
| Aurora | Mint `#5CFFD1` | Violet `#B388FF` | Coral `#FF7D7D` |
| Electric | Lime `#C5FF3D` | Purple `#AA77FF` | Sky `#4DCAFF` |
| Sunset | Orange `#FF963D` | Rose `#FF5C93` | Periwinkle `#9995FF` |
| Arcade | Red `#FF4D5E` | Green `#56F58C` | Blue `#5C9DFF` |
| Tropical | Turquoise `#32E6C4` | Tangerine `#FF9B54` | Orchid `#E18CFF` |
| Jewel | Emerald `#40E8A0` | Sapphire `#669FFF` | Amber `#FFCC66` |
| Candy | Pink `#FF8ED4` | Aqua `#76E4FF` | Lemon `#FFF080` |
| Cosmic | Lavender `#BD9BFF` | Ice `#8CF2FF` | Peach `#FFB38A` |
| Flame & ice | Scarlet `#FF5A4F` | Cyan `#47DEFF` | Ivory `#FFF1CE` |

Before any song is loaded, the idle palette defaults to Neon and can be changed
in Settings → Palettes. Audio-only songs also start
with a shuffled palette. The dancer's baseline is the complete first color;
background regions use its hue and saturation with the shared note lightness
and musical fade described above. Incoming/outgoing triangles and expanding bass/drum
shapes interpolate between colors two and three in **Oklab**, using the MIDI
track that supplied each note. Note-bearing tracks are ordered by their original
MIDI track index, excluding empty and metadata-only tracks. The first uses color
two, the last uses color three, and intermediate tracks are spaced evenly using
`track_rank / (note_track_count - 1)`. For example, three note-bearing tracks
select blends of 0, 0.5 and 1, even if metadata tracks separate them in the file.
Drum tracks participate in the same gradient. All pitches and channels within a
track share its blend. Blend positions stay fixed across SongFormer sections,
pausing, seeking and playback completion.
The track mapping is precomputed when MIDI loads, using finite-time,
nonzero-velocity note-ons across the whole song. Songs with one note-bearing
track use **Settings → Note shapes → Single-track color blend**, defaulting to
the midpoint; this setting also covers unavailable track mappings. Each shape
retains its track blend through palette changes and after playback ends.
After interpolation and conversion to linear RGB, `velocity / 127`, multiplied
by the configurable note-brightness gain (default 1), scales all
three channels. This scales relative luminance without changing chromaticity
or stroke opacity: higher velocities are brighter, and velocity 127 uses the
full palette blend. Bass/drum expansion distance is independent of velocity.
Expansion fading controls alpha separately.
Palette changes recolor active shapes using each note's captured track blend and
velocity while preserving motion, fading and stroke width.
Default palette colors live in [`oscili.toml`](oscili.toml);
[`src/scene_theme.rs`](src/scene_theme.rs) resolves them during playback.

The first non-silent SongFormer label establishes the song's stage. Each later
change to a different label triggers a large, bright star using color 2 of the
outgoing palette. It retains that palette's identity through both fades,
including after the palette switches. Editing its second color updates the
active wipe too. Queued transitions
use the palette revealed by the preceding wipe. The star fades in as it grows
over the scene. At full coverage it reaches full opacity, the palette
switches, and the star fades out to reveal it. Repeated labels and
`silent`/`silence` labels do not trigger a wipe;
silence does not reset the last stage. Labels are compared without case or
surrounding whitespace. `transitions.wipe_beats` in `VisualSettings` sets the
complete transition's duration, defaulting to 2 visual beats. Progress follows the shared playback clock, using the current
MIDI tempo map. Tempo changes adjust an active transition's speed without jumping its progress; pausing
freezes it. By default, growth and fade-in occupy the first 55% of the transition,
followed by the covering fade-out. Both opacity changes use smoothstep easing.
With default brightness settings, the star scales its outgoing linear color
by 0.5 to leave room for additive bloom; its brightness smoothly rises to the 4× HDR peak only above
90% opacity, then recedes on fade-out. This preserves visible transparency
before full coverage.
Rapid transitions queue; slow frames catch up without replaying expired wipes.
Only markers in the dedicated `Oscili SongFormer segments` track trigger stage
changes. Songs without these markers keep their shuffled starting palette.

Open **Settings** in the top toolbar for a resizable window with scrollable
Playback, Background, Note shapes, Dancer, Palettes, Transitions and
Rendering categories. The controls expose visual timing, dimensions, easing,
brightness, palette colors and rendering quality, retaining the defaults described
above. Fields show their units and enforce valid ranges.

The complete [`oscili.toml`](oscili.toml) beside `Cargo.toml` supplies the built-in
defaults for every setting. `build.rs` uses `databake` to turn that file into typed
Rust values at compile time; the executable needs no external file for defaults.
The settings model is shared in [`src/settings/model.rs`](src/settings/model.rs)
and included by the build script, so fields and enum variants are defined once.
Edit the file and rebuild to change defaults, including category resets and
**Restore palette colors**. Cargo regenerates the defaults when the file changes.
The build requires the file and every setting; malformed TOML, unknown fields,
invalid types and enum variants fail the build. Runtime overrides may omit fields
and inherit these compiled defaults.

Appearance edits apply to active visuals without resetting their phase, placement
or rotation. Timing edits apply to new animation phases: existing moving regions,
expanding shapes, dancer flashes and active wipes retain their
captured beat counts or second-based timings. Active beat-based effects continue
to follow MIDI tempo changes. Bass classification applies to new notes. Bass/drum
sizing controls apply live, independently of velocity. Fade start/end default to
75%/95% of half the shorter window dimension, accounting for the stroke margin,
with that centered reference distance and the minimum retirement radius extending
the fade end at every spawn distance.
Circle / heart resolution edits rebuild active curved geometry while
preserving its color and opacity.

**Reset category** restores only that category, and **Reset all settings** restores
every category, including edited palette colors and the Dancer Full outline
setting. Launch with `--config FILE` to select a TOML settings file for native
playback or `render`; the option works before or after the subcommand. For example:

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug" -- --config show.toml
```

An explicit file must exist and pass validation; errors stop startup. Relative
paths resolve from the working directory without changing it. **Save settings**
writes every category back to the selected file, replacing its previous contents.
Without `--config`, Oscili loads and saves `oscili.toml` in the working directory.
A missing default file uses built-in defaults; an unreadable or invalid default
file reports an error and uses defaults. Fields omitted from either TOML file use
their built-in defaults, including fields added by future versions.
Edits and resets apply immediately; click **Save settings** to keep them for the
next launch. Save results appear below the buttons. Use the same `--config` option
or launch directory to reuse the file. To use only compiled defaults, run the built
executable from a directory without an override file. Keep the repository's
`oscili.toml` for builds; saving there also changes the defaults source for the next build.

**Settings → Rendering → Bloom amount** adjusts the glow across the entire scene: the
background and pitch regions, every note shape, star wipe and the
animated dancer. The default is 50%; 0% disables the glow, and values up to 100%
give a stronger effect. One HDR camera draws the background, dancer, notes, guides
and star wipe in order, then applies bloom once. The toolbar is drawn afterward
and stays crisp; the dancer stays behind the note geometry. HDR stays enabled at
0%, and the configured background color is included in the scene bloom. Moving
notes add Oklab lightness where they overlap, while uncovered areas retain the
real background. Bloom amount zero also suppresses
low-frequency boost. Supported MSAA choices and tone mapping apply to the scene
camera. `None` keeps the default full passthrough; `Linear` applies color grading and dithering without a
tone curve. Presentation uses `AutoVsync` with platform fallback; redraw modes can
be continuous or reactive.

All artwork shares one view and depth attachment. Drawing order places pitch
regions at Z = -2, the dancer at -1, note shapes at 0, spawn guides at 8–10,
and the star wipe at 100. Render layers remain available for visibility filtering.
Overlapping note shapes keep a fixed draw order for their lifetimes, including
during expansion, fading and palette changes.
Note geometry only uploads again when its tessellation width or circle/heart
resolution changes. Tapering bass/drum widths, colors and absolute fade opacity
update material uniforms. Outline synchronization skips unchanged notes, and
diamonds retain their RGB until the palette, track blend or settings change.

The background compositor sweeps note overlaps on the CPU and renders the resulting
spans in one instanced draw. Each span uses one procedural quad and a 16-byte
instance record. A vertex/fragment shader calculates the existing stepped short-end
brightness profile and Oklab color, replacing up to 129 band sprites per span.
Scratch vectors and GPU buffers retain their capacity; unchanged frames reuse the
uploaded spans and uniforms. Seeking and finished notes clear the active instance
count, so retained buffer capacity cannot leave stale artwork. Disabling background
spawning lets existing notes finish.

Before the scene camera, a shader-free window clear keeps Vulkan presentation
valid while Bevy 0.20's output pipelines compile at startup or after resizing.
The clear is explicitly ordered before camera rendering, including with parallel schedules.
This avoids undefined-image-layout and already-signaled acquire-semaphore errors.

On Linux, an optional GPU regression test opens a temporary verification window,
captures bloom at 0%, 50% and 100%, resizes it, and closes automatically. It checks
that glow spreads beyond a background region, the star grows to cover the
scene, and the palette changes from Neon to Aurora while the toolbar stays crisp.
It also switches antialiasing, tone mapping and frame scheduling live, verifies
background-color edits, and captures the Background, Palettes and Rendering settings.
It checks the Oklab overlap lightness boost, a note halfway through its fade,
and brighter short ends in both layouts with zero disabling the boost. Probes
check that the configured coverage reaches farther inward. Additional captures
hide the UI to expose the top and bottom screen edges. It also checks
independent moving regions traveling in
opposite directions, their uniform source lightness, full cross-viewport coverage,
pitch-region width through resizing, and bloom. It switches to portrait to check C at the bottom, B at the
top, up/down movement, and then returns to landscape:

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly test --offline --features "bevy/dynamic_linking bevy/debug" background::tests::gpu::scene_bloom_includes_segments_keeps_toolbar_crisp_and_survives_resize -- --ignored --exact --nocapture
```

Screenshots are saved under a temporary `oscili-bloom-smoke-*` directory, or
`OSCILI_RENDER_SMOKE_DIR` when set. This test requires a native display and GPU.
If a Wayland tiling compositor refuses the test's resize request, run the command
with `env -u WAYLAND_DISPLAY` to use X11/XWayland for the resize verification.

The optional `note_outline::tests::native_closed_meshes_keep_sharp_uniform_corners_and_fixed_strokes_through_expansion`
test uses the same nightly flags and `-- --ignored --exact --nocapture`. It draws
every note shape, measures translucent corner coverage and fixed stroke widths
through expansion and width edits, verifies widening triangles, nose inversion and stroke widths,
checks tessellation reuse, and captures bloom
and portrait resizing under a temporary `oscili-note-meshes-*` directory.

For deterministic background shader and diamond color captures, run
`background::visual_regression::native_pool_and_color_cache_reference_frames`
with the same nightly flags and `-- --ignored --exact --nocapture`.
Set `OSCILI_VISUAL_CAPTURE_DIR` to choose the output directory. Its 25 frames
freeze the source clock and omit the toolbar while exercising dense/sparse note
reuse, clearing, live palette and edge edits, portrait resizing, note-spawn toggles,
diamond colors, completion, a temporary primary-window gap, and 0%/50%/100% bloom.
It also checks that spans share one draw and frozen frames do not upload buffers again.
The same harness can capture the original source for a full pixel comparison
using the same GPU, display backend and scale.

`background::visual_regression::native_background_cost_profile` isolates background
cost at 1280×720 with empty, single-note, overlapping and separate-note scenes,
edge brightness on/off, and bloom on/off. Run it with the same nightly flags and
`-- --ignored --exact --nocapture`. It reports active instances, average FPS,
frame time, main schedule time and compositor time. Compare runs on the same GPU
and display backend; the test excludes a one-second warmup for each scene.

## Outline dancer

The centered dancer is a vector animation baked from
[`anime-dancing.gif`](assets/animations/anime-dancing/anime-dancing.gif). The baked
[`assets/animations/anime-dancer.json`](assets/animations/anime-dancer.json) contains all
86 source frames at their original timestamps (one every 90 ms, 7.74 seconds total).
Each version-4 keyframe stores a closed silhouette, open interior strokes for hair,
face, clothes and hands, and a normalized `beat_target` point. The target is linearly
interpolated with the same frame pair and fraction as the dancer, including the loop
seam, and determines the origin of new bass/drum shapes.
A fixed coordinate system preserves the original movement; the
cream background and disconnected corner watermark are excluded.

Turn off **Settings → Dancer → Enable dancer** to hide it. This defaults to enabled;
the animation and bass flashes stay in sync while hidden, so re-enabling resumes
drawing the current pose without restarting the dance.

By default, the dancer scales with the window while preserving its proportions.
It fits within 72% of the window height and 86% of the window width before applying
`dancer.min_height` in `VisualSettings`, currently 400 logical pixels.
These fit and minimum-height values are editable in Settings → Dancer.
Smaller windows keep that minimum size, so the dancer may extend beyond the viewport.

By default, only the outer silhouette is visible. Enable **Settings → Dancer →
Full outline** to add the hair, face, clothing and hand strokes. The dancer uses the
current palette's first color as its baseline. Bass note-ons (including drum
hits on MIDI channel 10) briefly raise its OKHSL lightness toward white using
80% of the available headroom at maximum velocity, retaining hue and saturation,
then fade back to the palette color with a 0.23-second exponential decay scale.

The animation is interpolated on every application frame. The authoring tool uses
optical flow and ordered contour matching to pair neighboring silhouettes, including
the last pose back to the first. Interior strokes follow the video motion and blend
across occlusions. This permits smooth movement between all 86 original poses without
requiring matching vertex counts in the source drawings. Each transition also stores
fixed ribbon vertices, neighboring-point references, and triangle indices. The app
uploads the matched points as an integer texture and caches the meshes once. A vertex shader interpolates
the centerlines and expands them into strokes with a fixed logical-pixel width.
Open strokes have flat caps, closed strokes join across their seam, and sharp
corners use bounded miters. Coincident points at transition endpoints are skipped
when calculating stroke directions. Interior strokes retain their incoming/outgoing
fades. Full outline selects a cached detailed mesh; the default silhouette skips
interior geometry. Animation, width, sizing and color changes reuse the baked
geometry and point texture. The dancer's depth keeps it behind note
shapes and the toolbar within the single scene camera.

No video decoder or image-processing library runs in the engine; the baked asset is
embedded into the executable. Interpolation evaluates on the GPU from the baked vector
correspondence on each frame. The dancer has no separate clock smoothing: its
musical phase follows the same playback clock as note shapes, moving regions and
scene wipes. Native playback smooths the clock once for all consumers; export
uses exact frame time without prediction or correction.

The source dance is **120 BPM**. Playback speed follows the local MIDI tempo
relative to 120 BPM. The loop lasts 7.74 seconds at its original speed. Dance
phase integrates musical beats from the audio source playhead and the complete tempo
map, catching up across tempo changes and slow frames without jumping. It freezes
during preroll/pauses, resets for a new song, and holds its last pose at completion.
Audio-only songs animate at the 120 BPM fallback.

To regenerate the vector asset, install the offline authoring dependencies and run:

```sh
uv sync --project tools --locked
uv run --project tools python tools/extract_dance.py assets/animations/anime-dancing/anime-dancing.gif \
  assets/animations/anime-dancer.json --source-bpm 120 \
  --beat-targets-dir assets/animations/anime-dancing --preview-dir /tmp/dance-preview
```

The extraction tool also requires FFmpeg's `ffprobe` on `PATH`. It traces the silhouette,
walks the interior edge graph into simplified vector strokes, bakes motion and contour
correspondence and fixed stroke connectivity for interpolation, and records the
source media's SHA-256 in the JSON.
It accepts videos and GIFs at their original timestamps. Reviewed SVG circles with
`id="beat-target"` are imported from `--beat-targets-dir`, or automatically from
the directory beside the output with the same basename. Require one annotated SVG
per source frame and matching canvas dimensions; incomplete annotations fail the bake.
Without annotations, the tool estimates targets from body motion over the coming
beat and tracks the selected point between beats. That fallback is a motion heuristic;
the reviewed dots retain the visual choices made for this dance. `beat_target_source`
records which method was used. Output is replaced only after a successful bake.
The optional preview directory contains every traced frame
with red target dots and a source/outline contact sheet for inspection.
Python, NumPy and OpenCV are only
needed for regeneration, not for `cargo run`.

## Checks

```sh
cargo fmt --check
RUSTFLAGS="-Z threads=22" cargo +nightly check --all-targets --features "bevy/dynamic_linking bevy/debug"
RUSTFLAGS="-Z threads=22" cargo +nightly test --features "bevy/dynamic_linking bevy/debug"
RUSTFLAGS="-Z threads=22" cargo +nightly clippy --all-targets --features "bevy/dynamic_linking bevy/debug"
```

Use `--no-default-features` to check the playback-only build and add `cli` to
exercise `--config` on its own. Use `-p oscili-media --features resample` for
the shared MIDI and resampling tests.

The Beat This! model is distributed under the
[MIT license](https://github.com/CPJKU/beat_this/blob/main/LICENSE).
