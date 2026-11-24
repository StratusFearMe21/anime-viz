# Working on Oscili

Oscili is a Bevy music visualizer for desktop and browser. It plays a user-selected
song, reads a same-basename MIDI companion, and synchronizes geometric note shapes
and an interpolated outline dancer to the audio. This guide covers the whole workspace.
Use the source for exact implementation details and [README.md](README.md) for
user-facing documentation. Keep both documents aligned when changing behavior.

## Build and run

- `oscili-bevy` is the default workspace member (Rust 2024). The workspace also
  contains the standalone `oscili-process` library and CLI. The default
  `processing` feature adds the Bevy `process` subcommand and its ONNX Runtime
  dependencies. The app and processor use `oscili-media` for MIDI, and enable
  its `resample` feature for offline PCM conversion.
- The default `video-export` feature adds the `render` subcommand and its direct
  dependencies. Both `video-export` and `processing` enable `cli`. The `cli`
  feature adds `clap` and global `--config` support. With `--no-default-features`,
  the app opens directly using `oscili.toml` from the working directory, with
  the built-in defaults as a fallback.
- `rust-toolchain.toml` selects **nightly**, with rustfmt and Clippy. Nightly and
  the unstable parallel compiler frontend are explicit user requirements;
  retain them.
- Use `RUSTFLAGS="-Z threads=22"` and `cargo +nightly` explicitly for running,
  checking, testing, and linting. For development, pass
  `--features "bevy/dynamic_linking bevy/debug"` as shown below. Keep both features
  opt-in; do not enable them by default in `Cargo.toml`. These commands override
  the older 16-thread rustflags in `.cargo/config.toml`; do not rely on plain
  Cargo commands or `cargo dev`.
- Bevy resolves to **0.20.1** in `Cargo.lock`; `bevy_egui` 0.43 is the matching
  UI integration. Bevy defaults are disabled; retain `2d`, `tonemapping_luts`,
  `bevy_audio`. Do not enable the unused `3d` or `ui` features. Keep
  `bevy_egui` defaults disabled and explicitly retain `manage_clipboard`,
  `open_url`, `default_fonts`, `render` and `picking`, without its `bevy_ui`
  integration. `tonemapping_luts` preserves all selectable tone mapping methods
  independently of `3d`. Enable `mp3`, `symphonia-flac`,
  `symphonia-vorbis`, and `symphonia-wav` for native audio formats.
  Native playback uses Bevy's built-in `AudioSource`, loader and Symphonia
  decoder, with `AudioPlayer` and `AudioSink`. Do not add a custom playback
  decoder, PCM source or consumed-sample counter. Use `AudioSink::position()`
  as the cursor, converting sink-time seconds to original source-song seconds
  through the current speed and rate/seek anchors. Bevy/Rodio handles device
  rate/channel conversion. Offline WAV, FLAC, MP3 and Ogg/Vorbis decoding
  calls Rodio 0.22, using its internal Symphonia backend. `oscili-process`
  detects Ogg Opus by its stream header and decodes one mono or stereo
  mapping-family-0 stream at 48 kHz with `ogg` and `rusty-opus`. Apply the
  Opus header gain, pre-skip and final granule trim to preserve the source
  timeline. Do not add a direct `symphonia` dependency.
  Offline rate conversion uses `fixed-resample`
  with a delay-compensated linear-phase FFT filter tuned toward SoXR HQ.
  Consult APIs/examples for the locked Bevy version.
- Use the normal native Bevy platform toolchain (Xcode Command Line Tools on
  macOS). Python is used by the offline model exporters, reference tools and dance
  extraction. Initialize `tools/tsumugi` when exporting the Tsumugi models.
- Development code uses optimization level 1; dependencies use level 3. Initial
  Bevy builds are slow and disk-heavy. Do not routinely clean `target`; the prior
  request to clean it was part of initial environment setup.
- The native app defaults to `WinitSettings::continuous()` and fixed `AutoVsync`, including
  when unfocused. Preserve the platform presentation fallback. All visuals are
  2D, so unused 3D and Bevy UI rendering are excluded through Cargo features.
  Do not reference or disable the absent `PbrPlugin`. Rendering settings can change
  focused/unfocused redraw policies; presentation mode is not configurable.
  The startup adapter log is the
  source of truth for GPU selection. On hybrid Linux machines, an inherited
  `MESA_VK_DEVICE_SELECT` can force integrated graphics.
- `configure_frame_schedules` defaults to Bevy's `SingleThreadedExecutor` for
  `PreUpdate`, `Update`, `PostUpdate`, and `Render` preparation. The short systems
  in this scene benefit from avoiding worker dispatch overhead. This does not
  disable the separate pipelined render thread, audio thread, async task pools,
  native offline parallel analysis, or the required parallel compiler frontend.
  On macOS/iOS, `Render` always keeps the multi-threaded executor: with
  pipelined rendering only it forwards `NonSendMarker` systems (Bevy's
  `create_surfaces`) to the main thread, and a single-threaded executor panics
  with "can only access NSView on the main thread".
  Retain system ordering and deferred-command visibility. Rebenchmark this
  choice if the scene grows substantially; the playback benchmark can restore
  the former executors with `OSCILI_BENCHMARK_PARALLEL_SCHEDULES=1`.
  Settings can switch parallel scheduling too: change main schedules in `First`
  and the render schedule during extraction, while those schedules are idle.

Run from the workspace root:

```sh
RUSTFLAGS="-Z threads=22" cargo +nightly run --features "bevy/dynamic_linking bevy/debug"
```

Checks for implementation changes:

```sh
cargo fmt --check
RUSTFLAGS="-Z threads=22" cargo +nightly check --all-targets --features "bevy/dynamic_linking bevy/debug"
RUSTFLAGS="-Z threads=22" cargo +nightly test --features "bevy/dynamic_linking bevy/debug"
RUSTFLAGS="-Z threads=22" cargo +nightly clippy --all-targets --features "bevy/dynamic_linking bevy/debug"
# Optimized executable:
cargo build --release
```

Use `--no-default-features` to check playback without the CLI, or add `cli`
to check `--config` on its own.
Use `--offline` when the dependencies are cached; omit it when fetching missing
dependencies intentionally. Add `--workspace` for workspace-wide checks, and keep `Cargo.lock` changes intentional. Documentation-only edits
do not need a Bevy rebuild.

Use `rustup target add --toolchain nightly wasm32-unknown-unknown` to add the
browser target. `RUSTFLAGS="-Z threads=22" trunk serve` runs Oscili on localhost,
and `RUSTFLAGS="-Z threads=22" trunk build --release` writes `dist/web/` for
static hosting. The Trunk entry point selects `oscili-bevy` with default Cargo
features off, using Bevy's WebGL2 backend on Wasm. The scene's
shaders, dancer clip and default settings are embedded in the Wasm bundle.
Trunk compresses the release bundle and its loader decompresses it in the
browser. Serve via HTTPS when deploying, use Trunk's `--public-url` for
subpaths, and proxy the origin-root `/songs` routes to the API without
buffering SSE. The development proxy in `Trunk.toml` targets port 3000.
The Kubernetes Helmfile enables the Gateway HTTPRoute for the selectorless
Service in `crates/oscili-web/nginx-lb`. Its manual EndpointSlice points to
the external IPv4 web server configured by `upstream.address` and
`upstream.port`. Preserve the unlimited request timeout for the import SSE route.
Start the Bevy app from the page's button click so browser user activation
applies when Bevy opens its audio output.

Run the HTTP API from the workspace root with
`RUSTFLAGS="-Z threads=22" cargo +nightly run -p oscili-web`.
The server also serves the browser bundle at `/` from `dist/web/` under its
working directory, using precompressed `.gz` files when clients accept gzip.
Send `Cache-Control: max-age=31536000` for JavaScript and Wasm assets, including
gzip variants and 304 responses.
The `oscili-web-schema` library defines the shared JSON request, response, SSE
payload, and diagnostic types for Rust clients. Keep it independent of the HTTP
server and processing pipeline.
`POST /songs/youtube` accepts a JSON YouTube URL and streams named SSE events.
Keep the Opus in `songs/<basename>/<basename>.opus` and store `<basename>.json`
with the full YouTube title and channel and a nullable `thumbnail_url` relative
to the server origin. When a thumbnail is available, save `<basename>.jpg`
scaled to fit 320 × 320 pixels, preserving aspect ratio and avoiding upscaling.
Use `oscili_process::process_song` with a progress reporter to decode the Opus
and produce the MIDI companion in the same directory. Set `cleanup_stems` to
`true` for web imports. Successful completion
returns URLs for the Opus and MIDI. Serve matching audio, MIDI, and optional
JPEG with byte-range support for completed songs. `GET /songs` reads each song
directory's same-basename JSON and returns a title-sorted array of metadata and
media URLs. Require same-basename MIDI and supported audio with a case-insensitive
`.opus`, `.flac`, `.wav`, `.mp3`, `.ogg`, or `.oga` extension. Prefer Opus when
multiple audio formats are present. Keep the catalog's `opus_url` key for the
original audio URL and include songs without a JPEG. Keep the raw metadata files,
partial downloads, and processing caches private. See
[YouTube import API](README.md#youtube-import-api) for the client contract.

## Source map

| Path | Responsibility |
| --- | --- |
| `src/audio_decode.rs` | Offline PCM decoding and rate conversion for video export |
| `src/main.rs` | App/plugin composition, Play and Settings buttons, status and playback controls |
| `src/export.rs`, `src/export/` | Offline CLI frame stepping, offscreen HDR capture, GPU H.264, FDK AAC and MP4 muxing |
| `src/export/options.rs` | CLI encoder controls, supported AAC rates and video-option validation |
| `src/export/size.rs` | Target file-size parsing and approximate video bitrate budgeting |
| `crates/oscili-process/src/opus.rs` | Offline Ogg Opus packet decoding with header gain and gapless trimming |
| `crates/oscili-process/src/process.rs` | Native six-stem separation, transcription, velocity prediction, beat and section analysis, and companion creation |
| `crates/oscili-process/src/stem_loudness.rs` | Parallel native eligible stem decoding, per-beat K-weighted energy ranking and loudest-pair changes |
| `src/background.rs` | Moving C–B note regions, beat-based fading, Oklab overlap/short-edge lightness, duration-based travel, layout and resizing |
| `src/background/render.rs`, `src/background/background.wesl` | Shared span instance buffers, one background draw, procedural quad expansion and stepped Oklab edge shading |
| `src/player.rs`, `src/player/browser.rs` | Native and browser pickers, audio/MIDI loading, MIDI tempo selection, transport, and playback replacement and completion |
| `src/player/browser/` | egui song library, shared API payloads, YouTube import progress, and Web Audio Opus decoding |
| `src/playback_clock.rs` | Shared source-song clock: audio-corrected Bevy elapsed time for playback, exact frame time for export |
| `crates/oscili-media/src/midi.rs` | MIDI merging, companion lookup, `midly` parsing, tick-to-seconds timing, loudest-track timeline, track colors, regional pitch ranges and approach/preroll calculation |
| `crates/oscili-media/src/resample.rs` | Shared delay-compensated FFT conversion for interleaved and planar PCM |
| `crates/oscili-process/src/midi.rs` | Compatibility re-exports and delta validation for transcription writers |
| `src/midi_playback.rs` | Audio clock, approach/onset messages and held note entities |
| `src/scene_theme.rs` | SongFormer stage transitions, scene palettes and HDR star wipe |
| `src/visualizer.rs` | Track colors, bass/drum classification, incoming/outgoing triangles, optional center-hit diamonds and expanding bass/drum outlines with distance-based stroke tapering |
| `src/note_outline.rs` | Cached Lyon outlines/analytic outgoing triangles and per-note material uniforms |
| `src/note_outline.wesl` | Vertex expansion of cached centerlines with fixed logical-pixel stroke extrusion |
| `src/dancer.rs` | Embedded clip validation, interpolated animation/beat target, musical clock and bass lightness response |
| `src/dancer/render.rs`, `src/dancer/dancer.wesl` | Cached baked stroke meshes, shared immutable integer texture, GPU interpolation and logical-pixel stroke expansion |
| `src/bloom.rs` | Single HDR scene camera, whole-scene bloom, compositing and live bloom amount |
| `src/settings.rs` | Playback/visual settings resource and panel |
| `src/settings/model.rs` | Shared settings fields/enums, rendering adapters and validation, included by build.rs |
| `src/settings/persistence.rs` | Working-directory TOML loading and background atomic saves |
| `src/settings/browser_persistence.rs` | Browser settings stored in local storage |
| `build.rs`, `oscili.toml` | Bake the complete repository TOML into typed built-in settings defaults |
| `tools/export_beat_this_onnx.py` | Beat This! final0 waveform-to-beat-logits export to ONNX |
| `crates/oscili-process/src/beat_this/` | Joint beat and downbeat DBN and Beat This! parity tests |
| `tools/extract_dance.py` | Offline video-to-vector animation authoring |
| `tools/export_bs_roformer_onnx.py` | Standalone BS-Roformer-SW checkpoint export to ONNX |
| `tools/export_transkun_onnx.py` | Standalone Transkun V2 waveform-to-events export to ONNX |
| `tools/export_mdx23c_onnx.py` | Standalone MDX23C DrumSep waveform-to-stems export to ONNX |
| `tools/export_adtof_onnx.py` | Standalone ADTOF Plus Frame_RNN onset export to ONNX |
| `tools/export_tsumugi_onnx.py` | Tsumugi V1 waveform-to-notes ONNX export with optional per-note velocities |
| `tools/export_tsumugi_velocity_onnx.py` | Tsumugi per-stem waveform and note queries to MIDI velocities in ONNX |
| `tools/export_songformer_onnx.py` | SongFormer waveform-to-section-logits export to ONNX |
| `crates/oscili-process/` | Native separation, transcription, Beat This! inference, and SongFormer analysis library and CLI |
| `crates/oscili-process/src/cli.rs`, `crates/oscili-process/src/cli/run.rs` | Shared CLI arguments and command execution, exposed by the `cli` feature |
| `crates/oscili-process/src/progress.rs` | Inference progress traits, no-op reporter, and optional indicatif integration |
| `crates/oscili-process/src/tsumugi_velocity.rs`, `crates/oscili-process/src/tsumugi_velocity/` | Native per-stem velocity inference and byte-preserving MIDI updates |
| `tools/render_loudest_stems.py` | Offline audio mix of the melodic stems selected by processed MIDI loudest markers |
| `tools/tsumugi/` | Pinned upstream uv project for specialized transcription and velocity prediction |
| `assets/animations/anime-dancer.json` | Baked animation and fixed stroke connectivity embedded in the executable with `include_str!` |

## Loading and playback

- With `cli` enabled, global `--config FILE` selects a TOML file for native playback
  and `render`, before or after the subcommand. Validate explicit files before
  initializing a window, audio device or GPU; missing, unreadable and invalid
  explicit files are fatal. Resolve paths from the startup working directory
  without changing it. Pass the prepared settings to `VisualSettingsPlugin`
  without reading them again, and save back to the selected file. With no flag,
  retain the working-directory `oscili.toml` loading and fallback behavior.
- With `video-export` enabled, `render FILE [--resolution WIDTHxHEIGHT]
  [--scale-factor FACTOR] [--fps FPS] [--audio-bitrate RATE] [--video-bitrate RATE]
  [-o/--output PATH]` exports MP4,
  default 1920x1080, 60 FPS, 192K AAC, 10M H.264, out.mp4. Bitrates follow FFmpeg's bits/s convention:
  decimal K/k, M and G suffixes, fractional values such as 2.5M, or raw
  numbers. Require finite positive values fitting u32, rounded to whole bits/s.
  By default audio is a total-stream CBR rate passed unchanged to FDK and the MP4 AAC config;
  reject requests above AAC-LC's 6 * sample_rate * channels bits/s limit before
  FDK can silently clamp them. `--audio-vbr 1..5` selects FDK's five VBR qualities
  instead and conflicts with an explicit `--audio-bitrate`; use zero (unspecified)
  for the MP4 VBR average bitrate, never the unused CBR default.
  `--audio-sample-rate HZ` explicitly resamples to any supported MPEG-4 AAC rate
  from 8000 through 96000 Hz; without it retain the source rate whenever AAC
  supports it, including 64000, 88200 and 96000 Hz. Fall back to 48000 Hz only
  for unsupported source rates.
  `--audio-channels mono|stereo` averages stereo channels or duplicates mono;
  omission preserves the source. Validate CBR against the final rate/channels.
  Keep raw AAC transport and MPEG-4 AAC-LC fixed: MP4 requires raw packets, the
  current mux/timing path supports AAC-LC, and the locked FDK wrapper forces SBR off.
  Video defaults to the requested VBR average with twice that rate as the peak
  and a two-second buffer. `--video-rate-control vbr|cbr|disabled|encoder-default`
  selects all gpu-video rate modes; bitrate is unused for the last two.
  `--video-max-bitrate` overrides the VBR peak (at least the average) and is valid
  only for VBR. Without `--target-size`, VBR/CBR windows stay fixed at two seconds;
  VideoToolbox selects its own CBR window. Reject incompatible options before
  opening the input/GPU.
  Retain device rate validation. Expose `--video-profile baseline|main|high`
  (omission selects device max) and `--video-preset high-quality|balanced|low-latency`
  (default high-quality). Preset hints may be backend-dependent. Keep the default
  usage hint, encoder-preferred keyframe interval and reference limit fixed.
  Color space/range
  remain BT.709 limited because the GPU converter supports only that combination.
  Inline stream parameters remain false because MP4 stores SPS/PPS separately.
  Do not restore the former resolution/FPS-derived bitrate or per-channel AAC
  auto rate. These are CLI export settings, independent of playback appearance.
  `--target-size SIZE` selects an approximate total MP4 size, calculating the VBR
  average from the complete output-frame duration (`ceil(duration * fps) / fps`).
  Parse positive byte counts or fractional decimal KB/MB/GB (also K/M/G) and
  binary KiB/MiB/GiB, case-insensitively, rounded to whole bytes fitting u64.
  Reserve 2% (at least 16 KiB) for MP4 overhead/encoder variation, then subtract
  CBR AAC bytes including the actual encoder's priming/padded frame count.
  Use the remaining bytes for video with VBR peak equal to the calculated
  average and a 100 ms buffer, limiting burst-driven overshoot on short clips.
  Keep 192K audio unless `--audio-bitrate` overrides it; retain selected
  resolution, FPS, sample rate/channels, profile and preset. Reject conflicts
  with explicit video bitrate/max-bitrate/rate-control and audio VBR at CLI parse
  time. Reject insufficient budgets and bitrates outside u32 before GPU setup;
  retain hardware validation too. Report the calculated bitrate and final file
  size. This single-pass hardware target is approximate, never a hard size cap.
  Require even dimensions
  2–16384 within GPU limits and integer FPS 1–240. Reuse the native scene plugins
  and saved appearance settings without Winit, AudioPlugin, egui toolbars or an
  audio device. `--scale-factor` accepts a finite positive number of output pixels
  per logical pixel. By default, divide the shorter output edge by 1080 and round
  to the nearest 0.5 with a minimum of 0.5 (1.0 at 1080p, 1.5 at 1440p, 2.0 at 4K).
  Apply the same scale to the virtual primary window and the HDR camera's image
  target so layout and projection use the same logical dimensions. Keep the
  Rgba8UnormSrgb capture image and encoded frames at the requested output resolution.
  Preserve bloom, layers and compositing. Clear the offscreen target before the camera each frame.
  Disable pipelined rendering only for export; keep frame pixels on the GPU.
  `ExportClock` feeds the shared `PlaybackClock` at exact `frame / fps` source seconds,
  with fixed real-time deltas. Native playback reads Bevy AudioSink positions and completes
  sink seeks before dispatching MIDI at the destination. Simulate MIDI preroll without writing video/audio silence;
  emit ceil(duration * fps) frames and trim presentation to original duration.
  Export at 1× regardless of saved playback speed or paused loading. No inference
  runs; missing/bad companions warn and retain audio-only dancing.
  `gpu-video` 0.5 shares wgpu 30 with Bevy. Use Metal/VideoToolbox on macOS
  and Vulkan Video on Linux/Windows. Register the video-capable device first and
  give its instance/adapter/device/queue to `RenderCreation::Manual`. Vulkan
  enables NV12 and adapter-specific texture format features; Metal uses two
  IOSurface-backed NV12 planes shared with VideoToolbox and must not require
  wgpu's single-texture NV12 feature. Render to an sRGB RGBA
  target and sample its unorm view during the GPU BT.709 limited-range NV12
  conversion; do not linearize the source RGB a second time. Acquire a fresh
  `EncodeTexture` per output frame and write NV12 directly into its `VideoTexture`.
  Release render-world texture references before handing ownership to the encoder.
  Allow at most three encode submissions in flight, drain callback chunks in
  timestamp order, and flush all pending frames before verifying counts and
  finalizing the MP4. No production pixel mapping, CPU RGB conversion or raw frame
  uploads are used. Do not describe this as literally free of all GPU copies.
  Only compressed H.264 bytes return to the CPU.
  Retain the sRGB/unorm view formats and structurally compatible converter binding.
  Verify frame timestamps/counts, and convert Annex B NALs to AVC length prefixes
  with SPS/PPS in the MP4 header. Require hardware H.264 encoding without a
  software fallback, reporting missing Metal/VideoToolbox or Vulkan H.264/NV12
  support for the selected platform. Gate gpu-video and export to macOS, Linux
  and Windows; enable only the appropriate Metal or Vulkan wgpu backend in each
  platform dependency. Ordinary macOS native playback remains unchanged.
  Do not silently change inherited adapter policy. On Linux, run video encoding
  validation with `MESA_VK_DEVICE_SELECT=10de:28a0!`
  and `ANV_DEBUG=video-decode,video-encode` per the user's instruction.
  Rodio decodes mono/stereo PCM, retaining AAC-supported source sample rates
  and converting unsupported rates to 48 kHz with the shared `fixed-resample`
  path unless `--audio-sample-rate` explicitly selects another supported rate.
  Preserve source alignment and rounded frame counts, with each channel
  filtered independently.
  Encode AAC-LC with `fdk-aac`; its bundled
  native library needs a C/C++ compiler. The safe wrapper lacks EOF/flush: feed
  zero padding until output covers the original samples plus reported delay.
  `mp4` muxes both tracks. Install edit lists in the intermediate final moov
  using FDK's `nDelayCore`, retaining priming samples for decoder overlap and
  trimming the padded tail. Before publishing, `src/export/mux.rs` natively
  remuxes into another owned temporary artifact with moov before mdat and
  roughly one-second audio/video chunks interleaved by exact rational decode
  time. Copy compressed chunks with bounded memory, preserve every sample and
  all timing/codec metadata, and rewrite chunk offsets as co64 with an extended
  mdat header for files exceeding 4 GiB. Do not require
  FFmpeg or Python. Show `indicatif` progress for video and audio. The video bar
  shows completed media time as `HH:MM:SS.mmm`, capped at the original duration,
  and average realtime speed (completed media seconds / elapsed render seconds).
  Start timing at the first output frame, excluding scene warmup and MIDI preroll.
  Atomically replace the output only after successful finalization, with owned
  temporary artifacts in its parent directory. Preserve input media and previous outputs.

- With `processing` enabled, `oscili-bevy process COMMAND` reuses every named command and its arguments
  from `oscili-process COMMAND`. `oscili-bevy process FILE` is shorthand for
  `oscili-bevy process process FILE`, which runs the full native pipeline.
  `oscili-bevy process --help` lists the shared commands.
  Share one indicatif `MultiProgress` on stderr for overall pipeline progress
  and model tasks. Advance the overall bar after each completed step, including
  cache hits. Count each instrument stem's transcription as one overall step.
  Use a `ProgressReporter` for all inference, with known chunk or
  window counts for bars and no length for spinners. Clear unfinished tasks on
  failure and keep provider diagnostics on stderr. Library callers can use
  `NoProgress` without enabling the `indicatif` or `cli` features.
- The CLI `process <file>` merges piano, drums, guitar, vocals, other and bass into
  `songs/<basename>/<basename>.mid` beside the copied song after successful
  processing. `midi::merge_transcriptions` preserves independent source timing
  on a shared high-resolution clock and assigns drum channel messages to
  zero-based channel 9. Each of the six stems becomes one named instrument
  track; the conductor and SongFormer tracks are separate and do not count
  toward the maximum six instrument tracks. `StemRouting::ElectricGuitar`
  consolidates guitar into Electric Guitar (clean), zero-based GM program 27.
  `StemRouting::VocalHarmony` consolidates vocals into Vocal Harmony using
  Choir Aahs, program 52. `StemRouting::SynthBass` consolidates all bass-stem
  tracks/channels onto one named Synth Bass 1 track/channel (zero-based GM program
  38); `StemRouting::SynthLead` does the same for the other stem as Lead 1 (square)
  (program 80). Emit bank 0 and the fixed program at tick zero, discarding source
  program/bank selections and instrument names. Preserve every note's pitch,
  velocity and original seconds, including sequential track offsets and tempo
  maps. Guitar, vocals, bass and other each use one melodic channel.
  `StemRouting::Piano` and `StemRouting::Drums` also consolidate source tracks
  into one named Piano/Drums track, retaining source instruments and controllers.
  Piano source channels are remapped onto distinct melodic channels; more
  than 15 melodic channels is an explicit merge error. Preserve source velocities.
  Reuse current stem and transcription caches. Serialize new stems as float32
  WAV and recognize cached stems in the song's original format. Cache piano
  as `.mid` and drums as `.adtof-plus.mid` for equal-loudness analysis. Cache
  finalized Tsumugi transcriptions as `.tsumugi-<variant>.mid`. Merge the piano and drum caches with their
  Transkun and ADTOF Plus pipeline velocities. Cache velocity predictions for
  guitar, vocals, other, and bass by replacing the final `.mid` with
  `.velocity.mid`. Refresh transcriptions when their stem audio is newer
  and refresh velocity caches when their transcription changes.
  Serialize cache updates within a song directory and
  publish each file atomically. Keep the stem caches by default. With
  `--cleanup-stems`, remove the stem audio, transcription and velocity caches
  used by the run after publishing the merged companion, while holding the
  song directory's processing lock. Run native Beat This! on the copied full song
  with the default DBN options. Build a standard
  MIDI tempo map from adjacent beat intervals at PPQ 1920, replacing source tempos.
  Convert original seconds through this complete map, preserving note/controller/
  marker times within half a tick. Align detected beats to integer quarter notes,
  using the opening tempo for the initial partial beat without trimming silence.
  Extrapolate the final tempo through the tail. Correct integer-microsecond
  rounding each beat to prevent accumulated drift. Store Tempo and TimeSignature
  events only in the first track. Deduplicate stem signatures while preserving
  genuine changes; supply 4/4 at tick zero if absent. Conflicting simultaneous
  signatures are a merge error. Beat analysis reruns with cached stems; failures
  leave the previous merged companion untouched. Run native SongFormer on the
  copied full song and pass its sections to the merge, which inserts a dedicated
  Marker meta-event track using the shared clock. Section analysis also reruns
  with cached transcriptions. Replace the merged MIDI atomically after all
  inference, analysis and merging succeed. Resolve `--models-dir` from the
  startup working directory, defaulting to `tools/checkpoints`. See the model
  filenames in [MIDI companions](README.md#midi-companions).
- `Process` also reruns native stem loudness analysis before merging, using
  `Audio::open` for decoding (WAV, FLAC, MP3, Ogg/Vorbis and Ogg Opus) and
  `rayon` to decode and summarize only four stems (piano, guitar, other, bass) in parallel. Exclude
  drums and vocals from decoding, ranking, comparison duration and `loudest`
  marker selection; retain original source stem indices for MIDI routing.
  All six stems still undergo transcription and merging. `LOUDNESS_INTERVAL_BEATS`
  in `crates/oscili-process/src/process.rs` controls the comparison interval, default `1.0` quarter-note
  beat; fractional intervals are supported down to one merged MIDI tick and
  at least one native audio sample. Use the same rounded tempo map
  as the merged MIDI, including beat-length changes, starting at time zero without
  trimming leading silence.
  Apply BS.1770 K-weighting (shelf followed by RLB high-pass) independently to
  each channel using `biquad::DirectForm2Transposed<f64>`, with coefficients
  calculated at the native sample rate (minimum 3364 Hz). Retain filter state
  across beat boundaries from time zero. Compare linear mean-square filtered
  amplitude across samples and channels without normalizing stems or downmixing
  stereo before squaring. Use beat intervals without decibel conversion,
  loudness gating or standard LUFS measurement windows.
  Pad shorter stems with silence through the longest eligible stem; include its
  final partial interval. Exact ties use piano, guitar, other, bass
  order, including silence. At the first interval and each change of pair
  membership, insert one `MetaMessage::Marker(b"loudest")` into EACH selected
  stem at that interval's starting beat. Rank swaps within the pair emit nothing.
  Each stem's marker goes on its single consolidated instrument track, so
  each change emits exactly two markers alongside all notes for those stems. Retain
  source events, velocities, timing and SongFormer markers; markers after a
  track's source end must precede its sole EndOfTrack. No exit markers are
  emitted; consumers use the most recent simultaneous pair. Loudness/decode
  failures preserve the previous merged companion. No Python loudness helper
  or playback-time audio analysis is used. Playback consumes `loudest` markers
  for the moving background notes and SongFormer section markers for scene transitions.
- `tools/render_loudest_stems.py SONG [MIDI]` renders the cached audio selected by
  `loudest` markers, using generated instrument track names rather than channels
  or track positions. MIDI defaults to the same-basename companion beside SONG;
  cached `<song>_(<stem>)_BS-Roformer-SW` audio defaults to the MIDI directory
  (`--stems-dir` overrides it). Require two distinct melodic stems per marker
  tick, starting at tick zero; each pair replaces the previous pair until the
  next change or the song's end. Drums are excluded. Older vocal selections are
  supported; reprocess to exclude vocals from generated selections. Use the full
  MIDI tempo map or SMPTE clock and round boundaries to samples, without crossfades
  or inference.
  Default output is `<song>.loudest.wav` beside MIDI, overridable with `--output`.
  Write float32 WAV without normalization or integer clipping; retain original
  stem gains and summed peaks. Match song duration, sample rate and channel count,
  resampling and converting mono/stereo as needed; pad short stems with silence.
  Preserve leading silence. Hold the mix and one stem in memory. Protect all
  inputs and atomically replace the destination only after successful rendering.
  Missing/malformed markers require reprocessing. Tests use generated audio/MIDI
  without downloads: `uv run --project tools --locked python -m
  unittest discover -s tools -p 'test_render_loudest_stems.py'`.
- `uv run --python 3.12 --script tools/export_beat_this_onnx.py --verify` exports
  Beat This!'s official `final0` checkpoint in a standalone CPU environment.
  The single-file FP32 opset 17 graph defaults to
  `tools/checkpoints/beat-this-final0.onnx`. It takes dynamic 22,050 Hz mono PCM
  and returns beat and downbeat logits at 50 Hz. Preserve the upstream log-mel
  frontend, 1,500-frame windows, six-frame borders and `keep_first` stitching.
  Decode, downmix and resample audio before inference and run DBN postprocessing
  on the returned logits. Run `--verify` against upstream PyTorch when changing
  the exporter. See the [tensor format](tools/README.md#export-beat-this-final0-to-onnx).
- Run native Beat This! inference with `RUSTFLAGS="-Z threads=22" cargo +nightly
  run -p oscili-process -- beats SONG --model MODEL.onnx`. It writes `beats` and
  `downbeats` in seconds as JSON to stdout. Use `--logits` for `frame_rate`,
  `beat_logits` and `downbeat_logits`. The library exposes `track_beats`,
  `BeatThis::track`, and `BeatLogits::decode` with `BeatDbnOptions`. Raw inference
  uses `infer_beats` and `BeatThis::infer`. Use the caller-owned ONNX Runtime
  environment and shared provider order. Validate `final0` metadata and float
  tensor shapes, downmix and resample with `fixed-resample`, and require at least 513 samples
  at 22,050 Hz. Pass the full waveform through the graph's built-in windowing.
  Decode the 50 Hz logits on CPU following Beat This! and madmom. Keep candidate
  meters 3 and 4, 105–215 BPM, transition lambda 100, observation lambda 16,
  num tempi 60, no peak correction, and threshold 0 by default. Round the
  maximum interval down to enforce the requested tempo floor. Expose these
  parameters through the CLI and library.
- `uv run --python 3.12 --script tools/export_bs_roformer_onnx.py CHECKPOINT`
  exports the local python-audio-separator `BS-Roformer-SW.ckpt` with its matching
  YAML. The output defaults to `tools/checkpoints/BS-Roformer-SW.onnx`. Use the
  script's isolated CPU dependencies. The FP32 opset 17 graph includes STFT,
  the six trained masks and inverse STFT. It takes one fixed
  44.1 kHz stereo chunk, using `model.stft_hop_length * (inference.dim_t - 1)`
  samples by default. Keep the YAML stem order in the output and ONNX metadata.
  Whole-song chunking and overlap blending are the caller's responsibility.
  Run `--verify` against the original PyTorch model when changing the exporter.
- `uv run --python 3.12 --script tools/export_transkun_onnx.py
  --output tools/checkpoints/transkun-2.0.onnx --verify` exports the bundled
  Transkun V2 checkpoint to the path used by the piano stage. The exporter runs
  in an isolated CPU environment and defaults to `tools/checkpoints/transkun-2.0.onnx`
  when `--output` is omitted.
  The single-file FP32 opset 17 graph takes one fixed-size PCM chunk (mono or
  stereo), plus per-pitch start frames. It includes signal preprocessing,
  the transformer, backward Semi-CRF Viterbi decoding, and the event attribute
  heads. Outputs carry note and pedal intervals, velocities, fractional-frame
  refinements, and onset and offset flags. Keep audio decoding, overlapping
  chunk assembly, and MIDI writing in the caller. Run `--verify` against upstream
  PyTorch when changing the exporter.
- `uv run --python 3.12 --script tools/export_mdx23c_onnx.py --verify` exports
  the five-stem MDX23C DrumSep checkpoint used by ADTOF Plus for kit separation.
  Use the same cached checkpoint and YAML as the upstream `stems_from_kit` stage.
  The single-file FP32 opset 17 graph defaults to
  `tools/checkpoints/mdx23c-drumsep.onnx` and preserves the centered Hann STFT,
  trained network, inverse STFT and YAML stem order. Pass one fixed 44.1 kHz
  stereo chunk of 523,776 samples with the default YAML. Keep whole-track
  padding and overlap blending in the caller. Run `--verify` against upstream
  PyTorch when changing the exporter. See the
  [tensor format](tools/README.md#export-mdx23c-drumsep-to-onnx).
- `uv run --python 3.12 --script tools/export_adtof_onnx.py --verify` exports the
  bundled ADTOF Frame_RNN checkpoint in an isolated CPU environment. The
  single-file FP32 opset 17 graph defaults to `tools/checkpoints/adtof-plus.onnx`.
  It takes a nonempty mono 44.1 kHz PCM stem of variable length and returns
  five onset activations per frame at 100 FPS. Preserve the upstream centered
  Hann STFT, log-frequency filterbank, pitch order and peak thresholds.
  Kit and stem separation, peak picking, velocity mapping and MIDI writing run
  in the caller. Run `--verify` against upstream PyTorch when changing the
  exporter. See the [tensor format](tools/README.md#export-adtof-plus-to-onnx).
- Run native drum transcription with `RUSTFLAGS="-Z threads=22" cargo +nightly
  run -p oscili-process -- transcribe-drums DRUMS --drumsep-model MDX23C.onnx
  --adtof-model ADTOF.onnx --output DRUMS.mid`. The input is one isolated
  mono or stereo drum stem. `transcribe_drums` and reusable
  `DrumTranscriber::transcribe` take `Audio` and use caller-owned ONNX Runtime
  environments. Validate both models' metadata and tensor shapes. Resample
  once with Rodio, duplicate mono for DrumSep, and use the configured overlap,
  reflected track borders and tail padding. Blend and downmix the component
  stems before full-stem ADTOF inference. Pick onsets with the upstream 100 Hz
  threshold and local-maximum rules. For velocities and hi-hat/cymbal
  sustain, reproduce Essentia on the mono stem at 44.1 kHz. Apply
  `EqloudLoader(replayGain=-3)` gain and clipping to the analysis signal,
  then cascade a 10th-order Yulewalk filter and a second-order Butterworth
  high-pass. Use symmetric normalized 1,024-sample Hann windows at a
  441-sample hop from time zero, pad the final frame, and convert Stevens'
  energy-to-the-power-of-0.67 loudness to dB. Preserve the original timeline
  and clip notes to the input duration. Write one General MIDI percussion
  track on zero-based MIDI channel 9. The CLI protects all inputs and
  publishes MIDI atomically.
- `tools/export_tsumugi_onnx.py --type TYPE` uses the pinned Tsumugi project's
  locked uv environment with ONNX and ONNX Runtime overlays. Official V1
  variants use upstream names and cache checkpoints in `tools/tsumugi/checkpoints`.
  Repeat `--type` to export several variants in one run. Custom checkpoints and
  output paths apply to single-variant exports. The single-file FP32 opset 17
  export defaults to `tools/checkpoints/tsumugi-TYPE.onnx`
  and takes one fixed-size stereo PCM window, a valid sample count, and per-track
  start frames. Retain the harmonic CQT, Semi-CRF Viterbi decode, boundary flags,
  timing refinements and instrument logits. `--velocity-model FILE` combines
  it with a matching-rate standalone velocity ONNX export and writes
  `tsumugi-TYPE-with-velocity.onnx` by default. Accept a scalar stem class input
  or embed the class from the velocity model's metadata with `--stem STEM`,
  recording the class name and ID and adding `-STEM` to the default filename.
  Return one MIDI velocity per window-local interval. Convert
  refined frames to seconds and use the top-scoring instrument's representative
  program and percussion flag. Trim velocity audio to the valid samples, with
  padding up to the velocity model's CQT minimum. Keep whole-song stitching and
  MIDI writing in the caller. For whole-song velocity parity, predict velocities
  on finalized notes in the standalone predictor's nonoverlapping windows. Run
  `--verify` against upstream PyTorch and compare the combined velocities with
  the standalone graph. See the [tensor format](tools/README.md#export-tsumugi-to-onnx).
- `tools/export_tsumugi_velocity_onnx.py` uses the same locked Tsumugi project
  and exports the official `best_velocity_model.pth` checkpoint to
  `tools/checkpoints/tsumugi-velocity.onnx` by default. The FP32 opset 17 graph
  takes one stereo stem window and its existing note queries, with variable
  sample and note counts. Preserve the harmonic CQT, absolute energy features,
  note-conditioned logits, and upstream rounding to MIDI velocities. Keep
  audio decoding, window assembly, and MIDI updates in the caller. Run
  `--verify` against upstream PyTorch on full and short windows when changing
  the exporter. See the [tensor format](tools/README.md#export-tsumugi-velocity-prediction-to-onnx).
- `tools/export_songformer_onnx.py` exports the pinned Hugging Face
  `ASLP-lab/SongFormer` checkpoint on CPU with the locked tools `models` group.
  Keep both pretrained audio encoders, the 30-second local and 420-second
  global contexts, and the upstream section classifier and label mask in the
  FP32 opset 17 graph. The graph takes a dynamic 24 kHz mono PCM window and
  emits section and boundary logits. Keep audio decoding, whole-song window
  assembly and segment postprocessing in the caller. Keep the external weights
  beside the ONNX file and run `--verify` against upstream PyTorch when changing
  the exporter. See the [tensor format](tools/README.md#export-songformer-to-onnx).
- Run native SongFormer section analysis with `RUSTFLAGS="-Z threads=22" cargo
  +nightly run -p oscili-process -- sections SONG --model MODEL.onnx`. Keep its
  external data file beside the graph. The CLI writes the `start`/`end`/`label`
  JSON array to stdout and progress to stderr. The library exposes
  `analyze_song_sections` and `SongFormer::load` with the shared ONNX Runtime
  provider order. Use `SongFormer::analyze` to reuse the session, `load_cpu`
  to select CPU, or `from_session` to supply a configured session. Downmix and
  resample with the shared `fixed-resample` path, validate the model metadata and
  dynamic float tensors, then assemble logits at the upstream frame offsets.
  Average overlapping class logits and use the latest boundary logits. Retain
  upstream peak picking, section labels, and edge rules. Preserve time zero
  and close the final section at the source duration. Pad short inputs to the
  minimum model length and extend the final section over any undersized tail.
- Run native Tsumugi transcription with `RUSTFLAGS="-Z threads=22" cargo +nightly
  run -p oscili-process -- transcribe-tsumugi AUDIO --model MODEL.onnx --output AUDIO.mid`.
  `transcribe_tsumugi` and reusable `Tsumugi::transcribe` accept `Audio` and use
  a caller-owned ONNX Runtime environment. Validate V1 metadata and tensor shapes.
  Resample with Rodio, duplicate mono, and use half-window overlap with the last
  full window aligned to the end. Pad short inputs, skip windows below the
  upstream −72 dBFS RMS threshold, and update forced starts from closed intervals.
  Stitch by pitch and slot before assigning instruments, retaining the first
  segment's highest-scoring class and velocity. Accept combined ONNX exports
  with a stem class embedded by `--stem`. Validate the stem metadata and one
  velocity in `1..=127` per output interval. Use fixed velocity 100 for
  transcription-only exports. Preserve leading silence and clip to the input
  duration. The library returns timed notes and writes instrument MIDI tracks.
  The CLI publishes MIDI atomically.
- Run native Tsumugi velocity prediction with `RUSTFLAGS="-Z threads=22" cargo
  +nightly run -p oscili-process -- predict-velocity STEM --midi TEMPLATE.mid
  --stem NAME --model MODEL.onnx --output STEM.velocity.mid`.
  `predict_tsumugi_velocity` and `TsumugiVelocity::predict` accept `Audio`,
  template MIDI bytes and an explicit stem name, returning updated MIDI bytes.
  Use the caller-owned ONNX Runtime environment and shared provider policy.
  Validate dynamic model tensors and the checkpoint's window and class metadata.
  Resample with Rodio, duplicate mono, use nonoverlapping windows and pad only
  below the minimum CQT length. Query paired notes by MIDI onset, duration,
  pitch, program and channel-9 percussion flag. Use the full tempo or SMPTE
  clock, with independent timing and cumulative offsets for sequential tracks.
  Apply model velocities only to matched Note On bytes inside the audio and
  preserve the rest of the original MIDI byte for byte. The CLI protects its
  inputs and publishes the destination atomically. See [native velocity
  prediction](README.md#predict-midi-velocities-with-onnx-runtime).
- Run native piano transcription with `RUSTFLAGS="-Z threads=22" cargo +nightly
  run -p oscili-process -- transcribe PIANO --model MODEL.onnx --output PIANO.mid`.
  `transcribe_piano` and reusable `Transkun::transcribe` accept `Audio` and use
  a caller-owned ONNX Runtime environment. Expose `load_cpu` for CPU-only
  callers and `from_session` for applications that configure their own providers.
  Validate the exported metadata and I/O shapes. Resample to the model rate
  with `fixed-resample` and retain mono/stereo channels.
  Follow upstream chunk padding, hop alignment, per-pitch Viterbi start frames,
  and boundary stitching. If a custom export is too short for the configured
  segment hop, use a hop-aligned half-chunk step.
  Keep leading silence and clip events to the source audio duration. Write
  note velocities and sustain/soft pedal controls to a single MIDI piano track.
  The CLI protects its inputs and publishes MIDI atomically after success.
- Run native separation with `RUSTFLAGS="-Z threads=22" cargo +nightly run -p
  oscili-process -- SONG --model MODEL.onnx --output-dir DIR`. `BsRoformer`
  validates the exported graph's tensor shapes and metadata.
  `load_cpu` pins the Python parity test to CPU. `Audio` carries interleaved
  finite mono or stereo PCM. Decode with Rodio and use `fixed-resample`
  to convert the complete track to 44.1 kHz. Duplicate mono and average the
  output channels for mono stems. Use a half-chunk hop and blend with Hamming
  weights, aligning the last window to the end and padding tracks shorter than
  one chunk. Restore the exact source rate and frame count. The CLI writes six
  float32 WAVs with Oscili stem names. Keep `thiserror` in the library and
  `eyre`/`color-eyre` in the optional `cli` feature.
- The default ONNX Runtime session policy applies to all native models in
  `oscili-process`. The full pipeline and CLI share one lazily initialized
  environment for the process lifetime, including across web import jobs.
  On macOS, enable the `ort` CoreML feature and try CoreML
  followed by CPU. On supported Linux and Windows builds, try CUDA, then
  OpenVINO, then CPU. Keep CUDA TF32 disabled. Register the standalone OpenVINO
  plugin from `OSCILI_OPENVINO_EP` or beside the executable, or use devices
  from a plugin already registered on the caller's environment. Prefer an
  OpenVINO GPU to an OpenVINO CPU and request FP32. Keep the bundled CUDA
  runtime usable with the plugin. In the automatic provider chain, CUDA opens
  the requested graph. Other providers prefer the same filename under
  `baseline-pre-cuda/` inside the requested graph's parent directory. If that
  copy is absent, use the requested graph. Keep external data alongside its
  graph. If a provider fails to open or validate its graph, try the next one.
  For inference errors, retry only the failed chunk and reuse the replacement
  session after checking model metadata and tensor shapes. Explicit
  `load_cpu` opens the caller's exact path and `from_session` uses the supplied
  session.
- Export both portable FP32 graphs from the same checkpoint by default. Write
  the optimized graph to the requested output and the same-named baseline under
  `baseline-pre-cuda/` beside it. Use batched matrix products for the CUDA-friendly
  Fourier transforms and strided convolutions for Tsumugi's fused CQT.
  The baseline uses ONNX STFT or DFT. Preserve matching waveform, frame and
  tensor contracts. `--verify` checks the staged pair and upstream PyTorch on
  CPU. `--verify-cuda` runs the optimized graph on CUDA with TF32 disabled.
  `--verify-baseline DIR` adds the same-named previous graph on CPU.
  Keep SongFormer's external data alongside both graphs. See
  [CUDA export and parity](tools/README.md#cuda-export-and-parity).
- The native pipeline uses Transkun for piano and MDX23C DrumSep with ADTOF
  for drums. Use the transcription-only `tsumugi-guitar_v1_5.onnx`,
  `tsumugi-vocal_harmony_v1_5.onnx`, `tsumugi-other_v1_5.onnx`, and
  `tsumugi-bass_v2.onnx` for guitar, vocals, other, and bass, respectively.
  Keep Transkun's piano
  velocities and the velocities from the ADTOF Plus drum pipeline. For the
  four Tsumugi transcriptions, predict velocities after finalizing the notes
  with a shared `tsumugi-velocity.onnx` session and resolve the source stem's
  class ID from its metadata. Merge the velocity-adjusted MIDI for those stems.
  Validate MIDI before publishing it to the cache.
- Tsumugi is pinned at `eba1c7d05e4d6a53cc4e8916d742d9623a3fdc38`.
  Keep the gitlink, upstream sources, dependencies and lockfile unchanged.
  Use its Python environment for model exports and parity tools. The
  exporters download checkpoints to its ignored `checkpoints/` directory.
- The toolbar's Play… button opens an asynchronous native picker for MP3, WAV,
  Ogg/Vorbis, and FLAC. It starts in `std::env::current_dir()` at the time it is
  opened. If the working directory cannot be resolved, retain the platform's
  default directory.
  Construction of the macOS dialog must happen on the main thread:
  `toolbar` has `NonSendMarker` for this reason. Preserve it.
- On Wasm, Play… opens the scrollable library from `GET /songs` with titles,
  channels and available thumbnails. Add Song accepts typed or pasted YouTube
  links and renders the progress events streamed from `POST /songs/youtube`.
  Keep the dialog open during imports through media loading, including when
  the user presses Escape or clicks the backdrop. Close on success and allow
  dismissal once an error is displayed.
  `index.html` lets canvas paste shortcuts bypass Winit's keydown cancellation
  so egui receives the browser's paste event. A library selection or successful
  import downloads the audio and MIDI together and starts playback with the
  existing MIDI visual lead-in. Decode the audio with
  Web Audio and wrap its samples as float WAV for Bevy's `AudioSource`. Reuse
  the shared MIDI parser and source-song clock. Surface API and media errors.
  Start songs paused is a native setting.
  Browser seeks recreate the Bevy sink with a `PlaybackSettings` start position
  because a blocking sink seek would wait on the same browser event loop. Base
  the new sink's source-time anchor on the destination, retaining the song
  entity and its MIDI data for active seeks. Keep browser frame schedules single
  threaded and store settings in browser local storage.
- `AssetPlugin` defaults to `UnapprovedPathMode::Deny`. Only the explicitly chosen
  absolute file path uses `load_builder().override_unapproved()`; do not globally
  allow arbitrary asset paths.
- Loading and analysis complete before replacing the old song. Canceling the
  native picker or failing to load a song leaves the old song playing. On
  native builds, missing or bad MIDI reports a status and allows audio-only
  playback and dancing. The browser library requires both audio and MIDI.
  The MIDI loading task also builds immutable `MidiPlaybackData`: shared
  `Arc<MidiSequence>`, FIFO release pairings, sorted approaches, note count and
  preroll seconds. Keep this preparation off the main thread and retain the
  shared dispatch tables in `CurrentSong` for finished-song restarts; each
  playback owns only its mutable cursors and clocks.
- Space toggles pause/resume for the current song in `MusicPlayerSystems`, even
  in fullscreen; ignore it while egui wants keyboard input. A held key toggles
  only once. Keep the song entity and held MIDI notes while paused. The status
  displays `Paused`. The `VisualSettings.start_songs_paused` toggle
  defaults to false and applies when the next song finishes loading, including
  audio-only songs; editing it does not pause or resume the current song.
- Settings → Playback has a `VisualSettings.playback_speed` slider,
  0.25×–2.00×, default 1.00×. It changes Bevy `AudioSink::set_speed` live
  for the current song, including while paused, and applies on load to both
  MIDI-backed and audio-only songs. Clamp finite values to that range; nonfinite
  values use 1.0. Playback-category/global reset restores 1.0. Speed and pitch
  change together; do not add pitch-preserving processing or rewrite MIDI.
  Keep the song entity, Bevy audio sink and source-song timestamps intact.
- Settings → Playback has a source-time seek bar above speed, elapsed/total time,
  and an adjacent Play/Pause button. Disable transport until a song loads. Clamp
  seeks to the decoded sample duration; preserve pause and speed. Active seeks
  retain the song entity. Hold paused seeks until resume. Use `AudioSink::try_seek`
  with source seconds divided by speed, since Rodio's speed wrapper scales seeks.
  Complete the sink seek before reading the new `AudioSink::position()` and
  dispatching destination notes. Each playback owns a fresh Bevy sink, while
  reusing the loaded `AudioSource` handle and shared `Arc<MidiSequence>` for
  finished-song Play and seeking without file I/O or MIDI analysis. A drained
  sink requires a fresh `AudioPlayer`; active seeks retain the song entity.
  `PlaybackProgress` reports original source seconds. Bevy's decoder validates
  selected audio and reads its duration on a loading worker before replacing
  the current song; use its duration metadata, or count its samples if absent.
  Broadcast `MidiSeekEvent` before MIDI dispatch. Reposition note/approach/stage
  cursors without replaying skipped notes, restore held voices with their FIFO
  releases, and allow exact-boundary notes to dispatch once. Clear transient
  geometry, moving regions and wipes; restore the dancer's absolute beat phase
  and destination stage/palette while preserving an active song's palette order.
- Companion lookup tries `.mid`, `.midi`, `.MID`, then `.MIDI` in the song's
  directory with the same basename. File I/O and expensive analysis stay off the
  render/audio thread. Playback reads BPM from MIDI and performs no tempo analysis.
- New songs clear the previous transient geometry and note entities.
  On natural completion, existing expanding shapes finish;
  the animated dancer holds its last pose.
- UI runs on `EguiPrimaryContextPass`. `SettingsUi` groups resource parameters;
  keep systems within strict Clippy's argument-count limit. The custom egui
  viewport contains top/bottom panels without an opaque full-screen UI fill.
  Run `toolbar` only when `toolbars_visible` permits it: both toolbars and an open
  Settings panel hide in fullscreen and return afterward. The fullscreen icon at
  the right end of the top toolbar requests borderless fullscreen through winit
  on the current monitor or the browser canvas. Escape exits through winit on
  desktop and through the browser on Wasm. Check both Bevy's `WindowMode` and
  winit's fullscreen state so toolbar visibility tracks OS and browser changes.
  Window access stays on the main thread via `NonSendMarker`.

## Audio, MIDI and musical timing

These clocks have different jobs; preserve that distinction:

1. `midly` converts the MIDI's ticks into original **seconds**, including its
   tempo map. Parallel tracks share timing; sequential tracks concatenate;
   SMPTE is supported. Zero-velocity NoteOn becomes NoteOff.
2. The complete **MIDI tempo map** determines visual beats, triangle approaches,
   dancer phase and scene wipes. Do not double MIDI BPM at runtime. `process`
   embeds Beat This!'s beat grid after DBN postprocessing with a minimum of
   105 BPM. The merger converts original seconds through the new map, preserving
   timestamps. Never merely replace Tempo events or rescale note seconds.
3. Bevy's `AudioSink::position()` supplies the authoritative audio playhead.
   `SourceTime` stores only rate/seek anchors to convert sink-time seconds into
   original source-song seconds, preserving the MIDI timeline across speed
   changes. It does not count samples or advance from wall time. Each playback
   owns a separate sink; complete seeks before publishing their new position.
   `AudioPlayhead` exposes this source position to the shared clock, including
   audio-only songs.
4. `PlaybackClock` publishes one source-song position per frame for MIDI dispatch
   and visuals. Native `SmoothAudioClock` advances from `Time<Real>` elapsed
   seconds at playback speed, correcting drift only when the audio playhead
   changes; repeated readings are stale measurements. Defaults are a 0.08-second
   correction scale and 0.1-second direct catch-up threshold for fresh readings
   after hitches. Keep these controls in Playback settings, using top-level
   `clock_correction_seconds` and `smoothing_frame_limit` fields. Pause freezes
   the clock; seeks, replay and replacement reset its history. Sink seeks must
   complete before destination notes dispatch. Export feeds this same clock
   directly from `ExportClock`, including negative preroll, without smoothing.
   `Time<Real>` also schedules native visual preroll.

Native Beat This! uses the `final0` ONNX model and CPU DBN postprocessing with
a 105 BPM floor, a 215 BPM maximum, peak correction off, and threshold zero.
Round the maximum interval down to whole frames. At 50 Hz this allows at most
28 frames (0.56 seconds, about 107.1 BPM). Retain quiet frames so the beat grid
covers the complete track. Companion generation requires at least two finite,
nonnegative, strictly increasing beats that respect the 105 BPM minimum.

`MidiSequence::bpm` retains the first explicit Tempo for metadata, and `tempos`
stores a shared `BeatTimeline` with integrated beat positions. `VisualBeatClock`
clones share its immutable map, keeping effect clocks valid after song removal.
Notes retain the original tempo-map/SMPTE/sequential timing in seconds. Approaches subtract one
musical beat through that map, including tempo boundaries. Dancer, wipes and
expanding shapes use beat differences across tempo changes
and frame hitches. In-flight triangles retain their captured onset deadlines. No manual BPM control or playback-time
doubling remains. Missing tempo and audio-only songs use 120 BPM. Reprocess older
merged files to replace their constant tempo map.

`MidiSequence::loudest` groups simultaneous exact `Marker(b"loudest")` events
into a track-selection timeline in original audio seconds. Use the tempo map,
SMPTE clock and sequential offsets exactly as for notes. Selection at a note's
own onset includes markers at that instant, regardless of source track/event
ordering; a later group replaces the whole selection. Never use the current
frame's selection for older notes caught up after a hitch. Tempo changes do not
move this timeline. Missing markers mean no dominant-track background hits.

`MidiPlayback::schedule_start` gives even notes at time zero a full beat of visual
preroll before sound begins. Tempo-map changes affect future launch times and
dancer speed without replaying events or changing an in-flight triangle's deadline.
`update_song_playback` starts the Bevy audio sink at the unpaused real-time
preroll deadline. Construct the sink paused, and use its position for playback
after that deadline.
Pausing freezes MIDI dispatch and its visual position; if the lead-in is still
active, shift the audio-start deadline by the paused duration when resuming.
After audio starts, resume from the audio source's existing playhead without seeking
or resetting MIDI cursors. Geometry, moving background regions and scene wipes keep using
the frozen MIDI position. Freeze both dancer motion and bass-flash decay too.

Playback speed changes the audio rate and pitch. Keep timing APIs and the MIDI
tempo map in original source-song seconds.
Convert initial preroll to real-time seconds by dividing by speed.
`MidiPlayback::set_playback_speed` rebases an unstarted deadline around the
remaining source-song position, using the frozen pause anchor while paused.
Do not relaunch approaches, replay notes or let rate edits bypass pause.
After audio starts, convert Bevy's sink-time position through rate/seek anchors
once; never multiply the resulting source-song position a second time.

`MusicPlayer` retains the last played rate after completion. `PlaybackTime`
converts real deltas to source-song deltas for finishing shapes and moving regions
and wipes. These fallback clocks use that last rate even if the idle setting is
subsequently edited. Shared clock prediction uses `real_delta * speed`, retaining
its wall-time correction scale. Individual visual elements must not smooth or
predict their own playback clocks. Dancer bass-flash decay scales by speed and
freezes when paused. Update the shared clock after player controls and before
MIDI dispatch; all visual systems consume that published position. Offline Beat
This! tempo bounds apply to the source map, independently
of the session playback multiplier.

The update order is `MusicPlayerSystems` → `MidiPlaybackSystems` →
`SceneThemeSystems` → background, visualizer and dancer system chains.
Preserve ordering and deferred-command visibility when
refactoring. Buffered note notifications use Bevy **Messages** (`MessageReader`,
`MessageWriter`, `add_message`), rather than the older Events API.

- `MidiNoteApproachEvent` arrives one visual beat before each note-on.
- `MidiNoteEvent` carries song entity, onset seconds, approach seconds, optional
  matching note-off `end_seconds`, track, zero-based channel, key, velocity and
  On/Off kind. `MidiPlayback` caches releases by original event index using a FIFO
  per `(track, channel, key)`, matching held-voice release semantics even for
  simultaneous identical notes. Both onset and approach messages retain the
  release time. Unmatched onsets and note-off messages have no end time.
- `MidiSongStageEvent` carries song entity, original stage seconds and label.
  Dispatch it once at the audio source deadline, before note messages.
- `MidiNoteEntity` represents a held voice, parented to the song. A deque per
  `(track, channel, key)` handles overlapping repetitions correctly. NoteOff
  releases the matching held voice; removal of the song cleans up its children.

## Geometric visuals and colors

- The background defaults to black and is editable in Settings. There is no persistent idle center circle;
  expanding center outlines appear for bass/drum bursts and optional melodic-note diamonds.
- `PitchBackgroundPlugin` draws only independent moving note regions on render
  layer 2, behind the dancer and included in whole-scene bloom. No stationary
  pitch sprites or flash/attack implementation remains. `PitchLayout` defines
  twelve source regions ordered C–B: vertical strips left-to-right in landscape
  and square windows; horizontal strips bottom-to-top in portrait. Automatic
  layout uses strict height > width by default; Settings can force orientation
  or change the aspect threshold. Do not draw dividers or labels.
  Each selected melodic NoteOn with a finite, positive matching MIDI duration
  at least `background.min_note_seconds` (default 0.2, UI 0–60 seconds)
  creates a `MovingPitchNote`, including simultaneous/unison onsets. Compare the
  original source-song duration before applying `duration_scale`; equality qualifies.
  Zero disables the threshold for positive durations. Threshold edits apply to new
  notes only. Skip shorter notes, missing/invalid releases, NoteOffs, drum channel 9 and unselected
  tracks. Resolve `loudest` membership at the original note onset, including
  exact marker boundaries and historical notes caught up after a hitch.
  `BackgroundSong` retains the last song identity after completion so notes can
  finish; a replacement clears older regions. Seeking clears active regions
  before new note dispatch. Consume all seek messages, even after a match.
  Every note uses the current palette's first hue and saturation and the shared
  `background.lightness` (default 0.1, Note lightness in Settings → Background,
  UI 0–100%; applies live before the overlap boost).
  Start at 100% opacity. Capture `background.fade_beats` at onset (default 1,
  UI 0–64 beats, Fade-out duration); zero disables fading. Fade alpha linearly
  from 1 to 0 using a retained `VisualBeatClock` and elapsed beats since onset,
  integrating the full tempo map. Freeze on pause and retain the map after
  completion. Skip already-faded catch-up notes; despawn at either full fade
  or the travel deadline. Timing edits apply to new notes. Use `palette` for OKHSL
  source-color conversion; pitch and octave do not scale source lightness.
  A single note retains its source color. For overlapping notes, add
  `(sum(alpha) - max(alpha)) * background.overlap_lightness / 100` to Oklab L,
  keeping a/b fixed until RGB gamut clipping. `overlap_lightness` is expressed in percentage points
  (default 10, UI 0–100; Overlap brightness boost), applies live, and zero disables
  brightening. Fully opaque notes retain the `(N - 1)` boost. Fading notes reduce
  that contribution smoothly. Cap L at 1 (white), convert to displayable linear
  RGB, and use combined opacity `1 - product(1 - alpha)` for ordinary blending
  over the actual background. Preserve the existing linear HDR bloom pipeline.
  `background.edge_lightness` (default 10 Oklab L percentage points, UI 0–100;
  Edge brightness boost) brightens only the short ends: top/bottom in landscape,
  left/right in portrait. Apply live; zero disables it. Use symmetric inward
  bands covering `background.edge_coverage` percent of the note in total,
  divided evenly between both short ends (default 50, UI 0–100;
  Edge brightness coverage). Apply coverage live; zero disables the effect and
  100 makes the falloffs meet at the center. The fragment shader reproduces up to
  64 equal constant-color bands per end, reducing the count when an entire end
  band is narrower than 64 logical pixels. No per-band geometry is created.
  Add the edge boost to the overlap boost before Oklab conversion
  and clipping; preserve each span's combined fade opacity. Do not brighten the
  long sides or create bright edges at pitch-axis overlap/viewport cuts.
  Overlap source colors are independent of the actual background (default
  `#000000`); no simulated backdrop
  or color-dodge calculation remains.
  Global `ClearColor` supplies the actual idle background between notes.
  Source sprites retain independent note state on `RenderLayers::none()`.
  Since all notes share a color and fill the cross axis, sweep their clipped
  pitch-axis interval edges for alpha coverage. Maintain an active alpha multiset
  and sum log transmissions to avoid product underflow. Compute each span's
  overlap and opacity on the CPU, then publish one 16-byte Vec4 instance per
  non-overlapping span (start, end, layers, opacity) in `BackgroundFrame`.
  `BackgroundRenderPlugin` queues one procedural instanced triangle-strip draw in
  the existing `Transparent2d` phase, only for views including layer 2. Preserve
  the single HDR camera, MSAA, foreground and bloom wiring. Queue background
  spans at sort Z = -2, matching the vertex shader's world Z, below the dancer
  at -1 and notes at 0. Retain the depth test for opaque foreground meshes.
  Do not create
  per-band sprite entities, meshes, materials or draw calls. The vertex shader
  projects each span and the fragment shader evaluates the common short-end
  profile, retaining linear RGB output, gamut clipping and white saturation.
  Retain scratch and instance vector capacity. Cache source Oklab until its color
  changes, grow the GPU instance buffer geometrically, and upload instance/uniform
  data only when changed. Empty frames queue no background draw, regardless of
  retained buffer capacity. Clear active instances on seek or when source notes
  finish, including through missing primary windows and live layout edits.
  Source moving-note entities retain their own lifetimes.
  Each region spans the full cross-viewport dimension and one-twelfth of the
  pitch-axis dimension. It starts at its pitch region and reaches a fully
  offscreen position after its original MIDI duration multiplied by
  `background.duration_scale` (default 4.0, UI 0.001–64×), independently of visual
  BPM. Capture that duration at onset; edits apply to new notes.
  `background.movement_curve` defaults to `QuadraticOut`, editable live through
  Movement easing. Ease clamped source-time progress without resetting clocks.
  With `background.direction_split = 6`, C–F move right in landscape/up in
  portrait, and F♯–B move left/down. Resizing or changing layout preserves phase.
  Follow the audio source, freeze during pauses, finish after completion using the
  retained playback speed, and clear on replacement or seek. The Background
  enable toggle prevents new moving notes from spawning. Consume skipped messages;
  re-enabling applies to future notes. Existing regions finish their travel and fade
  normally, including while spawning is disabled.
- `ScenePalette` identifies the ten editable trios in `VisualSettings.palettes`: Neon, Aurora,
  Electric, Sunset, Arcade, Tropical, Jewel, Candy, Cosmic, and Flame & ice.
  Each newly loaded song entity shuffles all ten once, starts at the shuffled
  list's first palette, and cycles through every palette before repeating that
  order. Constrain every cyclic adjacency, including last-to-first, using
  `palettes.minimum_distance` (default 0.22) in `VisualSettings`. Use weighted RMS Oklab
  distance across matching color roles: 50% primary, 25% color two, 25% color three.
  Randomize indices once, then backtrack to find a valid cycle while retaining
  the random starting palette. If future edits make the target infeasible,
  lower it through the actual pair distances to the largest feasible threshold;
  never drop palettes or retry random shuffles indefinitely. Replaying a file
  reshuffles; pause/resume, canceled/failed loads, and
  natural completion do not. Audio-only songs shuffle too. Idle before the first
  song uses Neon. README lists the exact sRGB hex values. The original two-color
  palettes are removed. Background regions use the first color's hue and
  saturation with the shared note lightness and musical fade. The dancer uses the complete
  first color as its baseline. Every incoming/outgoing triangle, diamond and expanding bass/drum
  shape interpolates colors two and three in Oklab using its source MIDI track.
  Order note-bearing tracks by original track index, excluding empty and
  metadata-only tracks. Include drum tracks. Use the zero-based ordinal
  `track_rank / (note_track_count - 1)`: first track maps to color two, last to
  color three, with evenly spaced intermediate blends. Pitches, channels,
  occurrence counts, velocities and SongFormer boundaries do not change a
  track's blend. Precompute `MidiSequence::track_colors` from finite-time,
  nonzero-velocity NoteOn events across the whole song during loading.
  `MidiPlayback::new` initializes visual mappings for sequences constructed
  directly in memory. Single-track songs and missing mappings use
  `shapes.fallback_track_blend` (default 0.5), editable as Single-track color blend.
  Store the resulting `TrackBlend` on every shape so palette changes, seeks and
  post-playback fading retain its track identity. Convert
  the blend to linear sRGB, then multiply RGB by `velocity / 127.0` to control
  relative luminance while retaining chromaticity and opaque stroke alpha.
  Fade alpha separately. Recolor active shapes on palette changes using each
  captured track blend and original velocity without resetting expansion, stroke
  width, rotation or alpha. A new song resets
  to its shuffled order's first palette.
- Bass means `key < 48` **or** percussion on zero-based channel 9 (MIDI channel
  10). `DRUM_CHANNEL` is centralized in `midi.rs`. Drums count as bass for
  dancer lightness.
- Low melodic notes spawn expanding circles along the line from screen center to
  the dancer's interpolated `beat_target`; drum outlines use the same origin. `DancerPoseSystems` runs after
  MIDI/theme updates and before the visualizer chain. The live guide uses the
  displayed pose. For notes, `NoteTargets` samples the baked target at the note's
  original onset, converting seconds through its complete `VisualBeatClock` to
  musical beats and then dance source seconds. Triangles and rings share this
  prediction, including tempo boundaries, loop seams, seeks and late dispatch.
  Playback speed is already represented in source time; never multiply it again.
  Share the dancer's fitting/minimum-height transform. Capture the screen position once per ring;
  subsequent dancer motion, sizing edits and window resizing do not move existing
  ring centers. Keep target updates running while the dancer is hidden.
  `ShapeSettings.bass_spawn_fraction` (Ring spawn distance) defaults to 0.5;
  the slider spans 0%–100%. Lerp from `Vec2::ZERO` to the world-space dancer target:
  0% is screen center, 100% is the body point, and 50% is halfway. Clamp finite
  fractions to 0–1; nonfinite values use 0.5. This replaces the former moving-origin
  toggle. Apply edits to new rings and the dot immediately, retaining existing
  rings' captured positions. `show_bass_spawn_point` (Show ring spawn
  point) defaults false and draws an independent red 6px-radius filled dot on layer
  0 above shapes at the actual selected origin, including while the dancer/rings
  are hidden. The same toggle also draws the full red line from screen center to
  the world-space dancer target, 2 logical pixels wide on layer 0 above rings and
  behind the dot. Its endpoints do not depend on the spawn fraction: retain the
  full segment at 0% and 100%, hiding only a zero-length line. Both guides follow
  live pose/size changes and hide together when the toggle is off or no primary
  window exists. Both settings live in Note shapes and reset with that category
  or the global reset.
  `bass_spawn_circle_enabled` (Lock spawn point to circle) defaults true.
  While enabled, intersect the screen-center-to-dancer ray with a circle centered
  on screen: `target.normalize_or(Vec2::X) * radius`, choosing the dancer's side.
  `bass_spawn_circle_radius` (Spawn circle radius) defaults 100 logical pixels,
  UI 0–2048px. Clamp finite radii to that range; nonfinite values use 100px.
  Disable the percentage slider while locked, retaining its value for unlocking.
  Radius zero places the origin at center. If the dancer point equals center,
  use the circle's rightmost point as the deterministic direction fallback.
  Extend the line beyond the dancer point when needed to reach the circle.
  Draw the circle only when both its lock and Show ring spawn point are enabled:
  red, 2 logical pixels wide, centered, with equal radii in all viewport shapes.
  The circle uses the same cached Lyon `NoteOutline` meshes, material and stroke
  shader as bass circles and drum polygons, on layer 0 with 512 segments. Its
  `OutlineShape::SpawnCircle` cache entry keeps fixed guide geometry independent
  of note-circle width/resolution edits. Scale its transform for radius edits
  without retessellation; retain the fixed 2px stroke. Draw it above note shapes
  and behind the red line/dot. Zero radius hides the degenerate circle.
  Radius/lock edits update guides and new rings immediately;
  existing rings retain their captured origins and centered growth/fade behavior.
  Circle settings reset with Note shapes and the global reset.
  Use one shared origin function for the dot and new rings. Drum notes choose
  `BassShape::Polygon(sides)` directly from their MIDI key: 35 kick → 3,
  38 snare → 4, 42 closed hi-hat → 5, 46 open hi-hat → 6, 47 tom → 7,
  49 crash → 8, and 51 ride → 9 sides. Every other drum pitch uses Heart.
  The fixed mapping is independent of which notes occur in a song and of gaps
  between MIDI pitches. Generate regular polygons with side counts clamped to
  3–9; no lowest-drum-pitch baseline or custom trapezoid/rhombus outlines remain.
  Each drum shape samples a random center rotation at spawn and keeps it while
  expanding. Use closed unit outlines normalized to a common outer radius,
  including the curved heart. `shapes.circle_resolution` controls circles and
  hearts; clamp heart detail to at least 32 segments for a recognizable outline.
- Other notes launch velocity-scaled outline triangles from the left/right halves
  of the screen perimeter: each vertical edge plus its half of the top and bottom
  edges. Alternate left/right halves for each eligible approach message,
  including simultaneous and repeated pitches. `TriangleLaunchSequence` starts
  left on each new song entity and preserves its next side across segments,
  pause/resume, speed changes and seeks. Skipped bass/drum or invalid-song
  approaches do not advance it; disabled triangle phases still consume turns.
  Capture `NoteGeometry.from_right` and `edge_percentile` at spawn. Position uses the
  full SongFormer region's note-on pitch percentile, shared by both halves and
  including bass and drums. Precompute one 128-key percentile table per region
  from finite-time, nonzero-velocity NoteOn counts during loading. Repeated pitches
  contribute per occurrence, independent of velocity; never deduplicate pitches.
  Use tied average rank `R(key) = count_below + count_equal / 2`, then normalize
  `(R(key) - R(lowest)) / (R(highest) - R(lowest))` to 0–1 so the lowest pitch is
  at bottom center and highest at top center. Map the percentile to logical-pixel
  distance along the chosen half-perimeter (`width + height`): bottom center →
  bottom corner → vertical edge → top corner → top center. The bottom/top segments
  each have length `width / 2`, and the vertical segment has length `height`.
  Percentile 0.5 is the vertical edge's midpoint. Empty/single-pitch regions use 0.5,
  independently of the editable single-track color blend. `TrackBlend` remains
  the separate track-based color mapping. Repeated SongFormer labels still start
  new distributions; notes before the first marker have their own distribution and
  unmarked MIDI uses the whole song.
  Resolve by original note onset, including exact boundaries and approaches before
  a new segment. Recompute origins against logical window size each frame,
  preserving assigned half, pitch percentile and flight phase through
  landscape/portrait resizing. Incoming travel lasts one MIDI-derived visual beat.
  `shapes.incoming_movement_curve` defaults to `Linear` and is editable live via
  Incoming movement easing. Normalize source-time progress between the captured
  approach/onset seconds and ease it before interpolating from the perimeter to
  the predicted ring spawn point at the note's onset. Cache the normalized future
  dancer target in `TriangleTarget` at launch; do not chase the current guide.
  Apply current dancer sizing, Ring spawn distance and circle-lock/radius settings
  when projecting incoming destinations so edits and resizing stay aligned with
  rings spawned at that onset. Curve edits preserve note-onset deadlines, launch assignment and
  outgoing phase timing. At onset, continue as a deforming closed triangle.
  Capture the hit position, incoming heading toward it, base width (`sqrt(3) * triangle_size`) and
  `shapes.outgoing_duration_beats` in `OutgoingTiming` at the transition. Keep
  the base perpendicular to that heading while its corners spread and its nose
  retracts along the heading. The complete shape continues past the captured hit position.
  Retain the captured heading and initial size through resizing. Arrival is
  resolved on render frames. NoteOff does not cancel outgoing animation.
  `VisualSettings.shapes.triangles_enabled` and `outgoing_enabled` both default
  true and control incoming/outgoing spawning independently. Disabled incoming
  phases create no render entities. Queue only note/side data until onset so an
  enabled outgoing phase can spawn independently; clear this queue on seek,
  replacement or song removal. Check the outgoing toggle at onset, including
  incoming-to-outgoing transitions. Existing phases finish normally after disabling;
  re-enabling applies to future launches/onsets, without replaying skipped notes.
  Bass circles and all drum outlines continue independently.
- Outgoing triangles use independent `shapes.outgoing_growth_curve` and
  `outgoing_movement_curve`, both defaulting to `CircularOut`. The same growth
  value widens the base and retracts the nose. `outgoing_nose_past_base` defaults
  false (flatten toward the base). When enabled, `outgoing_nose_depth` sets how
  far beyond the base the nose finishes, in multiples of the initial tip-to-base
  distance (default 0.5, UI 0–2). These appearance settings apply live.
  With initial radius `R = captured_base_width / sqrt(3)`, growth `g` and enabled
  depth `d` (zero when disabled), axial scale is `R * (1 - g * (1 + d))` and the
  axial offset is `(scale_x - R) / 2`. This pins the base plane at `-R/2` while
  the nose retracts. A tiny signed scale floor keeps the crossing finite. Base
  width interpolates from its captured value to at least
  `viewport_diagonal * outgoing_end_factor` (default factor 1).
  `outgoing_duration_beats` defaults to 3.4 beats, independent of the incoming
  one-beat approach. Movement uses the captured heading and viewport support
  minus the captured hit position's projection along that heading,
  plus the final trailing depth `R * (0.5 + 1.5*d)`, up to four half-widths of
  stroke miter, and `outgoing_edge_margin` (default 24px), clearing the full shape.
  Recompute target width/exit distance on resizing without restarting the clock.
  Retire at the captured duration deadline. `outgoing_start_stroke_width` and
  `outgoing_end_stroke_width` independently set the initial/final logical-pixel
  widths (both 2px by default, UI 0.5–40px), interpolated with movement progress.
  Stroke edits apply live and leave the incoming triangle's stroke independent.
  Bass/drum expansion uses its separate `shapes.bass_expansion_curve`
  (`CircularOut`) and 6.3-beat duration. Each phase retains a shared
  `VisualBeatClock` and uses elapsed musical beats divided by its captured beat
  count. Tempo changes, pauses, hitches and completion preserve musical phase.
  The default clock uses 120 BPM for effects constructed directly without MIDI.
- Non-bass, non-drum NoteOn messages also spawn independent centered diamonds
  (`DiamondPulse`, `OutlineShape::NoteDiamond`), restoring the center-hit effect
  from commit `8fd968b`. `shapes.diamonds_enabled` defaults false and is controlled
  by Settings → Note shapes → Enable diamonds. Disabled diamonds do not spawn;
  consume skipped note messages. Incoming/outgoing spawning
  does not affect diamonds. Retain `TrackBlend` and `VisualBeatClock`; use the
  current palette and original velocity, and share `triangle_stroke_width`.
  Restore the closed unit outline `[Y, X, -Y, -X]`, identity rotation and radius
  from `diamond_start_radius` (16px) to
  `max(start, (width + height) * diamond_end_factor + diamond_margin)` (0.5, 24px).
  Capture `diamond_expansion_beats` (3.4) at onset; apply
  `diamond_expansion_curve` (`CircularOut`) and sizing edits live. Retire by
  elapsed musical beats, including after spawning is disabled. Follow the audio
  source, freeze on pause, retain the tempo map and playback speed after completion, and clear as
  `TransientGeometry` on seek/replacement. Category/global reset disables diamonds.
  Cache diamond linear RGB at spawn and refresh it on palette, settings or
  captured track-blend changes, including while spawning is disabled and after
  completion.
  Refresh RGB before guarding on the primary window: change ticks must not be
  lost if the window is temporarily absent.
- Incoming triangles, diamonds, bass circles and drum outlines use cached closed Lyon
  stroke meshes, with `MiterClip` joins and a 4.0 miter limit. Close paths once.
  Store centerline positions and extrusion vectors separately, at reference
  radius 4096. The vertex shader scales centerlines and rotates extrusion without
  scaling stroke widths. `OutlineCache` keeps one current mesh per shape; bass
  tessellation uses the configured maximum width, incoming triangles follow
  their stroke width, and curve resolution changes refresh only curved meshes.
  Outgoing triangles use a shared quad instead of retessellating during growth.
  `OutlineShape::OutgoingTriangle` ignores width/resolution in its cache key.
  The shader derives the triangle's three current edge planes from its signed
  model axes, evaluates a fixed-width stroke band, clips miters at four
  half-widths and antialiases with derivatives. The reflected axial basis handles
  nose inversion, and a tiny scale floor handles the base crossing. This retains
  sharp joined corners without thinning strokes, per-frame mesh uploads or
  overlapping translucent faces. Other shapes retain their Lyon shader path.
  The embedded outline shader uses WESL imports and `constants::MATERIAL_BIND_GROUP`;
  retain the `.wesl` extension and matching embedded asset paths.
  `NoteOutline` requires `Mesh2d`, `MeshMaterial2d<OutlineMaterial>` and
  `NoFrustumCulling`, since shader strokes/deformation exceed CPU mesh bounds.
  Per-note uniforms carry color, alpha, width and the analytic-triangle flag.
  Bevy's `AsBindGroup` uses encase for uniform layout. Keep notes on render layer 0, above
  the dancer/background and below the star wipe at Z = 100. Bass/drum rings start
  at `VisualSettings.circle_max_stroke_width` (18 logical pixels, at least the
  minimum) and taper linearly in radius to `circle_stroke_width` (minimum 4 logical
  pixels by default). `circle_stroke_min_edge_fraction` (1.0, UI 1%–100%) sets
  how far from the starting radius toward half the shorter logical window
  dimension the ring reaches its minimum. Use
  `progress = clamp((radius - start) / ((edge - start) * fraction), 0, 1)`
  with a positive denominator guard, then interpolate maximum to minimum.
  Keep the minimum afterward. If the initial radius already reaches the edge,
  begin at maximum and finish the taper as soon as radius increases.
  Widths and taper percentage apply live without restarting clocks, and resizing
  recomputes the start/edge distances. Tempo changes, pauses and completion follow
  the existing expansion clock. No stroke-hit history, velocity impulses or
  retriggers are used. Later bass/drum hits never change existing shapes' taper,
  restart their expansion, recolor them, or rerandomize their rotation.
  Chords create one shape per note.
  Nominal bass/drum expansion lasts `shapes.bass_expansion_beats` beats.
- Bass/drum expansion is independent of velocity. Start at the shorter logical
  window dimension times `shapes.bass_start_fraction` (0.095). The target radius
  is the maximum of the window diagonal times `shapes.bass_end_factor` (0.5),
  `shapes.min_despawn_radius` (300 logical pixels), half the shorter window
  dimension, and the starting radius. Sizing settings and resizing apply live
  at the current musical phase without restarting clocks. Velocity still controls
  brightness; do not add a velocity expansion lookup or modify MIDI velocities.
- Fade uses smoothstep between fractions of half the shorter logical window
  dimension, defaulting to 75%–95%, at every spawn distance. Ring origins affect
  translation only: retain centered expansion, stroke taper and retirement
  distances, allowing off-center bass/drum shapes to keep expanding past nearby
  edges. Never subtract the spawn offset or use clipping to shorten their lifetime.
  Shift both thresholds inward by
  `current_tapered_stroke_width / 2 + shapes.fade_margin`;
  the additional margin defaults to 2 logical pixels and is editable in Note shapes.
  Extend the fade end to at least `shapes.min_despawn_radius` and the nearest edge's distance, so rings
  reach both before disappearing. Recompute radius and fade thresholds on live
  settings edits and resizing. Despawn once opacity is zero.
  Update material alpha **absolutely** each frame, retaining RGB;
  cumulative alpha multiplication breaks live fade adjustments.
- On a new song, clear `TransientGeometry`. After natural completion, active
  bursts advance their second-based position with real-time deltas and use their
  retained tempo map to finish; extrapolate the final tempo beyond the map.
  In-flight triangles stop if their owning song disappears.

## Dancer animation

The baked source is `assets/animations/anime-dancing/anime-dancing.gif`, dancing at **120 BPM**. Its **86 frames
are all source frames**, not an arbitrary downsample: timestamps are 90 ms apart,
with a 7.74-second loop. The version-4 baked clip uses
`motion_guided_linear` interpolation with closed silhouettes, interior strokes,
and forward/backward optical-flow correspondences including the loop seam.
Every frame also requires a finite normalized `beat_target: [x, y]` in the same
coordinate system. Interpolate targets linearly using the exact displayed frame
pair/fraction, including the last-to-first transition. The target shares the
dancer's musical phase from the shared playback clock, including pause, seek and completion behavior.

- Default rendering shows only the outer silhouette. **Settings → Dancer → Full outline** adds hair,
  face, clothing and hands. The baseline stroke is the current palette's full
  first sRGB color; before any song loads, that is Neon's cyan `#00E5FF`.
- Scale the dancer to fit 72% of window height and 86% of window width, then
  clamp its height to `dancer.min_height` in `VisualSettings` (400 logical pixels
  by default). These three sizing parameters are editable.
  Preserve proportions; the minimum takes priority over fitting small windows.
- The dancer stays behind every note shape. Rendering uses `Mesh2d` on layer 1
  at Z = -1 in the shared scene camera.
  Each transition's `stroke_layout` stores canonical point neighbors, paired
  side vertices and triangle indices. Validate those connections against the
  matched paths before GPU upload; strokes must never connect to other paths.
  Upload one immutable `Rgba32Uint` point texture and cache silhouette/full-outline
  meshes per transition at startup. Each record uses two adjacent texels for
  endpoint float bits and topology words. The shader interpolates matched centerlines,
  skips coincident neighbors, expands fixed logical-pixel strokes with bounded
  miters and flat open caps, and applies incoming/outgoing detail fades. Closed
  paths wrap across the seam. Full outline selects the detailed cached mesh.
  Keep `NoFrustumCulling`: mesh positions encode point references, not bounds.
  Pose, width, sizing, flash, palette and visibility edits must not retessellate
  or rewrite geometry or the point texture. Update only mesh selection, transform,
  visibility and changed material uniforms. Retain the current camera layers.
- Bass/drum hits briefly increase only OKHSL lightness, retaining the current
  palette hue and base saturation. Add `0.8 * strength * (1 - baseline_lightness)`
  to OKHSL lightness so even bright baseline colors have headroom and never dim
  on a hit. `BassFlash` decays back (0.23-second scale).
- Evaluate interpolation every application frame. Do not limit animation to the
  video's low source frame rate or interpolate unrelated contour indexes.
- `OutlineDancer` accumulates musical beats from the shared `PlaybackClock`.
  It must not add smoothing, prediction or clock correction of its own.
  Speed follows MIDI BPM / 120; integrate the map without phase jumps. Freeze during
  preroll/pauses and after completion; reset on a new song. Audio-only songs
  animate too. Space pauses/resumes audio and visuals; the toolbar status reports
  the paused state.

## Bloom and camera compositing

`SceneBloomPlugin` in `src/bloom.rs` owns **one HDR scene camera**. Bloom affects the
entire scene, including the global background color, moving pitch regions, note
shapes, dancer and star wipe. Draw the toolbar after bloom so it stays crisp.

| World/sort Z | Layer | Artwork |
| --- | --- | --- |
| -2 | 2 | Moving pitch regions |
| -1 | 1 | Dancer |
| 0 | 0 | Notes, bass circles and drum polygons |
| 8, 9, 10 | 0 | Spawn circle, line and dot |
| 100 | 3 | Star wipe above all artwork |

The camera includes layers 0–3 and uses `Hdr`, `CompositingSpace::Linear`,
`Tonemapping::None` and **`Msaa::Sample4` by default**. Clear the scene once with
global `ClearColor`, draw all artwork in depth order, bloom once, then composite
with premultiplied alpha before drawing UI. `msaa_writeback` is Off; no earlier
camera output needs restoring. The background's phase sort key and shader world
Z must match, and its depth test must respect opaque foreground meshes.
Artwork and guides use meshes, without gizmo drawing or stacked camera passes.
No offscreen-image resize plumbing is needed for this setup.
After Bevy's `Transparent2d` phase sort and before batching, break equal-Z ties
by persistent main-world entity, then render entity. Bevy 0.20 removes and
reinserts changed materials with `swap_remove`; its Z-only stable sort otherwise
lets coplanar note shapes change overlap order during tapering, fading and
palette edits. Keep Z as the primary key and retain the existing world depths.
Note mesh assets change only when tessellation width or curved-path resolution changes.
Run outline mesh/material synchronization only for changed `NoteOutline` components;
new components count as changed. Writers must keep comparing before assigning.
Tapering stroke widths, colors and absolute opacity changes update material uniforms,
avoiding vertex/index buffer recreation during expansion, palette changes, fading and pauses.
UI settings use an edit copy and `set_if_neq`, so merely drawing egui controls
does not dirty `VisualSettings` or rerun stroke/bloom updates.

Before the scene camera, `clear_window_surfaces` runs in `RenderGraphSystems::Begin`
and clears each acquired window surface using the global `ClearColor`, without a
shader pipeline. Retain this Bevy 0.20/wgpu 30 workaround: upscaling can mark a
surface for presentation while its pipeline is still compiling without actually
using that surface. The clear consumes the Vulkan acquire semaphore and permits
the transition to PRESENT, preventing `pImageIndices-01430` and
`semaphore-01286` errors at startup/resize, including Wayland's first buffer
commit. Explicitly order it before `RenderGraphSystems::Render`: Bevy 0.20 weakly
orders render sets. It must precede all camera and UI rendering and stay outside bloom.

Apply supported MSAA and tone mapping settings to the single scene camera.
Launch native GPU passes for render changes; ECS tests alone do not validate
render-pass attachments, depth ordering or shader output.

The final output must use `BlendState::PREMULTIPLIED_ALPHA_BLENDING` to preserve
glow when compositing, including if the global clear is transparent. Keep HDR
even when bloom amount is zero. Do not clear or post-process between artwork
groups; bloom the complete scene once.

Bloom defaults to additive, with `low_frequency_boost = 0` and prefilter
threshold `0.0001` to suppress Bevy's black sampling floor while including dark
strokes. Intensity zero suppresses boost too so it always disables glow.
Tone mapping defaults to disabled to preserve the palette; configurable tone
mapping applies to the scene camera. Keep `Tonemapping::None` for full
passthrough; Bevy 0.20's `Linear` option applies grading/dither without a tone curve.
Expose both in the settings UI and shared serialization/build-time model.
With Bevy UI excluded, explicitly order `bevy_egui::render::egui_pass` after
`Core2dSystems::PostProcess`; egui's standalone default only follows the main
pass, allowing tone mapping to overwrite the toolbar.
`EguiGlobalSettings::auto_create_primary_context` is disabled and the scene camera
is explicitly primary; the toolbar is drawn after bloom. The final UI amount
range is **0–100%**, not the excessive 200% used during an early experiment.

## Live settings

Settings are `VisualSettings`, organized into background,
shape, dancer, palette, transition and rendering structs, plus the original
playback/stroke/fade fields. The complete `oscili.toml` next to `Cargo.toml` is the
source of all built-in setting values. `build.rs` uses `include!` on
`src/settings/model.rs`, derives `databake::Bake` for those types, deserializes the
complete source TOML and emits a typed `DEFAULT_SETTINGS` constant in `OUT_DIR`.
The runtime uses the same model as a normal module. Its small declaration macros
add runtime Resource/default attributes or build-time Bake/strict deserialization
attributes; keep the actual fields, enum variants and validation shared. Rendering
enums become serde remote adapters at runtime and Bake-capable local equivalents
in the build, emitting Bevy's native paths without a Bevy build dependency.
Every settings struct's `Default` and individual palette-color restores use it;
do not reintroduce hardcoded values or runtime TOML parsing for defaults. Keep
`databake`, `serde` and `toml` in build dependencies, without adding Bevy as
a build dependency. Track the repository TOML as source; it is required and must
specify every field. Cargo's `rerun-if-changed` regenerates when the TOML or model
changes. Strict build-time deserialization validates field names/types, enum
variants, array sizes and completeness; shared validation rejects nonfinite values
and unsafe redraw/star/resolution ranges. Runtime override files may be partial
and inherit compiled defaults. Rebuild after saving in the repository root to
change future defaults.
Defaults documented below describe the configuration rather than a second source
of values. The resizable window has
scrollable categories, numeric bounds, unit labels, RGB pickers and hexadecimal
palette inputs. `RenderingCapabilities` limits MSAA choices to the intersection
supported by the active color and 2D depth attachment formats. On WebGL2, check
per-format sample counts and floating-point render target support. Use an SDR
camera when the HDR target is unavailable, and enable bloom when its target is
supported.

Appearance settings apply live. Capture timing when each animation phase starts:
moving-region travel, bass/diamond expansion and outgoing travel
beats, dancer flash seconds and wipe beats. Duration edits affect future phases;
active musical phases keep following the tempo map, preserving
onset deadlines and the tempo-map behavior. Bass classification
changes apply to new notes. Bass/drum sizing controls apply live independently
of velocity, without restarting shape clocks. Rebuild retained geometry on
stroke-width or circle/heart resolution edits; preserve shape identity,
rotation, color and alpha.

`background.enabled`, `dancer.enabled` and `shapes.bass_rings_enabled` default to
true, with Settings checkboxes in Background, Dancer and Note shapes respectively.
The background and bass-ring toggles prevent new note entities from spawning;
consume skipped messages and allow existing visuals to finish normally. Re-enabling
applies to future note onsets, without recreating skipped visuals. The bass-ring
toggle includes every drum outline and does not disable dancer flashes. The dancer
toggle hides its mesh while its clocks, bass flashes and beat target stay
in sync, so re-enabling resumes at the current pose. Do not use zero material alpha
to hide disabled note categories or create render assets for skipped notes.
Category and global resets restore the corresponding flags.

Settings → Dancer controls `VisualSettings.dancer.full_outline`. Resetting
Dancer or all settings resets that flag too. Category reset changes only the
selected category; global reset restores every value, including the ten palette
color trios. **Save settings** writes every category to the explicit `--config FILE`
or to `oscili.toml` in the startup working directory. Use the selected filename for
save feedback and temporary files. Load settings before camera and scene setup.
For the implicit default path, a missing file silently uses defaults; unreadable
or invalid files warn and show an error in Settings, falling back to defaults. Missing fields use
their struct defaults so partial files and newly introduced settings work. Reject
nonfinite numeric values and invalid redraw intervals/star points/circle resolution.
Use serde remote derives for Bevy rendering enums without changing Bevy features.
Saves run on `IoTaskPool`, replacing the previous file atomically after a complete
write, with pending/success/error feedback in the panel. Edits and resets affect
memory until explicitly saved; do not save automatically on exit. Opening/drawing
controls and saving must not mark `VisualSettings` changed; use an edit copy and
`set_if_neq`. Never persist transport position, current song or panel UI state.

Palette edits recolor active artwork without changing the current palette ID or
song order. Apply edited distance rules and normalized role weights on the next
song. Retain the source palette ID for each wipe so automatic palette switches
preserve its outgoing color, while deliberate edits to that palette remain live.
Only single-track songs and missing track mappings use the configurable fallback
track blend.

Rendering controls include bloom threshold/boost/compositing, supported MSAA,
tone mapping, background color, redraw policy and frame scheduling.
Keep the shared HDR/linear pipeline, layer/camera wiring, premultiplied final
output, surface-clear workaround, asset path policy and exclusion of PBR fixed.
Bloom amount zero disables glow even with nonzero low-frequency boost. Global
ClearColor supplies the chosen idle background color; moving notes brighten
overlaps by a configurable fixed Oklab L increment. All rendering
settings apply live without replacing the song. Numerical guards, MIDI conventions,
twelve pitch classes and ten palette identities remain fixed.

| Original setting | Default | UI bounds |
| --- | --- | --- |
| Start songs paused | Off | On/off; affects the next song loaded |
| Playback speed | 1.00× | 0.25×–2.00×; live, changes pitch too |
| Bloom amount | 0.5 / 50% | 0–100% |
| Background note lightness | 10% for every pitch, before overlap boost | 0–100%; live |
| Background overlap brightness boost | 10 Oklab L percentage points per additional note | 0–100; live |
| Background short-edge brightness boost | 10 Oklab L percentage points | 0–100; live; zero disables |
| Background edge brightness coverage | 50% total, 25% at each short end | 0–100%; live; zero disables |
| Background movement easing | QuadraticOut | Bevy easing curves; live |
| Background minimum note duration | 0.2 source seconds | 0–60 seconds; new notes |
| Background travel duration multiplier | 4.0× MIDI note duration | 0.001–64×; new notes |
| Background fade-out duration | 1 visual beat from onset | 0–64 beats; zero disables fading; new notes |
| Triangle / diamond stroke | 2 px | 0.5–20 px |
| Incoming movement easing | Linear | Bevy easing curves; live |
| Outgoing starting / ending stroke | 2 px / 2 px | Independent 0.5–40 px; live |
| Outgoing travel duration | 3.4 visual beats, independent of the triangle approach | 0.001–64 beats |
| Outgoing growth / movement easing | CircularOut / CircularOut | Independent Bevy easing curves |
| Outgoing base span / window diagonal | 1.0 | 0.001–4 |
| Outgoing exit margin | 24 logical px | 0–8192 px |
| Push nose past base | Off | On/off; live |
| Nose depth past base | 0.5× initial tip-to-base distance | 0–2×; live |
| Bass/drum minimum stroke | 4 px | 0.5–20 px |
| Bass/drum maximum stroke | 18 px | Minimum stroke–40 px |
| Minimum stroke reached by | 100% of initial-radius-to-nearest-edge travel | 1–100% |
| Girl stroke | 3 px | 0.5–20 px |
| Minimum bass retirement radius | 300 logical px | 0–8192 px |
| Bass end fraction of diagonal | 0.5 | 0.001–4 |
| Bass/drum fade start/end | 75% / 95% of nearest window-edge distance | 0–100%, at least 5 percentage points apart; edge contact and minimum radius extend fade end |
| Additional fade stroke margin | 2 logical px | 0–1024 px |

## Song segment markers

Native SongFormer analysis returns section starts, ends and labels in source
seconds. The `sections` command writes these as JSON. The full pipeline converts
section starts through its merged MIDI clock and writes them as standard Marker
meta events on the `Oscili SongFormer segments` track. The CPU exporter and
parity test use the locked `models` group in the tools uv project. Keep
Transformers pinned to 4.51.1 so MuQ's audio filters initialize on CPU.

Playback parses section Marker events only from the dedicated named track into
`MidiSequence::stages`, preserving original tempo-map, sequential and SMPTE
seconds. Other user markers do not trigger transitions. `SceneThemePlugin`
uses the first non-silent label as its initial stage. A later different label
triggers a filled HDR star (five points by default) above all artwork on layer 3, using the
outgoing palette's full second color. Resolve its linear RGB from the source palette
and retain its source palette identity through growth and fade-out after the
palette switches; edits to that palette still apply live. Queued
wipes capture color 2 of the palette revealed by their predecessor.
Draw the star before bloom and UI. Normalize labels by trimming and ignoring
ASCII case;
ignore empty, `silent` and `silence` labels without replacing the previous stage.
Repeated labels do not trigger transitions. `transitions.wipe_beats` in
`VisualSettings` controls the entire growth/fade-in
and fade-out, defaulting to 2.0 visual beats. Capture duration and covering
fraction when a queued wipe starts. Accumulate elapsed beats from audio source
movement through the MIDI tempo map; do not capture a fixed seconds duration.
Use the shared playback position for the star, without additional clock smoothing,
prediction or correction. GPU verification previews hold fixed phases without
adding per-frame clock deltas to them.
Tempo changes affect active/queued transition speed without jumping progress.
With default transition settings, grow with Bevy's cubic-in-out easing to cover every window corner, smoothly
fading in from zero to full opacity over the first 55% of the wipe. Switch the
palette at full coverage, then smoothstep-fade the covering star back to zero
opacity. The star's peak HDR brightness gain is 4. Scale the captured linear
color by 0.5 during the visible fade to leave room for additive bloom, boosting
the gain from 0.5 to 4 only as opacity rises from 90% to 100%, reversing the
boost on fade-out.
High HDR gains with tonemapping disabled can clip bright color channels and
hide the intended fades. Queue overlapping transitions and catch up expired
ones on slow frames. Use the shared playback clock, freezing during pauses;
active wipes finish with real-time deltas after completion. A new song clears the
queue, reshuffles the palette order, and selects its first palette. Queued wipes
follow that song's shuffled order, preserving each outgoing color 2. Songs
without stage markers keep their randomly selected starting palette. Use seeded
RNGs for lifecycle/order tests; native GPU previews keep a deterministic cycle.

## Regenerating the dance

The JSON is roughly 27 MB. Inspect metadata or selected frames rather than dumping
it into context. Regenerate it through the tool instead of hand-editing vectors.

```sh
uv sync --project tools --locked
uv run --project tools python tools/extract_dance.py assets/animations/anime-dancing/anime-dancing.gif \
  assets/animations/anime-dancer.json --source-bpm 120 \
  --beat-targets-dir assets/animations/anime-dancing --preview-dir /tmp/dance-preview
```

Install FFmpeg's `ffprobe` on `PATH`. Python requirements are NumPy and headless
OpenCV, used only offline. `tools/.venv/` is ignored. The tool excludes the cream
background and disconnected watermark, simplifies silhouette/interior edge paths,
bakes optical-flow/contour correspondence and fixed ribbon connectivity, and
records the source SHA-256.
Videos and GIFs retain their source timestamps. Import reviewed `beat-target`
SVG circles from `--beat-targets-dir` (default: output path without `.json`),
requiring exactly one matching-canvas SVG per source frame. Normalize their pixels
with the silhouette's shared center/height and flip Y once. Missing/malformed
annotations fail; without an annotation directory, derive heuristic targets from
optical-flow movement/deceleration over the coming source-BPM beat, excluding the
head region, then track the point between beats and keep it on the silhouette.
Store `beat_target_source` as `svg_annotations` or `motion_estimate`. Preview PNGs
show red target dots. Atomically replace JSON only after a successful bake.
Run `tools/.venv/bin/python -m unittest discover -s tools -p 'test_extract_dance.py'`
for model-free annotation validation and synthetic motion checks.
`dancer::tests::native_rings_spawn_at_interpolated_dancer_targets` opens a native
verification window and checks ring centers and rendered pixels across interpolated
poses, predicted incoming triangle paths and shared triangle/ring hit points,
off-center expansion past nearby edges, the loop seam, 0%–100% spawn distances,
the circle lock/radius, red guides' visibility, hidden dancer and a portrait resize.
Run it with the required nightly flags/features and
`-- --ignored --exact --nocapture`. Captures go to `/tmp/oscili-dancer-targets-*`.
Inspect previews across all frames and the loop seam after authoring changes;
keep asset schema, source metadata and Rust validation compatible. The engine
does not decode video or run Python at runtime.

## Python tools

The tools uv project's base dependencies support dance extraction and loudest
stem rendering. Its `models` group provides CPU dependencies for SongFormer
export and parity tests, plus `beat-this==1.1.0` and madmom at
`27f032e8947204902c675e5e341a3faf5dc86dae` for Beat This! parity. The pinned
madmom source supports Python 3.11 and NumPy 2. The Tsumugi project and its
Python 3.12 lockfile are managed separately.

## Validation and workspace care

The ignored `beat_this::tests::matches_upstream_beat_this_on_piano` test uses
the public `BeatThis::load_cpu` and `BeatThis::infer` methods on
`crates/oscili-process/tests/fixtures/piano.wav`. It feeds the same 22,050 Hz
mono PCM to upstream PyTorch. Both logit tensors
must have the same frame count and agree within `1e-4` absolute error at every
frame. Compare native beat and downbeat times exactly with the pinned madmom
reference under default and custom DBN options. Run the [README command](README.md#track-beats-with-onnx-runtime).

The ignored `songformer::tests::matches_upstream_songformer_on_earth` test
feeds the same 24 kHz mono PCM from
`crates/oscili-process/tests/fixtures/earth.wav` to the CPU library API and
the pinned Hugging Face reference. Compare section counts and labels exactly
and boundaries within one microsecond. The native final endpoint must equal
the source duration; compare the upstream endpoint to that duration within one
model frame. Run the [README command](README.md#analyze-song-sections-with-onnx-runtime).

`oscili-process` has an ignored unit test
`separation::tests::matches_python_audio_separator_on_bumper`. Set
`OSCILI_BS_ROFORMER_MODEL_DIR` to the local checkpoint/YAML directory and
`OSCILI_BS_ROFORMER_ONNX` to the matching export. Run the [README command](README.md#separate-stems-with-onnx-runtime)
with FFmpeg on `PATH`. It invokes the upstream Python separator on CPU, matches
fixed-chunk padding and tests overlap on the repeated fixture. Assert stereo
44.1 kHz output with exact frame counts, per-channel peak error at most `1e-4`
and relative RMS error at most `1e-3` for every stem. The Python reference uses
temporary float32 WAVs and the existing local model files.

Set `OSCILI_DRUMSEP_ONNX` and `OSCILI_ADTOF_ONNX` to the two drum exports for
the ignored `drums::tests::transcribes_drum_fixture_with_both_models` test.
It runs both CPU sessions on `bumper_drums.wav` and 48 kHz mono silence,
checking timed percussion notes, MIDI output and reuse of the loaded models.
Use the standalone crate's nightly flags with
`-- --ignored --exact`.

The ignored `drums::tests::matches_upstream_drum_models_on_bumper` parity test
uses the same exports plus `OSCILI_DRUMSEP_MODEL_DIR` for the upstream DrumSep
checkpoint and YAML. Run the [README command](README.md#transcribe-drums-with-onnx-runtime).
Feed both CPU implementations the same Rodio-decoded fixture for DrumSep and
the same separated mono PCM for ADTOF. Use upstream DrumSep with one window
per batch to match the export. Require equal stem lengths and at most
`1e-4` peak and `1e-3` relative RMS error per stem. Compare every ADTOF
activation with absolute tolerance `2e-5` and relative tolerance `1e-4`,
and compare the retained onset frames exactly. Compare the loudness curve
against Essentia on the same mono PCM within `1e-3` dB and compare all
assigned drum pitches and velocities exactly.

`OSCILI_TRANSKUN_ONNX` points to a local Transkun export for the ignored
`transcription::tests::transcribes_silence_with_no_events` test. It exercises
resampled mono audio and empty event tensors through the native library API.
Run `transcription::tests::matches_upstream_transkun` with the default
16-second export using the [README command](README.md#transcribe-piano-with-onnx-runtime).
Decode `crates/oscili-process/tests/fixtures/piano.wav` once with Rodio. The
Python helper calls the bundled V2 model's whole-song `transcribe` method
on the same PCM used by the Rust library. The test compares counts, pitches,
pedal IDs, and velocities exactly and bounds timing error at 0.25 ms.

The ignored Tsumugi parity tests under `tsumugi::tests` use the `guitar_v1_5`,
`vocal_harmony_v1_5`, `other_v1_5`, and `bass_v2` transcription-only exports with
`bumper_guitar.wav`, `bumper.wav`, `bumper_other.wav`, and `bumper_bass.wav`
respectively. Repeat the guitar fixture at eight seconds to exercise
overlapping windows. Feed the same resampled PCM to native CPU inference
and the pinned upstream PyTorch reference. Compare note counts, pitches, slots,
and instrument classes and programs exactly. Bound onset and offset errors at
0.25 ms. Run the [README command](README.md#transcribe-with-tsumugi-and-onnx-runtime)
with the standalone exports and cached transcription checkpoints.

The ignored `tsumugi_velocity::tests::matches_upstream_` tests generate the
template MIDI from the same four Tsumugi transcription models and fixtures.
Feed the same resampled PCM and template MIDI to native CPU inference
and the pinned upstream `best_velocity_model.pth` in PyTorch. Repeat the guitar
fixture at the eight-second boundary to cover both windows with notes. Compare
every rounded Note On velocity exactly and check all other bytes against the
template. Run the [README command](README.md#predict-midi-velocities-with-onnx-runtime)
with the transcription and velocity exports.

Export unit tests cover CLI bounds/defaults, logical scale defaults and overrides,
logical and physical camera viewport dimensions, encoder option conflicts/propagation,
target-size units/conflicts/budget limits and AAC priming/padding size estimates,
audio rate/channel conversion, all five FDK VBR qualities, bitrate parsing and propagation,
AAC-LC rate limits, progressive MP4 box order, interleaved chunk offsets,
unchanged samples/timing edits, 64-bit layout, offline note dispatch, H.264 AVC
framing and AAC-LC round trips using the encoder's reported delay, including
mono/stereo, leading silence and partial tails. The ignored GPU test
`export::gpu::tests::offscreen_scene_captures_artwork_at_exact_size_and_frozen_time`
uses the shared Metal/VideoToolbox or Vulkan Video device to check exact
output and logical dimensions at a fractional scale, frozen output, scene artwork,
multiple frames in flight and a known midtone, then writes `/tmp/oscili-export-smoke.png`
and `/tmp/oscili-export-color.mp4` for independent color inspection. It requires
hardware H.264 support. Run with the required nightly flags, `video-export`, and
`-- --ignored --exact --nocapture`; on Linux use
`MESA_VK_DEVICE_SELECT=10de:28a0! ANV_DEBUG=video-decode,video-encode`. Run it
on a Mac to verify the Metal plane imports, GPU-to-VideoToolbox synchronization,
stream parameter prefetch and final callback flush. Pixel readback is confined
to this test.
For end-to-end validation, render a generated audio/MIDI pair at default 1080p60
and a non-default resolution/FPS; inspect frame counts, original audio duration,
zero start times and independently decoded audio/color. Keep FFmpeg as a QA tool,
never an export runtime requirement.

Tests are inline in the Rust modules. Coverage includes MIDI tempo persistence,
independent source timing and marker preservation, track-based note colors,
regional pitch percentiles/boundaries,
loaded-MIDI BPM/fallbacks,
held voices, triangle deadlines, 3–9-sided drum polygons/fallbacks/chords,
velocity-independent expansion, minimum radii, resizing/completion, distance-based stroke tapering and alpha updates,
and dancer interpolation/clocks. Native loudness tests cover pair changes, rank
swaps, configurable intervals, the ITU K-weighting reference response, frequency-based
selection, continuous/per-channel filter state, stereo energy, sample rates, padding, partial
intervals, deterministic ties, drum/vocal exclusion and invalid audio. Background tests
cover onset-time selection, uniform 20% OKHSL source lightness, full initial opacity,
beat-based fades across tempo changes, pause/completion and captured timing,
configurable source-duration thresholds
(including equality and zero), threshold edits for new notes, invalid-duration rejection,
independent directions/timing/lifecycles, fixed Oklab L increments, white saturation,
live boost edits, fading alpha coverage, underflow recovery, clipping and
independence of source colors from the actual background,
short-end orientation, symmetric edge falloff, configurable total coverage,
live edge/coverage edits and disabling,
completion/reset, background layers and resizing; parser tests cover grouped markers,
same-time notes, tempo maps, SMPTE and sequential timing. Musical animation tests
cover fractional/off-beat spans, faster/slower tempos, hitches, pauses, retained
beat-count settings and effect completion after the song entity is removed.
Beat-tracker tests exercise the DBN tempo floor without model downloads. MIDI
tests cover beat-map rounding, drift, tempo changes and preserved event times.
The Rust `process_cli` integration test checks cache reuse and preservation of
the previous companion on failure. Run the full pipeline on sample audio when
changing model integration.

Run the offline authoring tests with
`uv run --project tools --locked python -m unittest discover -s tools -p 'test_*.py'`.

For render changes, also run the native app and check Play… with a matching
audio/MIDI pair, playback preroll, scene palettes, drum shapes, Full outline, live
width/fade controls, and resizing. Check bloom at 0%, 50% and 100% with the black
background, crisp toolbar, and dancer behind notes. Verify that bass/drum hits
still brighten the dancer briefly. With a marked companion, verify palette-colored C–B
moving background regions only on dominant melodic note-ons, octave folding,
full-duration travel and no divider lines; MIDI without markers should leave them black.
The ignored Linux native test
`background::tests::gpu::scene_bloom_includes_segments_keeps_toolbar_crisp_and_survives_resize`
opens a verification window, measures actual background glow at 0%/50%/100%,
checks toolbar pixels, resizing, growing/full-cover star and the change from
Neon to Aurora, plus the Oklab overlap lightness boost, a 50%-opacity fade probe,
short-end brightness in both layouts with the UI hidden and zero disabling it,
and independent moving regions in
opposite directions with uniform source lightness, full cross-viewport coverage
and one-twelfth pitch-axis width through resizing, portrait C-bottom/B-top strips
and up/down movement, then returns to landscape.
It checks bloom in both orientations and closes. Run it with the required
nightly flags/features and `-- --ignored --exact --nocapture`; it requires a
display and GPU. Screenshots go to a temporary `oscili-bloom-smoke-*` directory
unless `OSCILI_RENDER_SMOKE_DIR` is set.
Unit tests alone do not submit GPU passes or validate audible synchronization.
`background::visual_regression::native_pool_and_color_cache_reference_frames`
captures 25 fixed-phase native frames with a frozen source clock and no toolbar.
Set `OSCILI_VISUAL_CAPTURE_DIR` to retain them. It exercises dense-to-sparse span
reuse, clearing, palette/coverage edits, portrait resizing, note-spawn toggles,
diamond gain/blend edits, completion, a temporary primary-window gap and bloom
at 0%/50%/100%. Compare captures from the same harness against the original source
on the same adapter, backend and scale. The test rejects stale artwork in empty
phases, verifies one background draw and checks buffer upload counts remain fixed
on frozen frames. CPU tests also compare a warmed compositor against a fresh compositor
through live edits and check diamond color invalidation while paused or spawning is disabled,
after completion and across primary-window gaps.
The ignored `background::visual_regression::native_background_cost_profile`
isolates background rendering at a fixed 1280×720 with empty, single-note,
overlapping/separate-note and edge/bloom on/off cases. Each case discards one
second of warmup and measures two seconds, printing active instances, FPS and
frame/main/compositor times. Compare on the same adapter/backend. Use the
required nightly flags/features and `-- --ignored --exact --nocapture`.
The ignored `note_outline::tests::native_closed_meshes_keep_sharp_uniform_corners_and_fixed_strokes_through_expansion`
test draws all eleven note outline meshes through the actual HDR/toolbar pipeline,
measures translucent corners (including path closure) against straight strokes,
checks triangle deformation/nose inversion and fixed logical-pixel widths during expansion and live 12px-to-4px edits,
reuses bass/drum tessellations while widths change, exercises
bloom 0%/50%/100% and portrait resizing, and verifies cache rebuild counts.
Screenshots go to a temporary `oscili-note-meshes-*` directory. CPU tests also
check mesh triangle coverage/hollow centers, finite circle/heart extrusion,
bounded shared caches, width/resolution invalidation and unchanged vertex/index
buffers during motion, fading and palette changes.
The ignored `note_outline::overlap_regression::native_overlapping_notes_keep_the_same_draw_order_during_material_updates`
test overlaps red, green and blue translucent circles, diamonds and analytic
triangles at Z = 0 through the native HDR pipeline. It requeues changing subsets
of materials without changing shader output, checks the expected top color and
requires twelve identical screenshots in a temporary `oscili-note-overlaps-*`
directory. The CPU phase-order regression also covers material requeueing,
despawning and preservation of scene depths across multiple views.
On a Wayland tiling compositor that refuses the GPU test's resize, use
`env -u WAYLAND_DISPLAY` for X11/XWayland resize verification.
The ignored `player::tests::native_playback_frame_times` benchmark runs the normal
native app with real audio, MIDI, bloom, dancer and toolbar. Set
`OSCILI_BENCHMARK_SONG` to any local audio file with a valid companion. It warms
up for five seconds, measures fifteen seconds and prints physical resolution,
average FPS, p50/p95/p99 milliseconds and 180/360 FPS budget coverage. Compare
the same song, GPU, window size and backend. Optional environment controls are
`OSCILI_BENCHMARK_FULL_OUTLINE=1`,
`OSCILI_BENCHMARK_BLOOM=0..1`, and `OSCILI_BENCHMARK_GPU_TIMINGS=1` (profiling
adds overhead). `OSCILI_BENCHMARK_PARALLEL_SCHEDULES=1` restores the former parallel
system executors for comparison. `OSCILI_BENCHMARK_STAR=1` injects stage changes
for visual checks of continuous star growth during real audio playback; omit it
for performance comparisons of the unmodified song. Run with the required nightly flags/features and
`-- --ignored --exact --nocapture`; no model downloads or CPU counters are used.
The ignored `player::tests::native_audio_and_midi_pause_and_resume_from_the_same_playhead`
test uses a generated silent WAV/MIDI pair and a real Bevy audio device to
verify paused loading, pausing during lead-in, and audio source/MIDI resume positions.
The ignored `player::tests::native_audio_replay_starts_midi_from_zero_with_a_fresh_sink`
test verifies replay starts with a fresh Bevy sink at zero without
consuming the previous song's position or skipping its opening MIDI note.
Run it with the required nightly flags/features and `-- --ignored --exact
--nocapture`; it requires a working native audio device.

The ignored `player::tests::native_speed_changes_keep_audio_playhead_and_midi_synchronized`
test uses generated silent audio and MIDI to verify real 0.5×/2× sample playhead
rates, speed changes while paused, scaled preroll, source-time MIDI dispatch
without duplicates, live/paused forward/backward seeks and restart after natural
completion. Active seeks and pause/resume keep the song entity. Run it with the same
nightly flags/features and `-- --ignored --exact --nocapture`; it requires native
audio-device access. Unit tests also cover the speed slider/reset, finite bounds,
load/live settings for audio-only/MIDI songs, paused preroll rebasing, dancer
shared clock prediction at all supported rates and the last-rate completion clock.
Shared clock tests cover stale/fresh playheads, pause/resume, speed edits, seeks,
song replacement and exact export timestamps; the export integration verifies
MIDI, dancer phase and beat targets remain on the same clock through frame hitches.
Transport tests exercise the seek bar and Play/Pause button, disabled controls,
original audio duration, cursor rebasing, and overlapping held-voice releases.

The root contains source media and example songs/MIDI pairs (`anime-dancing.mp4`,
`Shakah [7XgE1qprmeo].flac/.mid`, `kryos.flac/.mid`, and
`resonant.flac/.mid/.webm`). Preserve these files; do not make application startup
or tests depend on local song filenames. At the initial handoff the project and
media were untracked, so inspect `git status` before edits and do not mistake
untracked files for disposable artifacts. Do not clean, stage, or remove unrelated
files as part of a feature change. Temporary preview/QA files are not app assets.
