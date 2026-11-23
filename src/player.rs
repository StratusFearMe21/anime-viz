use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(not(target_arch = "wasm32"))]
use bevy::{
    asset::LoadState,
    audio::{Decodable, Source},
};
use bevy::{
    ecs::system::SystemParam,
    prelude::*,
    tasks::{IoTaskPool, Task, block_on, poll_once},
};
use bevy_egui::input::EguiWantsInput;

use crate::{
    midi,
    midi_playback::{MidiPlayback, MidiPlaybackData, MidiSeekEvent},
    settings::VisualSettings,
};

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
use browser::{SongLibrary, SongLoader};

pub struct MusicPlayerPlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MusicPlayerSystems;

impl Plugin for MusicPlayerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MusicPlayer>()
            .add_message::<MidiSeekEvent>()
            .init_resource::<VisualSettings>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(
                Update,
                (
                    toggle_playback,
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
    #[cfg(not(target_arch = "wasm32"))]
    dialog: Option<Task<Option<SongSelection>>>,
    #[cfg(not(target_arch = "wasm32"))]
    pending: Option<PendingSong>,
    #[cfg(target_arch = "wasm32")]
    library: SongLibrary,
    current: Option<CurrentSong>,
    pub error: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
type SongSelection = PathBuf;

#[cfg(not(target_arch = "wasm32"))]
struct PendingSong {
    path: PathBuf,
    sample: Handle<AudioSource>,
    midi_task: Task<PreparedMidiResult>,
    midi: Option<PreparedMidiResult>,
    audio_task: Option<Task<Result<f64, String>>>,
    duration_seconds: Option<f64>,
}

struct LoadedSong<S = Handle<AudioSource>> {
    path: PathBuf,
    sample: S,
    midi: PreparedMidiResult,
    duration_seconds: f64,
}

type PreparedMidiResult = Result<Option<PreparedCompanion>, String>;

struct PreparedCompanion {
    path: PathBuf,
    data: Arc<MidiPlaybackData>,
}

struct CurrentSong {
    path: PathBuf,
    entity: Option<Entity>,
    midi_status: String,
    visual_bpm: f64,
    tempo_source: &'static str,
    paused: bool,
    playback_speed: f64,
    sample: Handle<AudioSource>,
    playback_data: Option<Arc<MidiPlaybackData>>,
    duration_seconds: f64,
    position_seconds: f64,
    requested_seek: Option<f64>,
    audio_seek: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub struct PlaybackProgress {
    pub position: f64,
    pub duration: f64,
    pub playing: bool,
}

type SongPlaybackData = (
    &'static mut PlaybackSettings,
    Option<&'static mut MidiPlayback>,
    Option<&'static AudioSink>,
    &'static mut SourceTime,
);

/// Convert Bevy's sink-time seconds to the original MIDI/source-song clock.
/// The only moving input is AudioSink::position(); this stores rate/seek anchors.
#[derive(Component)]
struct SourceTime {
    sink_anchor: f64,
    source_anchor: f64,
    speed: f64,
}

impl SourceTime {
    fn new(speed: f64) -> Self {
        Self {
            sink_anchor: 0.0,
            source_anchor: 0.0,
            speed,
        }
    }
    fn seconds(&self, sink: &AudioSink) -> f64 {
        self.at(sink.position().as_secs_f64())
    }
    fn at(&self, sink_seconds: f64) -> f64 {
        self.source_anchor + (sink_seconds - self.sink_anchor).max(0.0) * self.speed
    }
    fn rebase(&mut self, sink_seconds: f64, source_seconds: f64, speed: f64) {
        self.sink_anchor = sink_seconds;
        self.source_anchor = source_seconds;
        self.speed = speed;
    }
}

fn audio_bundle(
    sample: &Handle<AudioSource>,
    speed: f64,
) -> (AudioPlayer, PlaybackSettings, SourceTime) {
    (
        AudioPlayer::new(sample.clone()),
        PlaybackSettings::ONCE.paused().with_speed(speed as f32),
        SourceTime::new(speed),
    )
}

fn audio_bundle_at(
    sample: &Handle<AudioSource>,
    speed: f64,
    seconds: f64,
) -> (AudioPlayer, PlaybackSettings, SourceTime) {
    let (player, settings, time) = audio_bundle(sample, speed);
    #[cfg(target_arch = "wasm32")]
    let (settings, time) = {
        // Rodio's blocking sink seek waits for the audio callback, which runs
        // on the same event loop in a single-threaded browser build.
        let settings = settings.with_start_position(std::time::Duration::from_secs_f64(seconds));
        let mut time = time;
        time.rebase(0.0, seconds, speed);
        (settings, time)
    };
    #[cfg(not(target_arch = "wasm32"))]
    let _ = seconds;
    (player, settings, time)
}

#[derive(SystemParam)]
struct PlaybackControl<'w, 's> {
    songs: Query<'w, 's, SongPlaybackData, With<Song>>,
    commands: Commands<'w, 's>,
    seeks: MessageWriter<'w, MidiSeekEvent>,
}

/// Advance effects in source-song seconds after audio playback finishes.
/// While playing, effects read the shared playback position published through MIDI.
#[derive(SystemParam)]
pub struct PlaybackTime<'w> {
    real: Res<'w, Time<Real>>,
    player: Option<Res<'w, MusicPlayer>>,
}

impl PlaybackTime<'_> {
    pub fn delta_seconds(&self) -> f64 {
        self.real.delta_secs_f64() * self.player.as_ref().map_or(1.0, |p| p.playback_speed())
    }
}

#[derive(Component)]
struct Song;

/// Sample Bevy's audio sink once for the shared playback clock.
#[derive(SystemParam)]
pub(crate) struct AudioPlayhead<'w, 's> {
    players: Query<'w, 's, (&'static AudioSink, &'static SourceTime)>,
}

impl AudioPlayhead<'_, '_> {
    pub fn position_seconds(&self, song: Entity) -> Option<f64> {
        let (sink, time) = self.players.get(song).ok()?;
        (!sink.is_paused() && !sink.empty()).then(|| time.seconds(sink))
    }
}

impl MusicPlayer {
    /// Offline rendering uses the regular visual systems, without an audio device.
    #[cfg(feature = "video-export")]
    pub(crate) fn for_export(song: Entity) -> Self {
        Self {
            current: Some(CurrentSong {
                path: PathBuf::new(),
                entity: Some(song),
                midi_status: String::new(),
                visual_bpm: 120.0,
                tempo_source: "MIDI",
                paused: false,
                playback_speed: 1.0,
                sample: Handle::default(),
                playback_data: None,
                duration_seconds: 0.0,
                position_seconds: 0.0,
                requested_seek: None,
                audio_seek: None,
            }),
            ..default()
        }
    }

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

    pub fn playback_speed(&self) -> f64 {
        self.current
            .as_ref()
            .map_or(1.0, |song| song.playback_speed)
    }

    pub fn progress(&self) -> Option<PlaybackProgress> {
        let song = self.current.as_ref()?;
        Some(PlaybackProgress {
            position: song.position_seconds,
            duration: song.duration_seconds,
            playing: song.entity.is_some() && !song.paused,
        })
    }

    pub fn toggle_pause(&mut self) {
        if let Some(song) = &mut self.current {
            if song.entity.is_some() {
                song.paused = !song.paused;
            } else {
                song.paused = false;
                song.requested_seek = Some(0.0);
            }
        }
    }

    pub fn seek_to(&mut self, seconds: f64) {
        if seconds.is_finite()
            && let Some(song) = &mut self.current
        {
            song.requested_seek = Some(seconds.clamp(0.0, song.duration_seconds));
        }
    }

    pub(crate) fn update_midi_tempo(&mut self, entity: Entity, bpm: f64) {
        if let Some(song) = &mut self.current
            && song.entity == Some(entity)
        {
            song.visual_bpm = bpm;
        }
    }

    pub fn is_busy(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        return self.library.is_loading();
        #[cfg(not(target_arch = "wasm32"))]
        return self.pending.is_some() || self.dialog.is_some();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_song_dialog(&mut self) {
        if self.is_busy() {
            return;
        }

        self.error = None;
        self.dialog = Some(open_song_dialog());
    }

    #[cfg(target_arch = "wasm32")]
    pub fn open_song_dialog(&mut self) {
        self.error = None;
        self.library.open();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn show_song_library(&mut self, context: &bevy_egui::egui::Context) {
        self.library.show(context);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn poll_selection(&mut self) -> Option<SongSelection> {
        let selection = block_on(poll_once(self.dialog.as_mut()?))?;
        self.dialog = None;
        selection
    }

    pub fn status(&self) -> String {
        #[cfg(not(target_arch = "wasm32"))]
        if self.dialog.is_some() {
            return "Choose a song in the file dialog…".into();
        }
        #[cfg(target_arch = "wasm32")]
        if self.library.is_loading() {
            return "Preparing song…".into();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pending) = &self.pending {
            return format!("Loading: {}", song_name(&pending.path));
        }
        if let Some(current) = &self.current {
            let state = if current.entity.is_some() {
                if current.paused { "Paused" } else { "Playing" }
            } else {
                "Finished"
            };
            format!("{state}: {}", song_name(&current.path))
        } else {
            "Click Play… to load a song.".into()
        }
    }
}

fn song_name(path: &Path) -> String {
    #[cfg(target_arch = "wasm32")]
    let path = path.as_os_str();
    #[cfg(not(target_arch = "wasm32"))]
    let path = path.file_name().unwrap_or(path.as_os_str());
    path.to_string_lossy().into_owned()
}

fn toggle_playback(
    keys: Res<ButtonInput<KeyCode>>,
    ui_input: Option<Res<EguiWantsInput>>,
    mut player: ResMut<MusicPlayer>,
) {
    if keys.just_pressed(KeyCode::Space)
        && player.song_entity().is_some()
        && !ui_input.is_some_and(|input| input.wants_any_keyboard_input())
    {
        player.toggle_pause();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn open_song_dialog() -> Task<Option<SongSelection>> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose a song to play")
        .add_filter("Audio", &["mp3", "wav", "ogg", "flac"]);
    if let Ok(directory) = std::env::current_dir() {
        dialog = dialog.set_directory(directory);
    }
    let dialog = dialog.pick_file();
    IoTaskPool::get().spawn(async move { dialog.await.map(|file| file.path().to_path_buf()) })
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(SystemParam)]
struct SongLoader<'w> {
    server: Res<'w, AssetServer>,
    samples: Res<'w, Assets<AudioSource>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SongLoader<'_> {
    fn take_ready(&mut self, player: &mut MusicPlayer) -> Result<Option<LoadedSong>, String> {
        if let Some(path) = player.poll_selection() {
            player.pending = Some(PendingSong::new(path, &self.server));
        }
        let Some(pending) = &mut player.pending else {
            return Ok(None);
        };
        match pending.poll(&self.server, &self.samples) {
            Ok(None) => Ok(None),
            Ok(Some((duration_seconds, midi))) => {
                let pending = player.pending.take().expect("pending song");
                Ok(Some(LoadedSong {
                    path: pending.path,
                    sample: pending.sample,
                    duration_seconds,
                    midi,
                }))
            }
            Err(error) => {
                let message = format!("Could not load {}: {error}", song_name(&pending.path));
                player.pending = None;
                Err(message)
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PendingSong {
    fn new(path: PathBuf, server: &AssetServer) -> Self {
        // The native picker explicitly approves this file, including paths outside assets/.
        let sample = server
            .load_builder()
            .override_unapproved()
            .load(path.clone());
        let midi_path = path.clone();
        let midi_task = IoTaskPool::get().spawn(async move {
            midi::load_companion(&midi_path).map(|companion| {
                companion.map(|companion| PreparedCompanion {
                    path: companion.path,
                    data: Arc::new(MidiPlaybackData::new(companion.sequence)),
                })
            })
        });
        Self {
            path,
            sample,
            midi_task,
            midi: None,
            audio_task: None,
            duration_seconds: None,
        }
    }

    fn poll(
        &mut self,
        server: &AssetServer,
        samples: &Assets<AudioSource>,
    ) -> Result<Option<(f64, PreparedMidiResult)>, String> {
        if self.midi.is_none() {
            self.midi = block_on(poll_once(&mut self.midi_task));
        }
        match server.load_state(self.sample.id()) {
            LoadState::Loaded => {}
            LoadState::Failed(error) => return Err(error.to_string()),
            _ => return Ok(None),
        }
        if self.duration_seconds.is_none() {
            let task = self.audio_task.get_or_insert_with(|| {
                let source = samples
                    .get(&self.sample)
                    .expect("loaded audio asset")
                    .clone();
                IoTaskPool::get().spawn(async move { audio_duration(source) })
            });
            let Some(result) = block_on(poll_once(task)) else {
                return Ok(None);
            };
            self.duration_seconds = Some(result?);
        }
        Ok(self.duration_seconds.zip(self.midi.take()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn audio_duration(source: AudioSource) -> Result<f64, String> {
    std::panic::catch_unwind(|| decoded_duration(source.decoder()))
        .unwrap_or_else(|_| Err("Invalid or unsupported audio file".into()))
}

#[cfg(not(target_arch = "wasm32"))]
fn decoded_duration(decoder: impl Source) -> Result<f64, String> {
    let rate = f64::from(decoder.sample_rate().get());
    let channels = f64::from(decoder.channels().get());
    let seconds = decoder.total_duration().map_or_else(
        || decoder.count() as f64 / (rate * channels),
        |duration| duration.as_secs_f64(),
    );
    if seconds > 0.0 && seconds.is_finite() {
        Ok(seconds)
    } else {
        Err("Audio is empty or has an invalid duration".into())
    }
}

fn play_loaded_song(
    mut commands: Commands,
    mut player: ResMut<MusicPlayer>,
    mut loader: SongLoader,
    audio_time: Option<Res<Time<Real>>>,
    settings: Res<VisualSettings>,
) {
    let loaded = match loader.take_ready(&mut player) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => return,
        Err(error) => {
            warn!("{error}");
            player.error = Some(error);
            return;
        }
    };

    let midi_bpm = match &loaded.midi {
        Ok(Some(companion)) => companion.data.sequence.bpm,
        _ => None,
    };
    if let Some(entity) = player.current.as_ref().and_then(|song| song.entity) {
        commands.entity(entity).try_despawn();
    }

    let playback_speed = settings.playback_speed();
    let mut song = commands.spawn((
        Song,
        Name::new(song_name(&loaded.path)),
        audio_bundle(&loaded.sample, playback_speed),
    ));
    let visual_bpm = midi_bpm.unwrap_or(120.0);
    let tempo_source = if midi_bpm.is_some() {
        "MIDI tempo"
    } else {
        "fallback"
    };
    info!(
        "Visual tempo: {visual_bpm:.1} BPM ({tempo_source}); one beat = {:.3}s",
        60.0 / visual_bpm
    );
    let mut playback_data = None;
    let midi_status = match loaded.midi {
        Ok(Some(companion)) => {
            let count = companion.data.note_count;
            let noun = if count == 1 { "note" } else { "notes" };
            let status = format!("MIDI: {} ({count} {noun})", song_name(&companion.path));
            info!(
                "Loaded {} with {count} MIDI notes",
                companion.path.display()
            );
            playback_data = Some(companion.data.clone());
            let mut playback = MidiPlayback::from_shared(companion.data);
            playback.set_playback_speed(playback_speed, None);
            if let Some(time) = &audio_time {
                playback.schedule_start(
                    time.elapsed_secs_f64() + playback.preroll_seconds() / playback_speed,
                );
            }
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
    info!("Playing {}", loaded.path.display());
    player.current = Some(CurrentSong {
        path: loaded.path,
        entity: Some(entity),
        midi_status,
        visual_bpm,
        tempo_source,
        paused: !cfg!(target_arch = "wasm32") && settings.start_songs_paused,
        playback_speed,
        sample: loaded.sample,
        playback_data,
        duration_seconds: loaded.duration_seconds,
        position_seconds: 0.0,
        requested_seek: None,
        audio_seek: None,
    });
}

fn update_song_playback(
    mut player: ResMut<MusicPlayer>,
    audio_time: Option<Res<Time<Real>>>,
    control: PlaybackControl,
    configuration: Res<VisualSettings>,
) {
    let Some(current) = &mut player.current else {
        return;
    };
    let PlaybackControl {
        mut songs,
        mut commands,
        mut seeks,
    } = control;
    if current.entity.is_none()
        && let Some(target) = current.requested_seek.take()
    {
        let mut entity = commands.spawn((
            Song,
            Name::new(song_name(&current.path)),
            audio_bundle_at(&current.sample, configuration.playback_speed(), target),
        ));
        if let Some(data) = &current.playback_data {
            let mut playback = MidiPlayback::from_shared(data.clone());
            playback.seek_to(target);
            playback.set_playback_speed(configuration.playback_speed(), None);
            playback.set_paused(current.paused, None);
            current.visual_bpm = playback.bpm_at_seconds(target);
            entity.insert(playback);
        }
        let song = entity.id();
        current.entity = Some(song);
        current.position_seconds = target;
        current.playback_speed = configuration.playback_speed();
        current.audio_seek = (!cfg!(target_arch = "wasm32")).then_some(target);
        seeks.write(MidiSeekEvent {
            song,
            seconds: target,
        });
        return;
    }
    let Some(entity) = current.entity else {
        return;
    };
    let Ok((mut settings, mut playback, sink, mut time)) = songs.get_mut(entity) else {
        return;
    };
    let audio_now = audio_time.as_ref().map(|time| time.elapsed_secs_f64());
    if let Some(target) = current.requested_seek.take() {
        if let Some(playback) = playback.as_mut() {
            playback.seek_to(target);
            current.visual_bpm = playback.bpm_at_seconds(target);
        }
        current.position_seconds = target;
        current.audio_seek = (!cfg!(target_arch = "wasm32")).then_some(target);
        seeks.write(MidiSeekEvent {
            song: entity,
            seconds: target,
        });
        // Recreate the sink after it drains, and for every seek on the web.
        if cfg!(target_arch = "wasm32") || sink.is_some_and(AudioSink::empty) {
            commands
                .entity(entity)
                .remove::<AudioSink>()
                .insert(audio_bundle_at(
                    &current.sample,
                    configuration.playback_speed(),
                    target,
                ));
            return;
        }
    }
    let speed = configuration.playback_speed();
    current.playback_speed = speed;
    settings.speed = speed as f32;
    if time.speed != speed {
        if let Some(sink) = sink {
            let sink_seconds = sink.position().as_secs_f64();
            let position = time.at(sink_seconds);
            time.rebase(sink_seconds, position, speed);
        } else {
            time.speed = speed;
        }
    }
    let ready = if let Some(playback) = playback.as_mut() {
        playback.set_paused(current.paused, audio_now);
        playback.set_playback_speed(speed, audio_now);
        playback.ready_to_start(audio_now)
    } else {
        true
    };
    let play = !current.paused && ready;
    if let Some(sink) = sink {
        sink.set_speed(speed as f32);
        #[cfg(not(target_arch = "wasm32"))]
        if play && let Some(target) = current.audio_seek {
            sink.pause();
            // Rodio's Speed source converts sink-time seeks to source time.
            let seek_position = std::time::Duration::from_secs_f64(target / speed);
            match sink.try_seek(seek_position) {
                Ok(()) => {
                    time.rebase(seek_position.as_secs_f64(), target, speed);
                    current.audio_seek = None;
                }
                Err(error) => {
                    current.paused = true;
                    player.error = Some(format!("Could not seek audio: {error}"));
                    return;
                }
            }
        }
        if play {
            sink.play();
        } else {
            sink.pause();
        }
    }
    settings.paused = !play || current.audio_seek.is_some();
    if let Some(sink) = sink
        && !settings.paused
    {
        current.position_seconds = time.seconds(sink).clamp(0.0, current.duration_seconds);
    }
    if current.paused
        && let Some(playback) = playback
    {
        current.position_seconds = playback
            .position_seconds()
            .unwrap_or(current.position_seconds)
            .max(0.0);
    }
}

fn track_completion(
    mut player: ResMut<MusicPlayer>,
    songs: Query<Option<&AudioSink>, With<Song>>,
    mut commands: Commands,
) {
    if let Some(current) = &mut player.current
        && let Some(entity) = current.entity
    {
        let finished = match songs.get(entity) {
            Err(_) => true,
            Ok(Some(sink)) => sink.empty() && current.audio_seek.is_none(),
            Ok(None) => false,
        };
        if finished {
            commands.entity(entity).try_despawn();
            current.entity = None;
            current.position_seconds = current.duration_seconds;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::NoteKind;
    use bevy::asset::UnapprovedPathMode;
    use bevy::audio::AudioLoader;
    use std::{
        fs,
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
            self.wav_at_rate(name, pcm, 48_000)
        }

        fn wav_at_rate(&self, name: &str, pcm: &[i16], rate: u32) -> PathBuf {
            // A short mono PCM WAV, deliberately outside the configured assets directory.
            let data_bytes = u32::try_from(pcm.len() * 2).unwrap();
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&rate.to_le_bytes());
            wav.extend_from_slice(&(rate * 2).to_le_bytes());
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
            .init_asset::<AudioSource>()
            .init_asset_loader::<AudioLoader>();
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

    fn source_position(world: &World, song: Entity) -> f64 {
        world
            .get::<SourceTime>(song)
            .unwrap()
            .seconds(world.get::<AudioSink>(song).unwrap())
    }

    #[test]
    fn bevy_decoder_preserves_native_sample_rate_and_duration() {
        let fixture = Fixture::new();
        let path = fixture.wav_at_rate("44k.wav", &vec![8192; 44_100], 44_100);
        let mut app = fixture.app();
        select(&mut app, Some(path));
        let handle = &app
            .world()
            .resource::<MusicPlayer>()
            .current
            .as_ref()
            .unwrap()
            .sample;
        let sample = app
            .world()
            .resource::<Assets<AudioSource>>()
            .get(handle)
            .unwrap();
        let decoder = sample.decoder();
        assert_eq!(decoder.sample_rate().get(), 44_100);
        assert_eq!(decoder.total_duration(), Some(Duration::from_secs(1)));
        assert_eq!(
            app.world()
                .resource::<MusicPlayer>()
                .progress()
                .unwrap()
                .duration,
            1.0
        );
    }

    #[test]
    fn seek_preserves_pause_and_speed_and_finished_transport_reuses_loaded_assets() {
        let fixture = Fixture::new();
        for with_midi in [false, true] {
            let path = fixture.wav(
                if with_midi {
                    "seek midi.wav"
                } else {
                    "seek audio.wav"
                },
                &vec![0; 48_000 * 4],
            );
            if with_midi {
                fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
            }
            let mut app = fixture.app();
            app.add_plugins(crate::midi_playback::MidiPlaybackPlugin);
            {
                let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                settings.start_songs_paused = true;
                settings.playback_speed = 1.5;
            }
            select(&mut app, Some(path));
            let song = current_entity(&app);
            let sample = app.world().get::<AudioPlayer>(song).unwrap().0.clone();
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .progress()
                    .unwrap()
                    .duration,
                4.0
            );
            app.world_mut().resource_mut::<MusicPlayer>().seek_to(0.25);
            app.update();
            assert_eq!(current_entity(&app), song);
            assert!(app.world().resource::<MusicPlayer>().is_paused());
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .progress()
                    .unwrap()
                    .position,
                0.25
            );
            assert!(app.world().get::<PlaybackSettings>(song).unwrap().paused);
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .current
                    .as_ref()
                    .unwrap()
                    .audio_seek,
                Some(0.25)
            );
            if with_midi {
                assert_eq!(
                    app.world()
                        .get::<MidiPlayback>(song)
                        .unwrap()
                        .position_seconds(),
                    Some(0.25)
                );
                let mut held = app
                    .world_mut()
                    .query::<&crate::midi_playback::MidiNoteEntity>();
                assert_eq!(held.iter(app.world()).count(), 1);
            }
            app.world_mut().resource_mut::<MusicPlayer>().toggle_pause();
            app.update();
            let settings = app.world().get::<PlaybackSettings>(song).unwrap();
            assert_eq!(settings.speed, 1.5);
            assert!(settings.paused); // No audio sink exists in this device-free fixture.
            app.world_mut().resource_mut::<MusicPlayer>().seek_to(-3.0);
            app.update();
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .progress()
                    .unwrap()
                    .position,
                0.0
            );
            app.world_mut().despawn(song);
            app.update();
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .progress()
                    .unwrap()
                    .position,
                4.0
            );
            app.world_mut().resource_mut::<MusicPlayer>().toggle_pause();
            app.update();
            app.update();
            let restarted = current_entity(&app);
            assert_ne!(restarted, song);
            assert_eq!(app.world().get::<AudioPlayer>(restarted).unwrap().0, sample);
            assert_eq!(
                app.world()
                    .get::<PlaybackSettings>(restarted)
                    .unwrap()
                    .speed,
                1.5
            );
            assert_eq!(
                app.world()
                    .resource::<MusicPlayer>()
                    .current
                    .as_ref()
                    .unwrap()
                    .audio_seek,
                Some(0.0)
            );
            assert_eq!(
                app.world().get::<MidiPlayback>(restarted).is_some(),
                with_midi
            );
        }
    }

    #[test]
    fn speed_applies_on_load_and_live_without_replacing_the_song_even_when_paused() {
        let fixture = Fixture::new();
        for with_midi in [false, true] {
            let mut app = fixture.app();
            app.init_resource::<Time<Real>>();
            let path = fixture.song(if with_midi {
                "speed midi.wav"
            } else {
                "speed audio.wav"
            });
            if with_midi {
                fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
            }
            {
                let mut settings = app.world_mut().resource_mut::<VisualSettings>();
                settings.start_songs_paused = true;
                settings.playback_speed = 0.5;
            }
            select(&mut app, Some(path));
            let song = current_entity(&app);
            let sample = app.world().get::<AudioPlayer>(song).unwrap().0.clone();
            assert_eq!(
                app.world().get::<PlaybackSettings>(song).unwrap().speed,
                0.5
            );
            assert!(app.world().get::<PlaybackSettings>(song).unwrap().paused);
            if with_midi {
                let playback = app.world().get::<MidiPlayback>(song).unwrap();
                assert!((playback.position_seconds().unwrap() + 0.5).abs() < 1e-9);
            }
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .playback_speed = 2.0;
            app.update();
            assert_eq!(current_entity(&app), song);
            assert_eq!(app.world().get::<AudioPlayer>(song).unwrap().0, sample);
            assert_eq!(
                app.world().get::<PlaybackSettings>(song).unwrap().speed,
                2.0
            );
            assert!(app.world().get::<PlaybackSettings>(song).unwrap().paused);
            assert_eq!(app.world().resource::<MusicPlayer>().playback_speed(), 2.0);
            if with_midi {
                assert!(
                    (app.world()
                        .get::<MidiPlayback>(song)
                        .unwrap()
                        .position_seconds()
                        .unwrap()
                        + 0.5)
                        .abs()
                        < 1e-9
                );
            }
            press_space(&mut app);
            // With MIDI the visual lead-in is still pending; audio-only starts immediately.
            if !with_midi {
                assert!(!app.world().get::<PlaybackSettings>(song).unwrap().paused);
            }
            assert_eq!(
                app.world().get::<PlaybackSettings>(song).unwrap().speed,
                2.0
            );
        }
    }

    #[test]
    fn finishing_visuals_advance_at_the_last_played_speed() {
        use bevy::ecs::system::RunSystemOnce;
        let fixture = Fixture::new();
        let mut app = fixture.app();
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 0.5;
        select(&mut app, Some(fixture.song("tail speed.wav")));
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.2));
        let delta = app
            .world_mut()
            .run_system_once(|time: PlaybackTime| time.delta_seconds())
            .unwrap();
        assert!((delta - 0.1).abs() < 1e-9);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 2.0;
        app.update();
        let song = current_entity(&app);
        app.world_mut().despawn(song);
        app.update();
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .song_entity()
                .is_none()
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 0.25;
        app.update();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(Duration::from_secs_f64(0.2));
        let delta = app
            .world_mut()
            .run_system_once(|time: PlaybackTime| time.delta_seconds())
            .unwrap();
        assert!((delta - 0.4).abs() < 1e-9);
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
        assert!(!app.world().get::<PlaybackSettings>(entity).unwrap().paused);

        press_space(&mut app);
        assert!(app.world().resource::<MusicPlayer>().is_paused());
        assert!(app.world().get::<PlaybackSettings>(entity).unwrap().paused);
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
        assert!(!app.world().get::<PlaybackSettings>(entity).unwrap().paused);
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
            app.init_resource::<Time<Real>>()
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
            assert!(app.world().get::<PlaybackSettings>(entity).unwrap().paused);
            if companion == Some(true) {
                assert!(
                    (app.world()
                        .get::<MidiPlayback>(entity)
                        .unwrap()
                        .position_seconds()
                        .unwrap()
                        + 0.5)
                        .abs()
                        < 1e-9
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
                !app.world().get::<PlaybackSettings>(entity).unwrap().paused,
                companion != Some(true)
            );

            select(&mut app, Some(fixture.song("next.wav")));
            assert!(!app.world().resource::<MusicPlayer>().is_paused());
            assert!(
                !app.world()
                    .get::<PlaybackSettings>(current_entity(&app))
                    .unwrap()
                    .paused
            );
        }
    }

    #[test]
    #[ignore = "opens a native window, plays OSCILI_BENCHMARK_SONG and requires a display/GPU/audio device"]
    fn native_playback_frame_times() {
        use bevy::{app::AppExit, diagnostic::DiagnosticsStore, winit::WinitSettings};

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
            .add_systems(PostStartup, move |mut player: ResMut<MusicPlayer>| {
                player.dialog = Some(IoTaskPool::get().spawn({
                    let path = path.clone();
                    async move { Some(path) }
                }));
            })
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
    fn native_speed_changes_keep_audio_playhead_and_midi_synchronized() {
        #[derive(Resource, Default)]
        struct Observed(Vec<(NoteKind, u8, f64)>);

        let fixture = Fixture::new();
        let path = fixture.wav("native speed.wav", &vec![0; 48_000 * 8]);
        use midly::{
            Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind,
        };
        let mut track = vec![TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::Tempo(500_000.into())),
        }];
        for (delta, key, on) in [
            (0, 60, true),
            (480, 60, false),
            (480, 64, true),
            (480, 64, false),
        ] {
            track.push(TrackEvent {
                delta: delta.into(),
                kind: TrackEventKind::Midi {
                    channel: 0.into(),
                    message: if on {
                        MidiMessage::NoteOn {
                            key: key.into(),
                            vel: 100.into(),
                        }
                    } else {
                        MidiMessage::NoteOff {
                            key: key.into(),
                            vel: 0.into(),
                        }
                    },
                },
            });
        }
        track.push(TrackEvent {
            delta: 0.into(),
            kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
        });
        Smf {
            header: Header::new(Format::SingleTrack, Timing::Metrical(480.into())),
            tracks: vec![track],
        }
        .save(path.with_extension("mid"))
        .unwrap();
        let mut app = fixture.app();
        app.add_plugins((
            bevy::transform::TransformPlugin,
            bevy::audio::AudioPlugin::default(),
            crate::midi_playback::MidiPlaybackPlugin,
        ))
        .init_resource::<Observed>()
        .add_systems(
            Update,
            (|mut events: MessageReader<crate::midi_playback::MidiNoteEvent>,
              mut observed: ResMut<Observed>| {
                observed.0.extend(
                    events
                        .read()
                        .map(|note| (note.kind, note.key, note.seconds)),
                );
            })
            .after(crate::midi_playback::MidiPlaybackSystems),
        );
        {
            let mut settings = app.world_mut().resource_mut::<VisualSettings>();
            settings.start_songs_paused = true;
            settings.playback_speed = 0.5;
        }
        app.finish();
        app.cleanup();
        select(&mut app, Some(path));
        let song = current_entity(&app);
        let pump = |app: &mut App, seconds: f64| {
            let end = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < end {
                app.update();
                std::thread::sleep(Duration::from_millis(3));
            }
        };
        let position = |app: &App| source_position(app.world(), song);
        // The shared clock predicts between sink updates. Allow one 50 ms audio
        // update interval, expressed in source seconds at the current rate.
        let clock_tolerance =
            |app: &App| 0.05 * app.world().resource::<MusicPlayer>().playback_speed();
        pump(&mut app, 0.1);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 2.0;
        pump(&mut app, 0.1);
        assert!(app.world().get::<AudioSink>(song).unwrap().is_paused());
        assert!(
            (app.world()
                .get::<MidiPlayback>(song)
                .unwrap()
                .position_seconds()
                .unwrap()
                + 0.5)
                .abs()
                < 1e-9
        );
        press_space(&mut app);
        pump(&mut app, 0.12);
        assert!(app.world().get::<AudioSink>(song).unwrap().is_paused());
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.world().get::<AudioSink>(song).unwrap().is_paused() {
            assert!(
                Instant::now() < deadline,
                "speed-adjusted preroll never started audio"
            );
            pump(&mut app, 0.01);
        }
        pump(&mut app, 0.06);
        let before = position(&app);
        let started = Instant::now();
        pump(&mut app, 0.45);
        let elapsed = started.elapsed().as_secs_f64();
        let fast_advance = position(&app) - before;
        assert!(
            (fast_advance - elapsed * 2.0).abs() < 0.12,
            "2x advanced {fast_advance}s in {elapsed}s"
        );
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 0.5;
        pump(&mut app, 0.06);
        let before = position(&app);
        let started = Instant::now();
        pump(&mut app, 0.45);
        let elapsed = started.elapsed().as_secs_f64();
        let slow_advance = position(&app) - before;
        assert!(
            (slow_advance - elapsed * 0.5).abs() < 0.07,
            "0.5x advanced {slow_advance}s in {elapsed}s"
        );
        let midi_position = app
            .world()
            .get::<MidiPlayback>(song)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!((midi_position - position(&app)).abs() < clock_tolerance(&app));
        press_space(&mut app);
        pump(&mut app, 0.12);
        let frozen = position(&app);
        app.world_mut()
            .resource_mut::<VisualSettings>()
            .playback_speed = 1.5;
        pump(&mut app, 0.12);
        assert_eq!(position(&app), frozen);
        assert!(app.world().get::<AudioSink>(song).unwrap().is_paused());
        press_space(&mut app);
        pump(&mut app, 0.3);
        assert!(position(&app) > frozen + 0.25 && position(&app) < frozen + 0.65);
        assert_eq!(current_entity(&app), song);
        let observed = &app.world().resource::<Observed>().0;
        for (key, seconds) in [(60, 0.0), (64, 1.0)] {
            assert_eq!(
                observed
                    .iter()
                    .filter(|&&(kind, k, time)| kind == NoteKind::On && k == key && time == seconds)
                    .count(),
                1
            );
        }
        // Live seeks retain the song entity and move Bevy's sink position.
        app.world_mut().resource_mut::<MusicPlayer>().seek_to(4.0);
        app.update();
        assert_eq!(current_entity(&app), song);
        let seek_position = app
            .world()
            .get::<MidiPlayback>(song)
            .unwrap()
            .position_seconds()
            .unwrap();
        // The running sink can advance before try_seek returns to this frame.
        assert!(
            (4.0..4.0 + clock_tolerance(&app)).contains(&seek_position),
            "seek: {seek_position}"
        );
        assert_eq!(
            app.world()
                .resource::<crate::playback_clock::PlaybackClock>()
                .position_seconds(song),
            Some(seek_position)
        );
        pump(&mut app, 0.15);
        assert!(
            (4.05..4.4).contains(&position(&app)),
            "live seek: {}",
            position(&app)
        );
        app.update(); // Compare clocks in a fresh frame rather than after the pump's sleep.
        assert!(
            (app.world()
                .get::<MidiPlayback>(song)
                .unwrap()
                .position_seconds()
                .unwrap()
                - position(&app))
            .abs()
                < clock_tolerance(&app),
            "seek clocks: MIDI {:?}, audio source {}",
            app.world()
                .get::<MidiPlayback>(song)
                .unwrap()
                .position_seconds(),
            position(&app)
        );

        app.world_mut().resource_mut::<MusicPlayer>().toggle_pause();
        pump(&mut app, 0.1);
        app.world_mut().resource_mut::<MusicPlayer>().seek_to(0.75);
        pump(&mut app, 0.15);
        assert!(app.world().get::<AudioSink>(song).unwrap().is_paused());
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(song)
                .unwrap()
                .position_seconds(),
            Some(0.75)
        );
        assert_eq!(
            app.world()
                .resource::<MusicPlayer>()
                .progress()
                .unwrap()
                .position,
            0.75
        );
        app.world_mut().resource_mut::<MusicPlayer>().toggle_pause();
        pump(&mut app, 0.3);
        assert!(
            (1.0..1.4).contains(&position(&app)),
            "paused seek resume: {}",
            position(&app)
        );
        let observed = &app.world().resource::<Observed>().0;
        assert_eq!(
            observed
                .iter()
                .filter(|&&(kind, key, _)| kind == NoteKind::On && key == 60)
                .count(),
            1
        );
        assert_eq!(
            observed
                .iter()
                .filter(|&&(kind, key, _)| kind == NoteKind::On && key == 64)
                .count(),
            2
        );
        app.world_mut().resource_mut::<MusicPlayer>().seek_to(0.1);
        pump(&mut app, 0.15);
        assert!(
            (0.15..0.5).contains(&position(&app)),
            "backward live seek: {}",
            position(&app)
        );
        assert_eq!(current_entity(&app), song);
        assert_eq!(
            app.world().get::<PlaybackSettings>(song).unwrap().speed,
            1.5
        );

        // Natural completion retains loaded audio/MIDI for the transport Play button.
        app.world_mut().resource_mut::<MusicPlayer>().seek_to(7.9);
        pump(&mut app, 0.3);
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .song_entity()
                .is_none()
        );
        assert_eq!(
            app.world()
                .resource::<MusicPlayer>()
                .progress()
                .unwrap()
                .position,
            8.0
        );
        app.world_mut().resource_mut::<MusicPlayer>().toggle_pause();
        pump(&mut app, 0.2);
        let restarted = current_entity(&app);
        let resumed = app
            .world()
            .get::<MidiPlayback>(restarted)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!((0.05..0.6).contains(&resumed), "restart: {resumed}");
        println!(
            "Native speed/seek check passed: 2x {fast_advance:.3}s, 0.5x {slow_advance:.3}s; live/paused seeks, backward seeks and restart stay synchronized"
        );
    }

    #[test]
    #[ignore = "requires a working native audio device"]
    fn native_audio_and_midi_pause_and_resume_from_the_same_playhead() {
        let fixture = Fixture::new();
        let path = fixture.wav_at_rate("native pause.wav", &vec![0; 44_100 * 5], 44_100);
        fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
        let mut app = fixture.app();
        app.add_plugins((
            bevy::transform::TransformPlugin,
            bevy::audio::AudioPlugin::default(),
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
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        assert!(
            (app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds()
                .unwrap()
                + 0.5)
                .abs()
                < 1e-9
        );

        press_space(&mut app);
        pump(&mut app, 0.2);
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        let position = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!((-0.5..0.0).contains(&position));
        press_space(&mut app); // Pause again halfway through the lead-in.
        pump(&mut app, 0.5);
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds(),
            Some(position)
        );

        press_space(&mut app);
        pump(&mut app, 0.7);
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());
        press_space(&mut app);
        let visual_position = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds();
        pump(&mut app, 0.1); // Allow the audio thread to acknowledge the pause.
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        let audio_position = source_position(app.world(), entity);
        assert!(audio_position > 0.0);
        pump(&mut app, 0.2);
        assert_eq!(source_position(app.world(), entity), audio_position);
        assert_eq!(
            app.world()
                .get::<MidiPlayback>(entity)
                .unwrap()
                .position_seconds(),
            visual_position
        );

        press_space(&mut app);
        pump(&mut app, 0.2);
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());
        let resumed = app
            .world()
            .get::<MidiPlayback>(entity)
            .unwrap()
            .position_seconds()
            .unwrap();
        assert!(resumed > audio_position && resumed < audio_position + 0.4);
        assert_eq!(current_entity(&app), entity);
    }

    #[test]
    #[ignore = "requires a working native audio device"]
    fn native_audio_replay_starts_midi_from_zero_with_a_fresh_sink() {
        let fixture = Fixture::new();
        let path = fixture.wav("native replay.wav", &vec![0; 48_000 * 5]);
        fs::write(path.with_extension("mid"), b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0d\0\x90\x3c\x64\x83\x60\x80\x3c\0\0\xff\x2f\0").unwrap();
        let mut app = fixture.app();
        app.add_plugins((
            bevy::transform::TransformPlugin,
            bevy::audio::AudioPlugin::default(),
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
        select(&mut app, Some(path));
        let replay = current_entity(&app);
        assert_ne!(first, replay);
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
    fn loaded_midi_tempos_are_used_without_playback_doubling() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        for (micros_per_beat, expected_visual_bpm) in [
            (1_500_000, 40.0),
            (1_000_000, 60.0),
            (750_000, 80.0),
            (599_999, 100.00016666694445),
            (600_000, 100.0),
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
    }

    #[test]
    fn loads_external_song_and_replaces_previous_player() {
        let fixture = Fixture::new();
        let mut app = fixture.app();
        select(&mut app, Some(fixture.song("first song.wav")));
        let first = current_entity(&app);
        assert!(app.world().get::<AudioPlayer>(first).is_some());

        select(&mut app, Some(fixture.song("second song.wav")));
        let second = current_entity(&app);
        assert_ne!(first, second);
        assert!(app.world().get_entity(first).is_err());
        assert!(app.world().get::<AudioPlayer>(second).is_some());
        assert!(app.world().resource::<MusicPlayer>().error.is_none());
    }

    #[test]
    fn bevy_symphonia_decoders_accept_every_supported_compressed_format() {
        for (extension, bytes) in [
            (
                "flac",
                include_bytes!("../tests/fixtures/audio/tone.flac").as_slice(),
            ),
            (
                "mp3",
                include_bytes!("../tests/fixtures/audio/tone.mp3").as_slice(),
            ),
            (
                "ogg",
                include_bytes!("../tests/fixtures/audio/tone.ogg").as_slice(),
            ),
        ] {
            let source = AudioSource {
                bytes: Arc::from(bytes),
            };
            let decoder = source.decoder();
            assert_eq!(decoder.channels().get(), 2, "{extension}");
            assert_eq!(decoder.sample_rate().get(), 48_000, "{extension}");
            let samples = decoder.collect::<Vec<_>>();
            // Bevy's older Symphonia Ogg reader can retain a partial packet of
            // tail padding. Use the built-in decoder's output unchanged.
            assert!(
                (8329 * 2..=(8329 + 1024) * 2).contains(&samples.len()),
                "{extension}"
            );
            assert!(
                samples.iter().all(|sample| sample.is_finite()),
                "{extension}"
            );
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
        assert!(app.world().get::<AudioPlayer>(current).is_some());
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
                .get::<AudioPlayer>(current_entity(&app))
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
        assert!(app.world().get::<AudioPlayer>(entity).is_some());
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
