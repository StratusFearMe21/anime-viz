# Working on Oscili

Oscili is a native Bevy music visualizer. It plays a user-selected song, reads a
same-basename MIDI companion, and synchronizes geometric note shapes and an
interpolated outline dancer to the audio. This guide covers the whole workspace.
Use the source for exact implementation details and [README.md](README.md) for
user-facing documentation. Keep both documents aligned when changing behavior.

## Build and run

- The root package and sole active workspace member is `oscili-bevy` (Rust 2024).
  Beat tracking is an offline Python tool, not a native Rust/C++ dependency.
- `rust-toolchain.toml` selects **nightly**, with rustfmt and Clippy. Nightly,
  Bevy's **`debug` and `dynamic_linking` features**, and the unstable parallel
  compiler frontend are explicit user requirements; retain them.
- Use `RUSTFLAGS="-Z threads=22"` and `cargo +nightly` explicitly for running,
  checking, testing, and linting. Pass `--features "bevy/dynamic_linking bevy/debug"`
  as shown below. These commands override the older 16-thread rustflags in
  `.cargo/config.toml`; do not rely on plain Cargo commands or `cargo dev`.
- Bevy resolves to **0.19.1** in `Cargo.lock`; `bevy_seedling` 0.8 and
  `bevy_egui` 0.42 are the matching integrations. Bevy defaults are disabled;
  enabled features are `2d`, `3d`, `ui`, `debug`, and `dynamic_linking`.
  Seedling replaces Bevy's built-in audio. Consult APIs/examples for the locked
  Bevy version rather than a newer registry checkout.
- Use the normal native Bevy platform toolchain (Xcode Command Line Tools on
  macOS). Python is only used offline: Beat This! beat tracking, dance extraction,
  SongFormer markers, and transcription. The app does not compile or link the
  retired native tempo bindings. Initialize `tools/tsumugi` before processing songs.
- Development code uses optimization level 1; dependencies use level 3. Initial
  Bevy builds are slow and disk-heavy. Do not routinely clean `target`; the prior
  request to clean it was part of initial environment setup.
- The native app defaults to `WinitSettings::continuous()` and `AutoNoVsync`, including
  when unfocused. Preserve the platform presentation fallback. All visuals are
  2D, so `PbrPlugin` is disabled at runtime to skip unused 3D rendering systems;
  retain the explicitly required Cargo features. Rendering settings can change
  presentation and focused/unfocused redraw policies for the session.
  The startup adapter log is the
  source of truth for GPU selection. On hybrid Linux machines, an inherited
  `MESA_VK_DEVICE_SELECT` can force integrated graphics.
- `configure_frame_schedules` defaults to Bevy's `SingleThreadedExecutor` for
  `PreUpdate`, `Update`, `PostUpdate`, and `Render` preparation. The short systems
  in this scene benefit from avoiding worker dispatch overhead. This does not
  disable the separate pipelined render thread, audio thread, async task pools,
  native offline parallel analysis, or the required parallel compiler frontend.
  Retain system ordering and deferred-command visibility. Rebenchmark this
  choice if the scene grows substantially; the playback benchmark can restore
  the former executors with `OSCILI_BENCHMARK_PARALLEL_SCHEDULES=1`.
  Settings can switch parallel scheduling too: change main schedules in `First`
  and the render schedule during extraction, while those schedules are idle.

Run from the workspace root:

```sh
GIT_LFS_SKIP_SMUDGE=1 git submodule update --init --recursive tools/tsumugi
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

Use `--offline` when the dependencies are cached; omit it when fetching missing
dependencies intentionally. Add `--workspace` for workspace-wide checks, and keep `Cargo.lock` changes intentional. Documentation-only edits
do not need a Bevy rebuild. Oscili is a native windowed visualizer; the terminal
game's `text::tests` filter and Q/T controls do not apply here.

## Source map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | App/plugin composition, File menu, Settings button, status and playback controls |
| `src/process.rs` | Offline six-stem transcription, Tsumugi sync/inference, velocity post-processing, Beat This!/SongFormer analysis and merge orchestration |
| `src/stem_loudness.rs` | Parallel native eligible stem decoding, per-beat K-weighted energy ranking and loudest-pair changes |
| `src/background.rs` | Moving C–B note regions, beat-based fading, Oklab overlap/short-edge lightness, duration-based travel, layout and resizing |
| `src/player.rs` | Native picker, async audio/MIDI loading and MIDI tempo selection, Space pause/resume, playback replacement and completion |
| `src/midi.rs` | Companion lookup, `midly` parsing, tick-to-seconds timing, loudest-track timeline, track colors, regional pitch ranges and approach/preroll calculation |
| `src/midi_playback.rs` | Audio clock, approach/onset messages and held note entities |
| `src/scene_theme.rs` | SongFormer stage transitions, scene palettes and HDR star wipe |
| `src/visualizer.rs` | Track colors, bass/drum classification, incoming/outgoing triangles, optional center-hit diamonds and expanding bass/drum outlines with distance-based stroke tapering |
| `src/note_outline.rs` | Cached Lyon outlines/analytic outgoing triangles and per-note material uniforms |
| `src/note_outline.wgsl` | Vertex expansion of cached centerlines with fixed logical-pixel stroke extrusion |
| `src/dancer.rs` | Embedded clip validation, interpolated animation/beat target, musical clock and bass lightness response |
| `src/bloom.rs` | All three HDR cameras, whole-scene bloom, compositing and live bloom amount |
| `src/settings.rs` | Session-only playback/visual settings resource and panel |
| `tools/track_beats.py` | Offline Beat This! tracking, minimum-105-BPM DBN postprocessing and JSON output |
| `tools/extract_dance.py` | Offline video-to-vector animation authoring |
| `tools/mark_song_segments.py` | Offline SongFormer inference and tempo-aware MIDI segment markers |
| `tools/predict_stem_velocity.py` | Explicit Tsumugi MIDI/audio stem pairing and velocity-only template export |
| `tools/run_inference.py` | Per-stage Python environments, explicit device adapters and fresh-process accelerator fallback |
| `tools/inference_device.py` | NVIDIA memory discovery, SongFormer VRAM gate and runtime device checks |
| `tools/render_loudest_stems.py` | Offline audio mix of the melodic stems selected by processed MIDI loudest markers |
| `tools/tsumugi/` | Pinned upstream uv project for specialized transcription and velocity prediction |
| `assets/animations/anime-dancing.json` | Baked animation embedded in the executable with `include_str!` |

## Loading and playback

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
  Cached transcriptions are reused;
  the merged companion is regenerated. `Process` invokes
  the `beats` stage of `tools/run_inference.py` (which runs `track_beats.py` in
  the locked tools project) for validated beat timestamp JSON. Build a standard
  MIDI tempo map from adjacent beat intervals at PPQ 1920, replacing source tempos.
  Convert original seconds through this complete map, preserving note/controller/
  marker times within half a tick. Align detected beats to integer quarter notes,
  using the opening tempo for the initial partial beat without trimming silence.
  Extrapolate the final tempo through the tail. Correct integer-microsecond
  rounding each beat to prevent accumulated drift. Store Tempo and TimeSignature
  events only in the first track. Deduplicate stem signatures while preserving
  genuine changes; supply 4/4 at tick zero if absent. Conflicting simultaneous
  signatures are a merge error. Beat analysis reruns with cached stems; failures
  leave the previous merged companion untouched. Before merging,
  `Process` also invokes
  the `sections` stage of `tools/run_inference.py`, which runs
  `mark_song_segments.py SONG --json` on the copied full song.
  It parses the returned start/end/label array and passes sections to the merge,
  which inserts a dedicated Marker meta-event track using the shared clock.
  Section analysis runs again even when transcriptions are cached; failures
  leave the previous merged MIDI untouched. The source tools project must be
  available at the build's `CARGO_MANIFEST_DIR`.
- `Process` also reruns native stem loudness analysis before merging, using
  `symphonium` for decoding (WAV, FLAC, MP3 and Ogg) and `rayon` to decode and
  summarize only four stems (piano, guitar, other, bass) in parallel. Exclude
  drums and vocals from decoding, ranking, comparison duration and `loudest`
  marker selection; retain original source stem indices for MIDI routing.
  All six stems still undergo transcription and merging. `LOUDNESS_INTERVAL_BEATS`
  in `src/process.rs` controls the comparison interval, default `1.0` quarter-note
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
  without downloads: `uv run --project tools --extra xpu --locked python -m
  unittest discover -s tools -p 'test_render_loudest_stems.py'`.
- `src/process.rs` launches all inference through a lightweight
  `uv run --no-project --python 3.11 python tools/run_inference.py --stage STAGE -- ...`.
  `inference_device.py` queries `nvidia-smi` for free/total VRAM independently
  of Torch wheel selection; failed/missing queries defer to the worker's probe.
  Check CUDA free memory in the actual PyTorch runtime, honor device visibility,
  and prefer the visible device with most free memory. Prefer CUDA,
  then available Intel XPU, Apple MPS, CPU. Only SongFormer (`sections`) has a
  CUDA VRAM gate: it ALWAYS requires strictly more than 8 GiB FREE CUDA VRAM,
  including direct script calls and explicit CUDA selection. Every other stage
  attempts available CUDA regardless of reported memory, including failed memory
  queries, with no VRAM threshold or reserve. An `OSCILI_VRAM_GIB` JSON object
  can raise the `sections` budget but cannot lower its 8 GiB floor; require
  strictly more than the configured budget. Legacy overrides for other stages
  are ignored. Accelerator OOM, unsupported operations and unavailable
  devices retry in fresh processes; unrelated errors stop processing. Stream
  diagnostics to stderr and preserve analysis JSON on stdout. Use separate
  ignored `tools/.venv-inference` for SongFormer/Beat This! CUDA/MPS and the tools `xpu`
  environment for XPU. Tsumugi XPU uses an ephemeral pinned-version Torch and
  Torchaudio overlay without modifying the submodule. Missing XPU wheels permit
  fallback. ADToF supports CUDA/CPU only. Explicitly pass the drum
  device to both MDX separation and ADToF transcription; ADToF's public API
  requires the exact `cuda` or `cpu` spelling. Stage separation in a temporary
  directory before promoting successful audio. Device tests run without models
  or GPUs using `tools/test_inference_device.py`.
- `src/process.rs` syncs the pinned `tools/tsumugi` project with `uv sync --locked`
  on every processing run, then invokes its modules with
  `uv run --locked --no-sync python` from the submodule directory. Use upstream's
  `guitar_v1_5`, `vocal_harmony_v1_5`, `other_v1_5`, and `bass_v2` for the matching
  separated stems. Keep Transkun for piano and ADToF for drums. Only the four
  Tsumugi outputs undergo velocity prediction; **piano/drum velocities must not
  be re-predicted**. `tools/predict_stem_velocity.py` calls upstream's explicit
  stem mapping API with `template_midi_path`, avoiding track-name stem guesses
  and preserving note structure. Empty-note MIDI is copied without prediction.
  Raw `.mid` and derived `.velocity.mid` files are cached separately. Missing
  stems trigger separation across all six stems. A new Tsumugi transcription
  invalidates its velocity result. Validate temporary MIDI before renaming it
  into the cache; failed subprocesses must not leave a reusable partial MIDI.
- Tsumugi is pinned at `eba1c7d05e4d6a53cc4e8916d742d9623a3fdc38` in the user's
  submodule addition. Keep the gitlink, upstream sources, dependencies and lockfile
  unchanged for routine app integration. Its separate Python 3.12 environment
  receives an explicit device from the Python dispatcher, independent of
  SongFormer's environment. Checkpoints auto-download to its ignored
  `checkpoints/` directory.
- File → Play… opens an asynchronous native picker for MP3, WAV, Ogg/Vorbis, and
  FLAC, starting in `std::env::current_dir()` at the time it is opened. If the
  working directory cannot be resolved, retain the platform's default directory.
  Construction of the macOS dialog must happen on the main thread:
  `toolbar` has `NonSendMarker` for this reason. Preserve it.
- `AssetPlugin` defaults to `UnapprovedPathMode::Deny`. Only the explicitly chosen
  absolute file path uses `load_builder().override_unapproved()`; do not globally
  allow arbitrary asset paths.
- Loading and analysis complete before replacing the old song. Canceling the
  picker or failing to load audio leaves the old song playing. Missing or bad
  MIDI reports a status but still allows audio-only playback and dancing.
  The MIDI loading task also builds immutable `MidiPlaybackData`: shared
  `Arc<MidiSequence>`, FIFO release pairings, sorted approaches, note count and
  preroll seconds. Keep this preparation off the main thread and retain the
  shared dispatch tables in `CurrentSong` for finished-song restarts; each
  playback owns only its mutable cursors and clocks.
- Space toggles pause/resume for the current song in `MusicPlayerSystems`, even
  in fullscreen; ignore it while egui wants keyboard input. A held key toggles
  only once. Keep the song entity and held MIDI notes while paused. The status
  displays `Paused`. The session-only `VisualSettings.start_songs_paused` toggle
  defaults to false and applies when the next song finishes loading, including
  audio-only songs; editing it does not pause or resume the current song.
- Settings → Playback has a session-only `VisualSettings.playback_speed` slider,
  0.25×–2.00×, default 1.00×. It changes Seedling `PlaybackSettings.speed` live
  for the current song, including while paused, and applies on load to both
  MIDI-backed and audio-only songs. Clamp finite values to that range; nonfinite
  values use 1.0. Playback-category/global reset restores 1.0. Speed and pitch
  change together; do not add pitch-preserving processing or rewrite MIDI.
  Keep the song entity, playback ID/cursors and source-song timestamps intact.
- Settings → Playback has a source-time seek bar above speed, elapsed/total time,
  and an adjacent Play/Pause button. Disable transport until a song loads. Clamp
  seeks to the decoded sample duration; preserve pause and speed. Active seeks
  retain the song entity. Hold paused seeks until resume so Seedling does not
  interpret a stopped `PlayFrom::Seconds` as completion. For an actual audio seek,
  set `PlayFrom::Seconds` and force a fresh play notification ID, reject the old
  sampler playhead until acknowledgement, then restore `PlayFrom::Resume`.
  Keep one loaded sample handle and shared `Arc<MidiSequence>` for finished-song
  Play (restart at zero) and seeking without file I/O or reanalysis. Space still
  only toggles an active song. `PlaybackProgress` reports original source seconds.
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
  Settings panel hide in fullscreen and return afterward. Check both Bevy's
  `WindowMode` and the native winit fullscreen state, since window-manager
  fullscreen changes need not update Bevy's mode. Native window access stays on
  the main thread via `NonSendMarker`.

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
3. Seedling's actual sampler playhead drives event dispatch and animation. Use
   `Sampler::try_playhead_seconds()` while playing, not wall-clock time since a
   user clicked Play. Verify the sampler state's playback ID matches the song's
   `PlaybackSettings::play.id()` before consuming a playhead: pooled samplers can
   briefly report the previous song until the audio thread acknowledges replacement.
   Apply this check to MIDI dispatch and the dancer, including audio-only songs.
   The audio clock also schedules visual preroll.

`tools/track_beats.py` uses Beat This!'s `final0` model and upstream DBN
postprocessing with a 105 BPM floor, upstream `max_bpm=215`, `correct=False` and
`threshold=0`. Round the maximum interval down to whole frames before configuring
madmom: at 50 Hz this allows at most 28 frames (0.56 seconds, about 107.1 BPM),
preventing its nearest-frame rounding from admitting 103.4 BPM beats.
Disabling peak correction retains the decoded tempo bounds;
retaining quiet frames avoids gaps in the grid. Load the complete untrimmed audio,
reject empty/silent/nonfinite samples, and emit
`{"beats": [seconds, ...], "device": ...}` with diagnostics on stderr.
Require at least two finite, nonnegative, strictly increasing beats; intervals
must respect the 105 BPM minimum. Keep tests independent of model downloads.

Neural inference uses the common CUDA → XPU → MPS → CPU device dispatcher,
without a VRAM gate. Postprocess logits on CPU to avoid accelerator float64
limitations. `--model PATH` selects local weights; the default checkpoint uses
Torch's download/cache mechanism. No Python or audio beat analysis runs during
playback. This processes live-performance recordings, not live microphone input.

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
`update_song_playback` gates `PlaybackSettings::play` on the unpaused audio-clock
deadline, rather than queuing a future play event that could bypass a pause.
Pausing freezes MIDI dispatch and its visual position; if the lead-in is still
active, shift the audio-start deadline by the paused duration when resuming.
After audio starts, resume from the sampler's existing playhead without seeking
or resetting MIDI cursors. Geometry, moving background regions and scene wipes keep using
the frozen MIDI position. Freeze both dancer motion and bass-flash decay too.

Playback speed is a sampler rate, not a second multiplier on the observed
playhead or MIDI tempo map. Keep timing APIs in original source-song seconds.
Convert initial preroll to real audio-clock seconds by dividing by speed.
`MidiPlayback::set_playback_speed` rebases an unstarted deadline around the
remaining source-song position, using the frozen pause anchor while paused.
Do not relaunch approaches, replay notes or let rate edits bypass pause.
After audio starts, consume the actual sampler playhead without scaling it.

`MusicPlayer` retains the last played rate after completion. `PlaybackTime`
converts real deltas to source-song deltas for finishing shapes and moving regions
and wipes. These fallback clocks use that last rate even if the idle setting is
subsequently edited. Dancer smoothing predicts `real_delta * speed`, retaining
its wall-time correction coefficient; dancer bass-flash decay scales by speed
and freezes when paused. Scene ordering and playback-ID acknowledgement stay
unchanged. Offline Beat This! tempo bounds apply to the source map, independently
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
  Dispatch it once at the sampler deadline, before note messages.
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
  100 makes the falloffs meet at the center. Use up to 64 equal bands per end,
  reducing the count for bands narrower than 64 logical pixels. Reuse colors
  across the symmetric ends. Add the edge boost to the overlap boost before Oklab conversion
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
  composite color and opacity, subdivide each span across the common short-end
  profile, and reuse non-overlapping `BackgroundRegion` sprites on
  layer 2. Preserve the existing HDR cameras, MSAA, foreground and bloom wiring.
  Retain compositor vector capacity between updates and cache short-edge bands
  by cross-viewport size and effective edge coverage. Convert the shared source
  color to Oklab once per compositor update. Keep surplus region sprites hidden
  in a pool at the session's peak count; reveal and overwrite them when reused.
  Track pooled entity IDs so updates visit active and newly retired tiles rather
  than scanning the entire hidden reserve. Replace stale IDs if needed.
  Hide all unused regions on seek, completion or background disablement, without
  leaving stale artwork. Source moving-note entities retain their own lifetimes.
  Each region spans the full cross-viewport dimension and one-twelfth of the
  pitch-axis dimension. It starts at its pitch region and reaches a fully
  offscreen position after its original MIDI duration multiplied by
  `background.duration_scale` (default 4.0, UI 0.001–64×), independently of visual
  BPM. Capture that duration at onset; edits apply to new notes.
  `background.movement_curve` defaults to `QuadraticOut`, editable live through
  Movement easing. Ease clamped source-time progress without resetting clocks.
  With `background.direction_split = 6`, C–F move right in landscape/up in
  portrait, and F♯–B move left/down. Resizing or changing layout preserves phase.
  Follow the sampler, freeze during pauses, finish after completion using the
  retained playback speed, and clear on replacement or seek. The Background
  visibility toggle hides notes while their clocks keep running; re-enabling
  reveals notes at their current positions and fade phases.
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
  window exists. Both session settings live in Note shapes and reset with that category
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
  `BassSpawnGizmos` uses layer 0 and 512 circle segments; zero radius hides the
  degenerate circle. Radius/lock edits update guides and new rings immediately;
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
  approaches do not advance it; hidden triangle phases still consume turns.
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
  true and control the incoming/outgoing drawings independently. Hidden phases
  keep animating and expiring; re-enabling reveals their current progress.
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
  by Settings → Note shapes → Enable diamonds. Incoming/outgoing visibility
  does not affect diamonds. Retain `TrackBlend` and `VisualBeatClock`; use the
  current palette and original velocity, and share `triangle_stroke_width`.
  Restore the closed unit outline `[Y, X, -Y, -X]`, identity rotation and radius
  from `diamond_start_radius` (16px) to
  `max(start, (width + height) * diamond_end_factor + diamond_margin)` (0.5, 24px).
  Capture `diamond_expansion_beats` (3.4) at onset; apply
  `diamond_expansion_curve` (`CircularOut`) and sizing edits live. Retire by
  elapsed musical beats, including while hidden. Follow the sampler, freeze on
  pause, retain the tempo map and playback speed after completion, and clear as
  `TransientGeometry` on seek/replacement. Category/global reset disables diamonds.
  Cache diamond linear RGB at spawn and refresh it on palette, settings or
  captured track-blend changes, including while hidden and after completion.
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
  `NoteOutline` requires `Mesh2d`, `MeshMaterial2d<OutlineMaterial>` and
  `NoFrustumCulling`, since shader strokes/deformation exceed CPU mesh bounds.
  Per-note uniforms carry color, alpha, width and the analytic-triangle flag.
  Bevy's `AsBindGroup` uses encase for uniform layout. Keep notes on render layer 0, above
  the dancer/background and below the separate star camera. Bass/drum rings start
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

The baked source is `assets/animations/anime-dancing.gif`, dancing at **120 BPM**. Its **86 frames
are all source frames**, not an arbitrary downsample: timestamps are 90 ms apart,
with a 7.74-second loop. The version-3 baked clip uses
`motion_guided_linear` interpolation with closed silhouettes, interior strokes,
and forward/backward optical-flow correspondences including the loop seam.
Every frame also requires a finite normalized `beat_target: [x, y]` in the same
coordinate system. Interpolate targets linearly using the exact displayed frame
pair/fraction, including the last-to-first transition. The target shares the
dancer's musical/smoothed clock, pause, seek and completion behavior.

- Default rendering shows only the outer silhouette. **Settings → Dancer → Full outline** adds hair,
  face, clothing and hands. The baseline stroke is the current palette's full
  first sRGB color; before any song loads, that is Neon's cyan `#00E5FF`.
- Scale the dancer to fit 72% of window height and 86% of window width, then
  clamp its height to `dancer.min_height` in `VisualSettings` (400 logical pixels
  by default). These three sizing parameters are editable.
  Preserve proportions; the minimum takes priority over fitting small windows.
- The dancer stays behind every note shape. Rendering uses the `DancerGizmos`
  group on layer 1.
- Bass/drum hits briefly increase only OKHSL lightness, retaining the current
  palette hue and base saturation. Add `0.8 * strength * (1 - baseline_lightness)`
  to OKHSL lightness so even bright baseline colors have headroom and never dim
  on a hit. `BassFlash` decays back (0.23-second scale).
- Evaluate interpolation every application frame. Do not limit animation to the
  video's low source frame rate or interpolate unrelated contour indexes.
- `OutlineDancer` accumulates musical beats from actual sampler deltas and
  smooths audio buffer steps at render rate (0.08-second correction scale).
  Frames lasting 0.1 seconds or more catch up directly to the sampler.
  Speed follows MIDI BPM / 120; integrate the map without phase jumps. Freeze during
  preroll/pauses and after completion; reset on a new song. Audio-only songs
  animate too. Space pauses/resumes audio and visuals; the toolbar status reports
  the paused state.

## Bloom and camera compositing

`SceneBloomPlugin` in `src/bloom.rs` owns **all three cameras**. Bloom affects the
entire scene, including the global background color, moving pitch regions, note
shapes, dancer and star wipe. Draw the toolbar after bloom so it stays crisp.

| Order | Layer | Render path |
| --- | --- | --- |
| -2 | 1, 2 | Background, moving pitch regions and dancer: HDR, linear compositing, global `ClearColor`, output `Skip` |
| -1 | 0 | Notes: same HDR intermediate, linear compositing, no clear, output `Skip` |
| 0 | 3 | Star wipe: same HDR intermediate, linear compositing, no clear, bloom the complete scene once, premultiplied-alpha output; primary egui/UI camera |

All three use `Hdr` and `CompositingSpace::Linear`, with `Tonemapping::None` and
**`Msaa::Sample4` by default**. They share the intermediate color texture by
target/format/usage/MSAA. Only the first pass clears the scene; later passes must
retain the background and previous artwork. Bloom is attached only to the final
scene camera. Bevy's 2D gizmos always draw above meshes in the same pass; the
separate final star pass makes the wipe cover note meshes as well as the dancer.
No offscreen-image resize plumbing is needed for this setup.

The note and star cameras set `msaa_writeback: MsaaWriteback::Off`: their
multisampled color attachment is shared and stored across passes, and nothing
post-processes it before the final camera. This avoids two redundant fullscreen
resolve/copy passes and preserves the original samples. Reassess writeback if
post-processing is ever inserted between cameras. Default all three to Sample4 and keep their selected sample counts equal.
Note mesh assets change only when tessellation width or curved-path resolution changes.
Run outline mesh/material synchronization only for changed `NoteOutline` components;
new components count as changed. Writers must keep comparing before assigning.
Tapering stroke widths, colors and absolute opacity changes update material uniforms,
avoiding vertex/index buffer recreation during expansion, palette changes, fading and pauses.
UI settings use an edit copy and `set_if_neq`, so merely drawing egui controls
does not dirty `VisualSettings` or rerun stroke/bloom updates.

Before the cameras, `clear_window_surfaces` runs in `RenderGraphSystems::Begin`
and clears each acquired window surface using the global `ClearColor`, without a
shader pipeline. Retain this Bevy 0.19/wgpu 29 workaround: upscaling can mark a
surface for presentation while its pipeline is still compiling without actually
using that surface. The clear consumes the Vulkan acquire semaphore and permits
the transition to PRESENT, preventing `pImageIndices-01430` and
`semaphore-01286` errors at startup/resize, including Wayland's first buffer
commit. It must precede all camera and UI rendering and stay outside bloom.

**Known GPU failure:** mixing `Msaa::Off` and `Sample4` crashes WGPU/Metal
validation because Bevy's 2D cameras share a depth attachment. This happened when
the background used a separate LDR pass; headless ECS tests missed the failure.
Keep sample counts consistent: apply supported MSAA settings to all three cameras
together. Tone mapping is configurable only on the final camera. Launch native GPU
passes for render changes.

The final output must use `BlendState::PREMULTIPLIED_ALPHA_BLENDING` to preserve
glow when compositing, including if the global clear is transparent. Keep HDR
even when bloom amount is zero. Do not clear between the background, dancer and
notes, and do not bloom the three cameras independently.

Bloom defaults to additive, with `low_frequency_boost = 0` and prefilter
threshold `0.0001` to suppress Bevy's black sampling floor while including dark
strokes. Intensity zero suppresses boost too so it always disables glow.
Tone mapping defaults to disabled to preserve the palette; configurable tone
mapping applies only on the final scene camera.
`EguiGlobalSettings::auto_create_primary_context` is disabled and the final camera
is explicitly primary; the toolbar is drawn after bloom. The final UI amount
range is **0–100%**, not the excessive 200% used during an early experiment.

## Live settings

Settings are session-only `VisualSettings`, organized into background,
shape, dancer, palette, transition and rendering structs, plus the original
playback/stroke/fade fields. Defaults are documented below. The resizable window has
scrollable categories, numeric bounds, unit labels, RGB pickers and hexadecimal
palette inputs. `RenderingCapabilities` limits MSAA choices to the intersection
supported by the HDR color and 2D depth attachment formats.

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
These control drawing only: keep background travel clocks, dancer clocks/bass flashes
and bass/drum expansion/lifetimes running while hidden. Re-enabling reveals active
visuals at their current progress. Background visibility includes moving regions;
the bass-ring toggle includes every drum outline and does not disable dancer flashes.
Hide note outlines with zero material alpha while checking expiry using their
natural opacity; retain the same cached mesh and musical lifetime while hidden.
Category and global resets restore the corresponding flags.

Settings → Dancer controls `VisualSettings.dancer.full_outline`. Resetting
Dancer or all settings resets that flag too. Category reset changes only the
selected category; global reset restores every value, including the ten palette
color trios. No settings are written to disk. Opening/drawing controls must not
mark `VisualSettings` changed; use an edit copy and `set_if_neq`.

Palette edits recolor active artwork without changing the current palette ID or
song order. Apply edited distance rules and normalized role weights on the next
song. Retain the source palette ID for each wipe so automatic palette switches
preserve its outgoing color, while deliberate edits to that palette remain live.
Only single-track songs and missing track mappings use the configurable fallback
track blend.

Rendering controls include bloom threshold/boost/compositing, supported MSAA,
tone mapping, background color, presentation, redraw policy and frame scheduling.
Keep the shared HDR/linear pipeline, layer/camera wiring, premultiplied final
output, surface-clear workaround, asset path policy and disabled PBR plugin fixed.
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

The separate `tools/mark_song_segments.py SONG MIDI` CLI runs the Hugging Face
`ASLP-lab/SongFormer` model and atomically edits the MIDI in place, or writes
`--output PATH`. The `tools` uv project selects Python 3.11 and manages all offline
tool dependencies in `tools/pyproject.toml` and `tools/uv.lock`. From the workspace
root, use `uv sync --project tools --locked`, then
`uv run --project tools python tools/mark_song_segments.py SONG MIDI`.
It writes standard Marker meta
events at segment starts using the original tempo map or SMPTE clock, preserves
existing musical events and user markers, and replaces its dedicated
`Oscili SongFormer segments` track on reruns. Type 0 becomes type 1; type 2 is
rejected. Model loading follows upstream's custom-code inference interface.
`SONG --json` instead prints validated start/end/label objects to stdout without
requiring or touching a MIDI. All model progress goes to stderr in this mode.
`--json` rejects MIDI and `--output` arguments. Rust's `Process` consumes this
JSON and converts section starts directly from seconds to the merged MIDI clock;
convert section seconds with the new merged clock, preserving their original time.
Keep Transformers pinned to 4.51.1: version 5 ignores `low_cpu_mem_usage=False`
and fails while initializing MuQ's audio filters with mixed CPU/meta tensors.
For Intel GPUs, use `uv sync --project tools --extra xpu --locked` and retain
`--extra xpu` when running commands. The optional extra selects official XPU
Torch/Torchaudio/Torchvision/Triton wheels; unrelated dependencies use PyPI.
`--device auto` tries CUDA with strictly more than 8 GiB free VRAM, then XPU,
MPS and CPU; explicit CUDA also enforces that floor. `--device xpu[:N]`
explicitly selects an Intel GPU and validates availability before loading the model.
Tests run with `uv run --project tools python -m unittest discover -s tools -p 'test_mark_song_segments.py'`
and exercise MIDI handling without model downloads.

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
fraction when a queued wipe starts. Accumulate elapsed beats from sampler
movement through the MIDI tempo map; do not capture a fixed seconds duration.
Use sampler positions directly for the star, without clock smoothing,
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
ones on slow frames. Use the sampler clock, freezing during pauses;
active wipes finish with real-time deltas after completion. A new song clears the
queue, reshuffles the palette order, and selects its first palette. Queued wipes
follow that song's shuffled order, preserving each outgoing color 2. Songs
without stage markers keep their randomly selected starting palette. Use seeded
RNGs for lifecycle/order tests; native GPU previews keep a deterministic cycle.

## Regenerating the dance

The JSON is roughly 9 MB. Inspect metadata or selected frames rather than dumping
it into context. Regenerate it through the tool instead of hand-editing vectors.

```sh
uv sync --project tools --locked
uv run --project tools python tools/extract_dance.py assets/animations/anime-dancing.gif \
  assets/animations/anime-dancing.json --source-bpm 120 \
  --beat-targets-dir assets/animations/anime-dancing --preview-dir /tmp/dance-preview
```

Install FFmpeg's `ffprobe` on `PATH`. Python requirements are NumPy and headless
OpenCV, used only offline. `tools/.venv/` is ignored. The tool excludes the cream
background and disconnected watermark, simplifies silhouette/interior edge paths,
bakes optical-flow/contour correspondence, and records the source SHA-256.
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

## Tempo dependency

`beat-this==1.1.0` and `madmom` at commit
`27f032e8947204902c675e5e341a3faf5dc86dae` are locked in the tools uv project.
The pinned madmom source supports Python 3.11 and NumPy 2; its old PyPI release
is incompatible. Beat This! is MIT licensed. Essentia, TensorFlow and the extra
CUDA 11/cuDNN 8 wheels have been removed. The Tsumugi project and Python 3.12
lockfile remain independent. Do not reintroduce runtime tempo analysis.

## Validation and workspace care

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
Beat-tracker tests exercise the real DBN minimum tempo and mock neural inference
without model downloads. MIDI tests cover beat-map rounding/drift, changing tempos
and preserved event seconds. Run the real tracker on sample audio after configuration changes.

Offline Python tests run with
`uv run --project tools --extra xpu python -m unittest discover -s tools -p 'test_*.py'`.
To also exercise the real Process CLI with deterministic model subprocesses, first
build the app with the required nightly flags/features, then set
`OSCILI_PROCESS_BINARY="$PWD/target/debug/oscili-bevy"` on that test command.
These integration cases verify all six inputs, untouched piano/drum velocities,
four specialized model choices, four velocity runs, tempo-map embedding, native stem
loudness markers from real WAV fixtures, cached reruns, and failure
recovery without replacing the previous merged MIDI.

For render changes, also run the native app and check File → Play with a matching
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
Set `OSCILI_VISUAL_CAPTURE_DIR` to retain them. It exercises dense-to-sparse pool
reuse, clearing, palette/coverage edits, portrait resizing, hidden/revealed
diamonds, gain/blend edits, completion, a temporary primary-window gap and bloom
at 0%/50%/100%. Compare captures from the same harness against the original source
on the same adapter, backend and scale. The test rejects stale artwork in empty
phases. CPU tests also compare a warmed compositor against a fresh compositor
through live edits and check diamond color invalidation while paused/hidden,
after completion and across primary-window gaps.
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
On a Wayland tiling compositor that refuses the GPU test's resize, use
`env -u WAYLAND_DISPLAY` for X11/XWayland resize verification.
The ignored `player::tests::native_playback_frame_times` benchmark runs the normal
native app with real audio, MIDI, bloom, dancer and toolbar. Set
`OSCILI_BENCHMARK_SONG` to any local audio file with a valid companion. It warms
up for five seconds, measures fifteen seconds and prints physical resolution,
average FPS, p50/p95/p99 milliseconds and 180/360 FPS budget coverage. Compare
the same song, GPU, window size and backend. Optional environment controls are
`OSCILI_BENCHMARK_FULL_OUTLINE=1`, `OSCILI_BENCHMARK_PRESENT_MODE=fifo|uncapped`,
`OSCILI_BENCHMARK_BLOOM=0..1`, and `OSCILI_BENCHMARK_GPU_TIMINGS=1` (profiling
adds overhead). `OSCILI_BENCHMARK_MSAA_WRITEBACK=1` restores the former camera
copies and `OSCILI_BENCHMARK_PARALLEL_SCHEDULES=1` restores the former parallel
system executors for comparison. `OSCILI_BENCHMARK_STAR=1` injects stage changes
for visual checks of continuous star growth during real audio playback; omit it
for performance comparisons of the unmodified song. Run with the required nightly flags/features and
`-- --ignored --exact --nocapture`; no model downloads or CPU counters are used.
The ignored `player::tests::native_audio_and_midi_pause_and_resume_from_the_same_playhead`
test uses a generated silent WAV/MIDI pair and a real Seedling audio device to
verify paused loading, pausing during lead-in, and sampler/MIDI resume positions.
The ignored `player::tests::native_audio_replay_starts_midi_from_zero_with_a_reused_sampler`
test forces a single-sampler pool and verifies replay starts at zero without
consuming the previous song's playhead or skipping its opening MIDI note.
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
prediction at all supported rates and the last-rate completion clock.
Transport tests exercise the seek bar and Play/Pause button, disabled controls,
original audio duration, cursor rebasing, and overlapping held-voice releases.

The root contains source media and example songs/MIDI pairs (`anime-dancing.mp4`,
`Shakah [7XgE1qprmeo].flac/.mid`, `kryos.flac/.mid`, and
`resonant.flac/.mid/.webm`). Preserve these files; do not make application startup
or tests depend on local song filenames. At the initial handoff the project and
media were untracked, so inspect `git status` before edits and do not mistake
untracked files for disposable artifacts. Do not clean, stage, or remove unrelated
files as part of a feature change. Temporary preview/QA files are not app assets.
