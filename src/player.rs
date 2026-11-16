use std::path::{Path, PathBuf};

use bevy::{
    asset::LoadState,
    ecs::system::SystemParam,
    prelude::*,
    tasks::{IoTaskPool, Task, block_on, poll_once},
};
use bevy_egui::input::EguiWantsInput;
use bevy_seedling::{
    firewheel::nodes::sampler::{PlaybackState, SamplerState},
    node::AudioState,
    pool::Sampler,
    prelude::{Audio, AudioSample, AudioTime, DurationSeconds, PlaybackSettings, SamplePlayer},
};

use crate::{
    midi::{self, MidiLoadResult, NoteKind},
    midi_playback::MidiPlayback,
    settings::VisualSettings,
};

pub struct MusicPlayerPlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MusicPlayerSystems;

impl Plugin for MusicPlayerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MusicPlayer>()
            .init_resource::<VisualSettings>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(
                Update,
                (
                    toggle_playback,
                    poll_song_dialog,
                    play_loaded_song,
                    update_song_playback,
                    track_completion,
                )
                    .chain()
                    .in_set(MusicPlayerSystems),
            );
    }
}

#[derive(Resource, Default)]
pub struct MusicPlayer {
    dialog: Option<Task<Option<PathBuf>>>,
    pending: Option<PendingSong>,
    current: Option<CurrentSong>,
    pub error: Option<String>,
}

struct PendingSong {
    path: PathBuf,
    sample: Handle<AudioSample>,
    midi_task: Task<MidiLoadResult>,
    midi: Option<MidiLoadResult>,
}

struct CurrentSong {
    path: PathBuf,
    entity: Option<Entity>,
    midi_status: String,
    visual_bpm: f64,
    tempo_source: &'static str,
    paused: bool,
}

#[derive(Component)]
struct Song;

/// Read a playhead only after the audio thread acknowledges this song's playback.
#[derive(SystemParam)]
pub struct SongAudio<'w, 's> {
    players: Query<'w, 's, (&'static Sampler, &'static PlaybackSettings)>,
    samplers: Query<'w, 's, &'static AudioState<SamplerState>>,
}

impl SongAudio<'_, '_> {
    pub fn position_seconds(&self, song: Entity) -> Option<f64> {
        let (sampler, settings) = self.players.get(song).ok()?;
        if !*settings.play {
            return None;
        }
        let state = &self.samplers.get(sampler.sampler()).ok()?.0;
        let (status, playback_id) = state.playback_state_and_id();
        // A pooled sampler can still report the previous song until its next audio block.
        // Consuming that playhead would skip this song's MIDI and freeze the dancer.
        if status != PlaybackState::Playing || playback_id != settings.play.id() {
            return None;
        }
        sampler.try_playhead_seconds().map(|position| position.0)
    }
}

impl MusicPlayer {
    pub fn song_entity(&self) -> Option<Entity> {
        self.current.as_ref().and_then(|song| song.entity)
    }

    pub fn is_paused(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|song| song.entity.is_some() && song.paused)
    }

    pub fn midi_status(&self) -> Option<&str> {
        self.current.as_ref().map(|song| song.midi_status.as_str())
    }

    pub fn tempo(&self) -> Option<(f64, &'static str)> {
        let song = self.current.as_ref()?;
        Some((song.visual_bpm, song.tempo_source))
    }

    pub fn set_visual_bpm(&mut self, bpm: f64) {
        if bpm.is_finite()
            && bpm > 0.0
            && let Some(song) = &mut self.current
        {
            song.visual_bpm = bpm;
            song.tempo_source = "manual";
        }
    }

    pub fn is_busy(&self) -> bool {
        self.dialog.is_some() || self.pending.is_some()
    }

    pub fn open_song_dialog(&mut self) {
        if self.is_busy() {
            return;
        }

        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose a song to play")
            .add_filter("Audio", &["mp3", "wav", "ogg", "flac"]);
        if let Ok(directory) = std::env::current_dir() {
            dialog = dialog.set_directory(directory);
        }
        let dialog = dialog.pick_file();

        self.error = None;
        self.dialog = Some(
            IoTaskPool::get()
                .spawn(async move { dialog.await.map(|file| file.path().to_path_buf()) }),
        );
    }

    pub fn status(&self) -> String {
        if self.dialog.is_some() {
            "Choose a song in the file dialog…".into()
        } else if let Some(pending) = &self.pending {
            format!("Loading: {}", song_name(&pending.path))
        } else if let Some(current) = &self.current {
            let state = if current.entity.is_some() {
                if current.paused { "Paused" } else { "Playing" }
            } else {
                "Finished"
            };
            format!("{state}: {}", song_name(&current.path))
        } else {
            "Choose File > Play to load a song.".into()
        }
    }
}

fn song_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn toggle_playback(
    keys: Res<ButtonInput<KeyCode>>,
    ui_input: Option<Res<EguiWantsInput>>,
    mut player: ResMut<MusicPlayer>,
) {
    if keys.just_pressed(KeyCode::Space)
        && !ui_input.is_some_and(|input| input.wants_any_keyboard_input())
        && let Some(song) = &mut player.current
        && song.entity.is_some()
    {
        song.paused = !song.paused;
    }
}

fn poll_song_dialog(mut player: ResMut<MusicPlayer>, server: Res<AssetServer>) {
    let Some(selection) = player
        .dialog
        .as_mut()
        .and_then(|task| block_on(poll_once(task)))
    else {
        return;
    };

    player.dialog = None;
    if let Some(path) = selection {
        // The native picker explicitly approves this file, including paths outside assets/.
        let sample = server
            .load_builder()
            .override_unapproved()
            .load(path.clone());
        let midi_path = path.clone();
        let midi_task = IoTaskPool::get().spawn(async move { midi::load_companion(&midi_path) });
        player.pending = Some(PendingSong {
            path,
            sample,
            midi_task,
            midi: None,
        });
    }
}

fn play_loaded_song(
    mut commands: Commands,
    mut player: ResMut<MusicPlayer>,
    server: Res<AssetServer>,
    audio_time: Option<Res<Time<Audio>>>,
    settings: Res<VisualSettings>,
) {
    let Some(mut pending) = player.pending.take() else {
        return;
    };

    if pending.midi.is_none() {
        pending.midi = block_on(poll_once(&mut pending.midi_task));
    }

    match server.load_state(pending.sample.id()) {
        LoadState::Loaded if pending.midi.is_some() => {
            let midi_bpm = match &pending.midi {
                Some(Ok(Some(companion))) => companion.sequence.bpm,
                _ => None,
            };
            if let Some(entity) = player.current.as_ref().and_then(|song| song.entity) {
                commands.entity(entity).try_despawn();
            }

            let mut song = commands.spawn((
                Song,
                Name::new(song_name(&pending.path)),
                SamplePlayer::new(pending.sample),
            ));
            let visual_bpm =
                midi_bpm.map_or(120.0, |bpm| if bpm <= 100.0 { bpm * 2.0 } else { bpm });
            let tempo_source = if midi_bpm.is_some() {
                "MIDI tempo"
            } else {
                "fallback"
            };
            info!(
                "Visual tempo: {visual_bpm:.1} BPM ({tempo_source}); one beat = {:.3}s",
                60.0 / visual_bpm
            );
            let midi_status = match pending.midi.take().expect("MIDI load task completed") {
                Ok(Some(mut companion)) => {
                    companion.sequence.set_visual_bpm(visual_bpm);
                    let count = companion
                        .sequence
                        .notes
                        .iter()
                        .filter(|note| note.kind == NoteKind::On)
                        .count();
                    let noun = if count == 1 { "note" } else { "notes" };
                    let status = format!("MIDI: {} ({count} {noun})", song_name(&companion.path));
                    info!(
                        "Loaded {} with {count} MIDI notes",
                        companion.path.display()
                    );
                    let mut playback = MidiPlayback::new(companion.sequence);
                    if let Some(time) = &audio_time {
                        let start = time.delay(DurationSeconds(playback.preroll_seconds()));
                        playback.schedule_start(start.0);
                    }
                    song.insert(PlaybackSettings::default().with_playback(false));
                    song.insert(playback);
                    status
                }
                Ok(None) => "MIDI: no matching .mid or .midi file found.".into(),
                Err(error) => {
                    warn!("Could not load companion MIDI: {error}");
                    format!("MIDI could not be loaded: {error}")
                }
            };
            let entity = song.id();
            info!("Playing {}", pending.path.display());
            player.current = Some(CurrentSong {
                path: pending.path,
                entity: Some(entity),
                midi_status,
                visual_bpm,
                tempo_source,
                paused: settings.start_songs_paused,
            });
        }
        LoadState::Failed(error) => {
            let message = format!("Could not load {}: {error}", song_name(&pending.path));
            warn!("{message}");
            player.error = Some(message);
        }
        _ => player.pending = Some(pending),
    }
}

fn update_song_playback(
    player: Res<MusicPlayer>,
    audio_time: Option<Res<Time<Audio>>>,
    mut songs: Query<(&mut PlaybackSettings, Option<&mut MidiPlayback>), With<Song>>,
) {
    let Some(current) = &player.current else {
        return;
    };
    let Some(entity) = current.entity else {
        return;
    };
    let Ok((mut settings, playback)) = songs.get_mut(entity) else {
        return;
    };
    let audio_now = audio_time.as_ref().map(|time| time.now().0);
    let ready = if let Some(mut playback) = playback {
        playback.set_paused(current.paused, audio_now);
        playback.ready_to_start(audio_now)
    } else {
        true
    };
    let play = !current.paused && ready;
    if play != *settings.play {
        if play {
            settings.play();
        } else {
            settings.pause();
        }
    }
}

fn track_completion(mut player: ResMut<MusicPlayer>, songs: Query<(), With<Song>>) {
    if let Some(current) = &mut player.current
        && let Some(entity) = current.entity
        && !songs.contains(entity)
    {
        current.entity = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::UnapprovedPathMode;
    use bevy_seedling::{
        context::SampleRate,
        sample::{AudioLoaderConfig, SampleLoader},
    };
    use std::{
        fs,
        num::NonZeroU32,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "oscili-player-test-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(path.join("assets")).unwrap();
            Self(path)
        }

        fn song(&self, name: &str) -> PathBuf {
            self.wav(name, &[0; 64])
        }

        fn wav(&self, name: &str, pcm: &[i16]) -> PathBuf {
            // A short mono PCM WAV, deliberately outside the configured assets directory.
            let data_bytes = u32::try_from(pcm.len() * 2).unwrap();
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&48_000u32.to_le_bytes());
            wav.extend_from_slice(&96_000u32.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_bytes.to_le_bytes());
            for sample in pcm {
                wav.extend_from_slice(&sample.to_le_bytes());
            }
            let path = self.0.join(name);
            fs::write(&path, wav).unwrap();
            path
        }

        fn app(&self) -> App {
            let mut app = App::new();
            app.add_plugins((
                MinimalPlugins,
                AssetPlugin {
                    file_path: self.0.join("assets").to_string_lossy().into_owned(),
                    unapproved_path_mode: UnapprovedPathMode::Deny,
                    ..default()
                },
                MusicPlayerPlugin,
            ))
            .init_asset::<AudioSample>()
            .register_asset_loader(SampleLoader::new(
                SampleRate::new(NonZeroU32::new(48_000).unwrap()),
                AudioLoaderConfig::default(),
            ));
            crate::configure_frame_schedules(&mut app);
            app
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn select(app: &mut App, path: Option<PathBuf>) {
        app.world_mut().resource_mut::<MusicPlayer>().dialog =
            Some(IoTaskPool::get().spawn(async move { path }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.world().resource::<MusicPlayer>().is_busy() {
            assert!(Instant::now() < deadline, "song selection did not finish");
            app.update();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn current_entity(app: &App) -> Entity {
        app.world()
            .resource::<MusicPlayer>()
            .current
            .as_ref()
            .unwrap()
            .entity
            .unwrap()
    }

    fn press_space(app: &mut App) {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.release(KeyCode::Space);
        keys.clear();
        keys.press(KeyCode::Space);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
    }

    #[test]
    fn space_pauses_and_resumes_audio_without_replacing_the_song() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        press_space(&mut app); // No song is a no-op.
        select(&mut app, Some(fixture.song("song.wav")));
        let entity = current_entity(&app);
        assert!(*app.world().get::<PlaybackSettings>(entity).unwrap().play);

        press_space(&mut app);
        assert!(app.world().resource::<MusicPlayer>().is_paused());
        assert!(!*app.world().get::<PlaybackSettings>(entity).unwrap().play);
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .status()
                .starts_with("Paused:")
        );
        app.update(); // Holding Space does not toggle repeatedly.
        assert!(app.world().resource::<MusicPlayer>().is_paused());
        select(&mut app, None);
        assert!(app.world().resource::<MusicPlayer>().is_paused());

        press_space(&mut app);
        assert!(!app.world().resource::<MusicPlayer>().is_paused());
        assert!(*app.world().get::<PlaybackSettings>(entity).unwrap().play);
        assert_eq!(current_entity(&app), entity);

        app.world_mut().entity_mut(entity).despawn();
        app.update();
        press_space(&mut app);
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .song_entity()
                .is_none()
        );
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .status()
                .starts_with("Finished:")
        );
    }

    #[test]
    fn start_paused_applies_to_new_songs_with_valid_missing_or_invalid_midi() {
        for companion in [None, Some(true), Some(false)] {
            let fixture = Fixture::new();
            let mut app = fixture.app();
            app.init_resource::<Time<Audio>>()
                .add_plugins(crate::midi_playback::MidiPlaybackPlugin);
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .start_songs_paused = true;
            let path = fixture.song("paused.wav");
            if let Some(valid) = companion {
                let midi: &[u8] = if valid {
                    b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0"
                } else {
                    b"not MIDI"
                };
                fs::write(path.with_extension("mid"), midi).unwrap();
            }
            select(&mut app, Some(path));
            let entity = current_entity(&app);
            assert!(app.world().resource::<MusicPlayer>().is_paused());
            assert!(!*app.world().get::<PlaybackSettings>(entity).unwrap().play);
            if companion == Some(true) {
                assert_eq!(
                    app.world()
                        .get::<MidiPlayback>(entity)
                        .unwrap()
                        .position_seconds(),
                    Some(-0.5)
                );
                let mut notes = app
                    .world_mut()
                    .query::<&crate::midi_playback::MidiNoteEntity>();
                assert_eq!(notes.iter(app.world()).count(), 0);
            }

            // Changing the default does not resume an already-loaded song.
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .start_songs_paused = false;
            app.update();
            assert!(app.world().resource::<MusicPlayer>().is_paused());
            press_space(&mut app);
            assert!(!app.world().resource::<MusicPlayer>().is_paused());
            assert_eq!(current_entity(&app), entity);
            assert_eq!(
                *app.world().get::<PlaybackSettings>(entity).unwrap().play,
                companion != Some(true)
            );

            select(&mut app, Some(fixture.song("next.wav")));
            assert!(!app.world().resource::<MusicPlayer>().is_paused());
            assert!(
                *app.world()
                    .get::<PlaybackSettings>(current_entity(&app))
                    .unwrap()
                    .play
            );
        }
    }

    #[test]
    #[ignore = "opens a native window, plays OSCILI_BENCHMARK_SONG and requires a display/GPU/audio device"]
    fn native_playback_frame_times() {
        use bevy::{
            app::AppExit, diagnostic::DiagnosticsStore, window::PresentMode, winit::WinitSettings,
        };

        #[derive(Resource)]
        struct Measurement {
            launched: Instant,
            started: Option<Instant>,
            frames: Vec<f64>,
            frame_started: Instant,
            main_seconds: f64,
            finished: bool,
        }

        fn measure(
            time: Res<Time<Real>>,
            player: Res<MusicPlayer>,
            playbacks: Query<&MidiPlayback>,
            mut measurement: ResMut<Measurement>,
            mut exit: MessageWriter<AppExit>,
            diagnostics: Res<DiagnosticsStore>,
            windows: Query<&Window>,
        ) {
            if measurement.finished {
                return;
            }
            assert!(
                measurement.launched.elapsed().as_secs() < 90,
                "benchmark timed out"
            );
            assert!(player.error.is_none(), "{:?}", player.error);
            let position = player
                .song_entity()
                .and_then(|song| playbacks.get(song).ok())
                .and_then(MidiPlayback::position_seconds);
            if !position.is_some_and(|seconds| seconds > 0.0) {
                assert!(
                    player.is_busy() || player.song_entity().is_some(),
                    "benchmark needs a song with a valid MIDI companion"
                );
                return;
            }
            let elapsed = measurement
                .started
                .get_or_insert_with(Instant::now)
                .elapsed();
            // Exclude loading, preroll and initial shader compilation. Measure the
            // normal app, including real audio/MIDI, bloom, dancer and toolbar.
            if elapsed < Duration::from_secs(5) {
                return;
            }
            measurement.frames.push(time.delta_secs_f64() * 1000.0);
            measurement.main_seconds += measurement.frame_started.elapsed().as_secs_f64();
            if elapsed < Duration::from_secs(20) {
                return;
            }
            measurement.finished = true;
            println!(
                "Mean main-world schedules: {:.3} ms",
                measurement.main_seconds * 1000.0 / measurement.frames.len() as f64
            );
            let window = windows.single().unwrap();
            println!(
                "Benchmark window: {}x{} physical pixels, scale {}, {:?}",
                window.physical_width(),
                window.physical_height(),
                window.scale_factor(),
                window.present_mode
            );
            for diagnostic in diagnostics.iter() {
                if let Some(average) = diagnostic.average() {
                    println!(
                        "Render diagnostic {}: {:.3}{}",
                        diagnostic.path(),
                        average,
                        diagnostic.suffix
                    );
                }
            }
            let frames = &mut measurement.frames;
            frames.sort_unstable_by(f64::total_cmp);
            let percentile =
                |fraction: f64| frames[((frames.len() - 1) as f64 * fraction) as usize];
            let mean = frames.iter().sum::<f64>() / frames.len() as f64;
            println!(
                "Playback benchmark: {} frames, {:.1} FPS, mean {:.3} ms, p50 {:.3} ms, p95 {:.3} ms, p99 {:.3} ms, {:.1}% within 180 FPS budget, {:.1}% within 360 FPS budget",
                frames.len(),
                1000.0 / mean,
                mean,
                percentile(0.5),
                percentile(0.95),
                percentile(0.99),
                frames.iter().filter(|&&ms| ms <= 1000.0 / 180.0).count() as f64
                    / frames.len() as f64
                    * 100.0,
                frames.iter().filter(|&&ms| ms <= 1000.0 / 360.0).count() as f64
                    / frames.len() as f64
                    * 100.0,
            );
            exit.write(AppExit::Success);
        }

        let path = PathBuf::from(
            std::env::var_os("OSCILI_BENCHMARK_SONG")
                .expect("set OSCILI_BENCHMARK_SONG to an audio file with a MIDI companion"),
        )
        .canonicalize()
        .unwrap();
        let mut app = crate::visualizer_app();
        if std::env::var_os("OSCILI_BENCHMARK_STAR").is_some() {
            use crate::midi_playback::{MidiPlaybackSystems, MidiSongStageEvent};
            app.add_systems(
                Update,
                (|player: Res<MusicPlayer>,
                  playbacks: Query<&MidiPlayback>,
                  mut stages: MessageWriter<MidiSongStageEvent>,
                  mut index: Local<usize>| {
                    let Some(song) = player.song_entity() else {
                        return;
                    };
                    let Some(position) = playbacks
                        .get(song)
                        .ok()
                        .and_then(MidiPlayback::position_seconds)
                    else {
                        return;
                    };
                    if position >= 2.0 + *index as f64 * 3.0 {
                        stages.write(MidiSongStageEvent {
                            song,
                            seconds: position,
                            label: format!("preview-{}", *index),
                        });
                        *index += 1;
                    }
                })
                .after(MidiPlaybackSystems)
                .before(crate::scene_theme::SceneThemeSystems),
            );
        }
        if std::env::var_os("OSCILI_BENCHMARK_PARALLEL_SCHEDULES").is_some() {
            use bevy::ecs::schedule::{MultiThreadedExecutor, ScheduleLabel};
            for label in [PreUpdate.intern(), Update.intern(), PostUpdate.intern()] {
                app.edit_schedule(label, |schedule| {
                    schedule.set_executor(MultiThreadedExecutor::new());
                });
            }
            app.get_sub_app_mut(bevy::render::RenderApp)
                .unwrap()
                .edit_schedule(bevy::render::Render, |schedule| {
                    schedule.set_executor(MultiThreadedExecutor::new());
                });
        }
        if std::env::var_os("OSCILI_BENCHMARK_GPU_TIMINGS").is_some() {
            app.add_plugins(bevy::render::diagnostic::RenderDiagnosticsPlugin);
        }
        if let Ok(bloom) = std::env::var("OSCILI_BENCHMARK_BLOOM") {
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .bloom_amount = bloom.parse::<f32>().unwrap();
        }
        app.insert_resource(WinitSettings::continuous())
            .insert_resource(Measurement {
                launched: Instant::now(),
                started: None,
                frames: Vec::new(),
                frame_started: Instant::now(),
                main_seconds: 0.0,
                finished: false,
            })
            .add_systems(
                PostStartup,
                move |mut player: ResMut<MusicPlayer>,
                      mut windows: Query<&mut Window>,
                      mut cameras: Query<&mut Camera>| {
                    player.dialog = Some(IoTaskPool::get().spawn({
                        let path = path.clone();
                        async move { Some(path) }
                    }));
                    if let Some(mode) = std::env::var_os("OSCILI_BENCHMARK_PRESENT_MODE") {
                        windows.single_mut().unwrap().present_mode = match mode.to_str().unwrap() {
                            "fifo" => PresentMode::Fifo,
                            "uncapped" => PresentMode::AutoNoVsync,
                            _ => panic!("OSCILI_BENCHMARK_PRESENT_MODE must be fifo or uncapped"),
                        };
                    }
                    if std::env::var_os("OSCILI_BENCHMARK_MSAA_WRITEBACK").is_some() {
                        for mut camera in &mut cameras {
                            camera.msaa_writeback = bevy::camera::MsaaWriteback::Auto;
                        }
                    }
                },
            )
            .add_systems(First, |mut measurement: ResMut<Measurement>| {
                measurement.frame_started = Instant::now()
            })
            .add_systems(Last, measure);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .dancer
            .full_outline = std::env::var_os("OSCILI_BENCHMARK_FULL_OUTLINE").is_some();
        assert!(app.run().is_success());
    }

    #[test]
    #[ignore = "requires a working native audio device"]
    fn native_audio_and_midi_pause_and_resume_from_the_same_playhead() {
        use bevy_seedling::pool::Sampler;

        let fixture = Fixture::new();
        let path = fixture.wav("native pause.wav", &vec![0; 48_000 * 5]);
        fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
        let mut app = fixture.app();
        app.add_plugins((
            bevy::transform::TransformPlugin,
            bevy_seedling::SeedlingPlugins,
            crate::midi_playback::MidiPlaybackPlugin,
        ));
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .start_songs_paused = true;
        app.finish();
        app.cleanup();
        select(&mut app, Some(path));
        let entity = current_entity(&app);

        let pump = |app: &mut App, seconds: f64| {
            let end = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < end {
                app.update();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump(&mut app, 0.7); // A paused load must outlast the entire lead-in silently.
        assert!(!app.world().get::<Sampler>(entity).unwrap().is_playing());
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds(),
            Some(-0.5)
        );

        press_space(&mut app);
        pump(&mut app, 0.2);
        assert!(!app.world().get::<Sampler>(entity).unwrap().is_playing());
        let position = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!((-0.5..0.0).contains(&position));
        press_space(&mut app); // Pause again halfway through the lead-in.
        pump(&mut app, 0.5);
        assert!(!app.world().get::<Sampler>(entity).unwrap().is_playing());
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds(),
            Some(position)
        );

        press_space(&mut app);
        pump(&mut app, 0.7);
        assert!(app.world().get::<Sampler>(entity).unwrap().is_playing());
        press_space(&mut app);
        let visual_position = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds();
        pump(&mut app, 0.1); // Allow the audio thread to acknowledge the pause.
        let sampler = app.world().get::<Sampler>(entity).unwrap();
        assert!(!sampler.is_playing());
        let audio_position = sampler.try_playhead_seconds().unwrap();
        assert!(audio_position.0 > 0.0);
        pump(&mut app, 0.2);
        assert_eq!(
            app.world()
                .get::<Sampler>(entity)
                .unwrap()
                .try_playhead_seconds()
                .unwrap(),
            audio_position
        );
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds(),
            visual_position
        );

        press_space(&mut app);
        pump(&mut app, 0.2);
        assert!(app.world().get::<Sampler>(entity).unwrap().is_playing());
        let resumed = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!(resumed > audio_position.0 && resumed < audio_position.0 + 0.4);
        assert_eq!(current_entity(&app), entity);
    }

    #[test]
    #[ignore = "requires a working native audio device"]
    fn native_audio_replay_starts_midi_from_zero_with_a_reused_sampler() {
        let fixture = Fixture::new();
        let path = fixture.wav("native replay.wav", &vec![0; 48_000 * 5]);
        fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
        let mut app = fixture.app();
        app.insert_resource(bevy_seedling::prelude::DefaultPoolSize(1..=1))
            .add_plugins((
                bevy::transform::TransformPlugin,
                bevy_seedling::SeedlingPlugins,
                crate::midi_playback::MidiPlaybackPlugin,
            ));
        app.finish();
        app.cleanup();

        let wait_for_position = |app: &mut App, minimum: f64| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                app.update();
                let entity = current_entity(app);
                if let Some(position) = app
                    .world()
                    .get::<MidiPlayback>(entity)
                    .unwrap()
                    .position_seconds()
                    && position >= minimum
                {
                    break position;
                }
                assert!(Instant::now() < deadline, "audio did not start");
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        select(&mut app, Some(path.clone()));
        wait_for_position(&mut app, 0.75);
        let first = current_entity(&app);
        let sampler = app.world().get::<Sampler>(first).unwrap().sampler();
        select(&mut app, Some(path));
        let replay = current_entity(&app);
        assert_ne!(first, replay);
        assert_eq!(
            app.world().get::<Sampler>(replay).unwrap().sampler(),
            sampler
        );
        let position = wait_for_position(&mut app, 0.02);
        assert!(
            position < 0.3,
            "replay inherited a stale playhead: {position}"
        );
        let mut notes = app
            .world_mut()
            .query::<&crate::midi_playback::MidiNoteEntity>();
        assert_eq!(notes.iter(app.world()).count(), 1);
    }

    #[test]
    fn audio_only_songs_use_fallback_bpm_without_analysis() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        select(&mut app, Some(fixture.song("audio without midi.wav")));
        assert_eq!(
            app.world().resource::<MusicPlayer>().tempo(),
            Some((120.0, "fallback"))
        );
        assert!(
            app.world()
                .get::<MidiPlayback>(current_entity(&app))
                .is_none()
        );
    }

    #[test]
    fn loaded_midi_tempos_below_100_are_doubled_for_visuals_only() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        for (micros_per_beat, expected_visual_bpm) in [
            (1_500_000, 80.0),
            (1_000_000, 120.0),
            (750_000, 160.0),
            (599_999, 100.00016666694445),
            (600_000, 200.0),
            (461_538, 130.0),
            (300_000, 200.0),
        ] {
            let path = fixture.song(&format!("song with tempo {micros_per_beat}.wav"));
            let smf = midly::Smf {
                header: midly::Header::new(
                    midly::Format::SingleTrack,
                    midly::Timing::Metrical(480.into()),
                ),
                tracks: vec![vec![
                    midly::TrackEvent {
                        delta: 0.into(),
                        kind: midly::TrackEventKind::Meta(midly::MetaMessage::Tempo(
                            micros_per_beat.into(),
                        )),
                    },
                    midly::TrackEvent {
                        delta: 0.into(),
                        kind: midly::TrackEventKind::Midi {
                            channel: 0.into(),
                            message: midly::MidiMessage::NoteOn {
                                key: 64.into(),
                                vel: 90.into(),
                            },
                        },
                    },
                    midly::TrackEvent {
                        delta: 480.into(),
                        kind: midly::TrackEventKind::Midi {
                            channel: 0.into(),
                            message: midly::MidiMessage::NoteOn {
                                key: 60.into(),
                                vel: 90.into(),
                            },
                        },
                    },
                    midly::TrackEvent {
                        delta: 0.into(),
                        kind: midly::TrackEventKind::Meta(midly::MetaMessage::EndOfTrack),
                    },
                ]],
            };
            let mut bytes = Vec::new();
            smf.write_std(&mut bytes).unwrap();
            let midi_path = path.with_extension("mid");
            fs::write(&midi_path, &bytes).unwrap();
            let sequence = crate::midi::MidiSequence::parse(&bytes).unwrap();
            let original_beat = f64::from(micros_per_beat) / 1_000_000.0;
            assert!((sequence.bpm.unwrap() - 60.0 / original_beat).abs() < 1e-9);
            assert!((sequence.notes[1].seconds - original_beat).abs() < 1e-9);
            assert!((sequence.notes[1].approach_seconds).abs() < 1e-9);

            select(&mut app, Some(path));
            let (bpm, source) = app.world().resource::<MusicPlayer>().tempo().unwrap();
            println!("left: {}, right: {}", bpm, expected_visual_bpm);
            assert!((bpm - expected_visual_bpm).abs() < 0.001);
            assert_eq!(source, "MIDI tempo");
            let playback = app
                .world()
                .get::<MidiPlayback>(current_entity(&app))
                .unwrap();
            assert!((playback.preroll_seconds() - 60.0 / expected_visual_bpm).abs() < 1e-6);
            assert_eq!(fs::read(&midi_path).unwrap(), bytes);
        }

        app.world_mut()
            .resource_mut::<MusicPlayer>()
            .set_visual_bpm(80.0);
        assert_eq!(
            app.world().resource::<MusicPlayer>().tempo(),
            Some((80.0, "manual"))
        );
    }

    #[test]
    fn loads_external_song_and_replaces_previous_player() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        select(&mut app, Some(fixture.song("first song.wav")));
        let first = current_entity(&app);
        assert!(app.world().get::<SamplePlayer>(first).is_some());

        select(&mut app, Some(fixture.song("second song.wav")));
        let second = current_entity(&app);
        assert_ne!(first, second);
        assert!(app.world().get_entity(first).is_err());
        assert!(app.world().get::<SamplePlayer>(second).is_some());
        assert!(app.world().resource::<MusicPlayer>().error.is_none());
    }

    #[test]
    fn replay_ignores_the_pooled_samplers_previous_playhead_until_acknowledged() {
        use bevy::ecs::system::RunSystemOnce;
        use bevy_seedling::{
            firewheel::{
                StreamInfo,
                node::{AudioNode, AudioNodeInfoInner, ConstructProcessorContext, NodeID},
                nodes::sampler::{PlayFrom, SamplerConfig, SamplerNode},
            },
            pool::SamplerOf,
        };

        // Construct the real processor's shared state without a native audio device.
        // Reusing that state reproduces the period before the next audio block arrives.
        let report = |state: Option<SamplerState>, settings: &PlaybackSettings, seconds| {
            let node = SamplerNode {
                play: settings.play,
                play_from: PlayFrom::Seconds(seconds),
                ..default()
            };
            let config = SamplerConfig::default();
            let mut info: AudioNodeInfoInner = node.info(&config).unwrap().into();
            if let Some(state) = state {
                info.custom_state = Some(Box::new(state));
            }
            let stream = StreamInfo {
                sample_rate: NonZeroU32::new(48_000).unwrap(),
                ..default()
            };
            let processor = node
                .construct_processor(
                    &config,
                    ConstructProcessorContext::new(
                        NodeID::DANGLING,
                        &stream,
                        &mut info.custom_state,
                    ),
                )
                .unwrap();
            drop(processor);
            info.custom_state
                .as_ref()
                .unwrap()
                .downcast_ref::<SamplerState>()
                .unwrap()
                .clone()
        };
        let position = |app: &mut App| {
            app.world_mut()
                .run_system_once(|player: Res<MusicPlayer>, audio: SongAudio| {
                    audio.position_seconds(player.song_entity().unwrap())
                })
                .unwrap()
        };

        for with_midi in [false, true] {
            let fixture = Fixture::new();
            let mut app = fixture.app();
            app.insert_resource(SampleRate::new(NonZeroU32::new(48_000).unwrap()))
                .init_resource::<Time<Audio>>()
                .add_plugins(crate::midi_playback::MidiPlaybackPlugin);
            let path = fixture.song("replay.wav");
            select(&mut app, Some(path.clone()));
            let first = current_entity(&app);
            let old_settings = app.world().get::<PlaybackSettings>(first).unwrap().clone();
            let state = report(None, &old_settings, 30.0);
            let sampler = app
                .world_mut()
                .spawn((AudioState(state.clone()), SamplerOf(first)))
                .id();
            assert_eq!(position(&mut app), Some(30.0));

            if with_midi {
                fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
            }
            select(&mut app, Some(path));
            let replay = current_entity(&app);
            assert_ne!(first, replay);
            app.world_mut()
                .entity_mut(sampler)
                .insert(SamplerOf(replay));
            app.update();
            assert_eq!(position(&mut app), None);
            if with_midi {
                let mut playback = app.world_mut().get_mut::<MidiPlayback>(replay).unwrap();
                assert_eq!(playback.position_seconds(), Some(-0.5));
                playback.schedule_start(0.0); // Finish the replay's own lead-in.
            }
            app.update();
            assert_eq!(position(&mut app), None); // Still the old playback ID.
            assert!(
                app.world()
                    .resource::<Messages<crate::midi_playback::MidiNoteEvent>>()
                    .is_empty()
            );
            if with_midi {
                assert!(
                    app.world()
                        .get::<MidiPlayback>(replay)
                        .unwrap()
                        .position_seconds()
                        .unwrap()
                        < 0.0
                );
            }

            let new_settings = app.world().get::<PlaybackSettings>(replay).unwrap().clone();
            report(Some(state), &new_settings, 0.02);
            app.update();
            assert_eq!(position(&mut app), Some(0.02));
            if with_midi {
                assert_eq!(
                    app.world()
                        .get::<MidiPlayback>(replay)
                        .unwrap()
                        .position_seconds(),
                    Some(0.02)
                );
                let mut notes = app
                    .world_mut()
                    .query::<&crate::midi_playback::MidiNoteEntity>();
                assert_eq!(notes.iter(app.world()).count(), 1);
            }
        }
    }

    #[test]
    fn cancelled_or_corrupt_selection_keeps_current_song() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        select(&mut app, Some(fixture.song("good.wav")));
        let current = current_entity(&app);

        select(&mut app, None);
        assert_eq!(current_entity(&app), current);
        assert!(app.world().resource::<MusicPlayer>().error.is_none());

        let corrupt = fixture.0.join("corrupt.wav");
        fs::write(&corrupt, b"not an audio file").unwrap();
        select(&mut app, Some(corrupt));
        assert_eq!(current_entity(&app), current);
        assert!(app.world().get::<SamplePlayer>(current).is_some());
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .error
                .as_ref()
                .is_some_and(|message| message.contains("corrupt.wav"))
        );
    }

    #[test]
    fn companion_midi_is_loaded_before_playback_and_attached_to_the_song() {
        let fixture = Fixture::new();
        let path = fixture.song("song with notes.wav");
        // Format 0, 480 ticks per beat, one note-on and a note-off after one beat.
        fs::write(path.with_extension("MIDI"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
        let mut app = fixture.app();
        select(&mut app, Some(path));
        let entity = current_entity(&app);
        assert!(app.world().get::<MidiPlayback>(entity).is_some());
        assert_eq!(
            app.world().resource::<MusicPlayer>().tempo(),
            Some((120.0, "fallback"))
        );
        let status = app.world().resource::<MusicPlayer>().midi_status().unwrap();
        assert!(
            status
                .to_ascii_lowercase()
                .contains("song with notes.midi (1 note)"),
            "{status}"
        );
    }

    #[test]
    fn missing_or_invalid_midi_does_not_prevent_audio_playback() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        select(&mut app, Some(fixture.song("no midi.wav")));
        assert!(
            app.world()
                .get::<SamplePlayer>(current_entity(&app))
                .is_some()
        );
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .midi_status()
                .unwrap()
                .contains("no matching")
        );

        let path = fixture.song("bad midi.wav");
        fs::write(path.with_extension("mid"), b"not MIDI").unwrap();
        select(&mut app, Some(path));
        let entity = current_entity(&app);
        assert!(app.world().get::<SamplePlayer>(entity).is_some());
        assert!(app.world().get::<MidiPlayback>(entity).is_none());
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .midi_status()
                .unwrap()
                .contains("could not be loaded")
        );
        assert!(app.world().resource::<MusicPlayer>().error.is_none());
    }
}
