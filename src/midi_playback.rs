//! Dispatch notes from the shared playback clock and create held MIDI entities.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use bevy::prelude::*;

use crate::{
    midi::{BeatTimeline, MidiSequence, NoteKind, SongStage, TimedNote},
    mu_twin::{MuScore, comparison::Scores},
    playback_clock::{PlaybackClock, update_playback_clock},
    player::{MusicPlayer, MusicPlayerSystems},
    settings::VisualSettings,
};

pub struct MidiPlaybackPlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MidiPlaybackSystems;

/// Retain a song's tempo map for musical animation, including after completion.
#[derive(Component, Clone, Debug, Default, Deref)]
pub struct VisualBeatClock(BeatTimeline);

impl Plugin for MidiPlaybackPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MusicPlayer>()
            .init_resource::<PlaybackClock>()
            .init_resource::<VisualSettings>()
            .add_message::<MidiNoteEvent>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiSongStageEvent>()
            .add_message::<MidiSeekEvent>()
            .add_systems(
                Update,
                (
                    reset_held_notes_on_seek,
                    update_playback_clock,
                    dispatch_notes,
                    spawn_note_entities,
                )
                    .chain()
                    .in_set(MidiPlaybackSystems)
                    .after(MusicPlayerSystems),
            );
    }
}

/// Read these buffered note events with a `MessageReader<MidiNoteEvent>` in gameplay systems.
#[derive(Message, Clone, Copy, Debug)]
pub struct MidiNoteEvent {
    pub song: Entity,
    pub seconds: f64,
    pub approach_seconds: f64,
    /// Matching note-off on the original MIDI clock; absent for unmatched notes/off events.
    pub end_seconds: Option<f64>,
    pub track: usize,
    pub channel: u8,
    pub key: u8,
    pub velocity: u8,
    pub kind: NoteKind,
}

/// Emitted one visual beat before a note-on so geometry can arrive on the beat.
#[derive(Message, Clone, Copy, Debug)]
pub struct MidiNoteApproachEvent(pub MidiNoteEvent);

#[derive(Message, Clone, Debug)]
pub struct MidiSongStageEvent {
    pub song: Entity,
    pub seconds: f64,
    pub label: String,
}

#[derive(Message, Clone, Copy, Debug)]
pub struct MidiSeekEvent {
    pub song: Entity,
    pub seconds: f64,
}

impl MidiNoteEvent {
    fn from_timed(song: Entity, note: &TimedNote, end_seconds: Option<f64>) -> Self {
        Self {
            song,
            seconds: note.seconds,
            approach_seconds: note.approach_seconds,
            end_seconds,
            track: note.track,
            channel: note.channel,
            key: note.key,
            velocity: note.velocity,
            kind: note.kind,
        }
    }
}

/// Immutable dispatch tables prepared on the loading task and retained for restarts.
#[derive(Clone)]
pub struct MidiPlaybackData {
    pub sequence: Arc<MidiSequence>,
    pub note_count: usize,
    mu_score: Arc<MuScore>,
    comparisons: Arc<Scores>,
    change_beats: Vec<f64>,
    drop_beats: Vec<f64>,
    approaches: Vec<TimedNote>,
    note_ends: Vec<Option<f64>>,
    approach_ends: Vec<Option<f64>>,
    preroll_seconds: f64,
}

impl MidiPlaybackData {
    pub(crate) fn with_mu_score(mut self, score: MuScore) -> Self {
        self.mu_score = Arc::new(score);
        self
    }

    pub fn for_song(sequence: MidiSequence, path: &std::path::Path) -> Self {
        let comparisons = Arc::new(Scores::load(path, sequence.mu_texture.as_ref()));
        Self {
            comparisons,
            ..Self::new(sequence)
        }
    }

    pub fn new(mut sequence: MidiSequence) -> Self {
        sequence.ensure_visual_mappings();
        let note_ends = note_end_times(&sequence.notes);
        let mu_score = Arc::new(MuScore::new(&sequence, &note_ends));
        let mut approaches: Vec<_> = sequence
            .notes
            .iter()
            .copied()
            .zip(note_ends.iter().copied())
            .filter(|(note, _)| note.kind == NoteKind::On)
            .collect();
        // Keep each voice's release attached while sorting simultaneous approaches.
        approaches.sort_by(|(a, _), (b, _)| a.approach_seconds.total_cmp(&b.approach_seconds));
        let (approaches, approach_ends): (Vec<_>, Vec<_>) = approaches.into_iter().unzip();
        Self {
            note_count: approaches.len(),
            preroll_seconds: sequence.preroll_seconds(),
            change_beats: crate::mu_twin::theme::change_beats(
                sequence.mu_stages(),
                &sequence.tempos,
            ),
            drop_beats: crate::mu_twin::drops::cues(&sequence, &note_ends),
            sequence: Arc::new(sequence),
            mu_score,
            comparisons: Arc::default(),
            approaches,
            note_ends,
            approach_ends,
        }
    }
}

#[derive(Component)]
#[require(ActiveMidiNotes, Transform, Visibility)]
pub struct MidiPlayback {
    data: Arc<MidiPlaybackData>,
    next: usize,
    next_approach: usize,
    next_stage: usize,
    audio_start: Option<f64>,
    position: Option<f64>,
    started: bool,
    awaiting_seek: bool,
    paused: bool,
    paused_at: Option<f64>,
    playback_speed: f64,
}

impl MidiPlayback {
    #[cfg(test)]
    pub fn new(sequence: MidiSequence) -> Self {
        Self::from_shared(Arc::new(MidiPlaybackData::new(sequence)))
    }

    pub fn from_shared(data: Arc<MidiPlaybackData>) -> Self {
        Self {
            data,
            next: 0,
            next_approach: 0,
            next_stage: 0,
            audio_start: None,
            position: None,
            started: false,
            awaiting_seek: false,
            paused: false,
            paused_at: None,
            playback_speed: 1.0,
        }
    }

    pub fn schedule_start(&mut self, audio_start: f64) {
        self.audio_start = Some(audio_start);
        self.position = Some(-self.preroll_seconds());
    }

    /// Reposition cursors without replaying the interval crossed by a seek.
    pub fn seek_to(&mut self, seconds: f64) {
        self.position = Some(seconds);
        self.audio_start = None;
        self.paused_at = None;
        self.started = true;
        self.awaiting_seek = true;
        self.next = self
            .data
            .sequence
            .notes
            .partition_point(|note| note.seconds < seconds);
        self.next_approach = self
            .data
            .approaches
            .partition_point(|note| note.seconds < seconds);
        self.next_stage = self
            .data
            .sequence
            .stages
            .partition_point(|stage| stage.seconds <= seconds);
    }

    pub fn stages_through(&self, seconds: f64) -> &[SongStage] {
        let end = self
            .data
            .sequence
            .stages
            .partition_point(|stage| stage.seconds <= seconds);
        &self.data.sequence.stages[..end]
    }

    pub fn preroll_seconds(&self) -> f64 {
        self.data.preroll_seconds
    }

    /// Preserve the remaining source-song lead-in when its wall-clock rate changes.
    /// Once playing, the audio source remains the source of truth; never scale it again.
    pub fn set_playback_speed(&mut self, speed: f64, audio_now: Option<f64>) {
        if !speed.is_finite() || speed <= 0.0 || speed == self.playback_speed {
            return;
        }
        let reference = if self.paused {
            self.paused_at
        } else {
            audio_now
        };
        if !self.started
            && let Some((reference, start)) = reference.zip(self.audio_start.as_mut())
        {
            let remaining = ((*start - reference) * self.playback_speed).max(0.0);
            *start = reference + remaining / speed;
            self.position = Some((-remaining).min(-f64::EPSILON));
        }
        self.playback_speed = speed;
    }

    pub fn set_paused(&mut self, paused: bool, audio_now: Option<f64>) {
        if self.paused == paused {
            return;
        }
        if paused {
            if !self.started
                && let Some((now, position)) = audio_now.zip(self.position)
                && let Some(start) = &mut self.audio_start
            {
                // Freeze the last drawn position, including the fraction since
                // its last frame, rather than skipping it when resuming.
                *start = now + (-position).max(0.0) / self.playback_speed;
            }
            self.paused_at = audio_now;
        } else if !self.started
            && let Some((now, pause)) = audio_now.zip(self.paused_at)
            && let Some(start) = &mut self.audio_start
        {
            *start += (now - pause).max(0.0);
        }
        self.paused = paused;
    }

    /// Start audio only after the unpaused visual lead-in has elapsed.
    /// Keeping this deadline here avoids a queued audio start bypassing a pause.
    pub fn ready_to_start(&self, audio_now: Option<f64>) -> bool {
        !self.paused
            && self
                .audio_start
                .is_none_or(|start| audio_now.is_some_and(|now| now >= start))
    }

    /// Existing triangles retain their arrival deadline; future ones use the new beat length.
    #[cfg(test)]
    pub fn set_visual_bpm(&mut self, bpm: f64) {
        let data = Arc::make_mut(&mut self.data);
        Arc::make_mut(&mut data.sequence).set_visual_bpm(bpm);
        if bpm.is_finite() && bpm > 0.0 {
            for note in &mut data.approaches {
                note.approach_seconds = note.seconds - 60.0 / bpm;
            }
            data.preroll_seconds = data.sequence.preroll_seconds();
        }
    }

    pub fn position_seconds(&self) -> Option<f64> {
        self.position
    }

    /// Landing and start of the visual build, both in source-song seconds.
    pub(crate) fn drop_cues(&self) -> impl ExactSizeIterator<Item = (f64, f64)> + '_ {
        let clock = &self.data.sequence.tempos;
        self.data.drop_beats.iter().map(|b| {
            (
                clock.seconds_at_beat(*b),
                clock
                    .seconds_at_beat(*b - crate::mu_twin::drops::BUILD_BEATS)
                    .max(0.),
            )
        })
    }

    pub(crate) fn drop_motion(&self, beat: f64) -> Vec2 {
        crate::mu_twin::drops::motion(&self.data.drop_beats, beat)
    }

    pub(crate) fn mu_change_beats(&self) -> &[f64] {
        &self.data.change_beats
    }

    pub(crate) fn mu_stages_through(&self, seconds: f64) -> &[SongStage] {
        let stages = self.data.sequence.mu_stages();
        &stages[..stages.partition_point(|s| s.seconds <= seconds)]
    }

    pub(crate) fn shared_comparisons(&self) -> Arc<Scores> {
        Arc::clone(&self.data.comparisons)
    }

    pub(crate) fn comparisons(&self) -> &Scores {
        &self.data.comparisons
    }

    pub(crate) fn mu_score(&self) -> &MuScore {
        &self.data.mu_score
    }

    pub fn visual_beat_clock(&self) -> VisualBeatClock {
        VisualBeatClock(self.data.sequence.tempos.clone())
    }

    #[cfg(test)]
    pub(crate) fn set_test_position(&mut self, seconds: f64) {
        self.update_clock(None, Some(seconds));
    }

    pub fn bpm_at_seconds(&self, seconds: f64) -> f64 {
        self.data.sequence.bpm_at_seconds(seconds)
    }

    pub fn beats_at_seconds(&self, seconds: f64) -> f64 {
        self.data.sequence.beats_at_seconds(seconds)
    }

    pub fn seconds_at_beat(&self, beat: f64) -> f64 {
        self.data.sequence.seconds_at_beat(beat)
    }

    pub fn is_loudest_at(&self, track: usize, seconds: f64) -> bool {
        self.data.sequence.is_loudest_at(track, seconds)
    }

    pub fn track_blend_option(&self, track: usize) -> Option<f32> {
        self.data.sequence.track_blend_option(track)
    }

    pub fn pitch_percentile_at(&self, seconds: f64, key: u8) -> f32 {
        self.data.sequence.pitch_percentile_at(seconds, key)
    }

    fn update_clock(&mut self, audio_now: Option<f64>, source_position: Option<f64>) {
        if self.paused {
            return;
        }
        if let Some(position) = source_position {
            self.position = Some(position);
            self.started = true;
            self.awaiting_seek = false;
        } else if !self.started
            && let Some((now, start)) = audio_now.zip(self.audio_start)
        {
            // Hold just before zero until the audio source confirms the audio actually started.
            self.position = Some(((now - start) * self.playback_speed).min(-f64::EPSILON));
        }
    }

    fn approaching_notes(&mut self, seconds: f64) -> &[TimedNote] {
        let start = self.next_approach;
        while let Some(note) = self.data.approaches.get(self.next_approach)
            && note.approach_seconds <= seconds
        {
            self.next_approach += 1;
        }
        &self.data.approaches[start..self.next_approach]
    }

    fn due_notes(&mut self, seconds: f64) -> &[TimedNote] {
        let start = self.next;
        while let Some(note) = self.data.sequence.notes.get(self.next)
            && note.seconds <= seconds
        {
            self.next += 1;
        }
        &self.data.sequence.notes[start..self.next]
    }

    fn due_stages(&mut self, seconds: f64) -> &[SongStage] {
        let start = self.next_stage;
        while let Some(stage) = self.data.sequence.stages.get(self.next_stage)
            && stage.seconds <= seconds
        {
            self.next_stage += 1;
        }
        &self.data.sequence.stages[start..self.next_stage]
    }
}

/// Pair releases with the oldest held voice, matching `spawn_note_entities`.
/// Cache by event index so even simultaneous identical note-ons keep their own end.
pub(crate) fn note_end_times(notes: &[TimedNote]) -> Vec<Option<f64>> {
    let mut ends = vec![None; notes.len()];
    let mut active: HashMap<(usize, u8, u8), VecDeque<usize>> = HashMap::new();
    for (index, note) in notes.iter().enumerate() {
        let key = (note.track, note.channel, note.key);
        match note.kind {
            NoteKind::On => active.entry(key).or_default().push_back(index),
            NoteKind::Off => {
                if let Some(start) = active.get_mut(&key).and_then(VecDeque::pop_front) {
                    ends[start] = Some(note.seconds);
                }
            }
        }
    }
    ends
}

#[derive(Component, Default)]
struct ActiveMidiNotes(HashMap<(usize, u8, u8), VecDeque<Entity>>);

fn reset_held_notes_on_seek(
    mut seeks: MessageReader<MidiSeekEvent>,
    mut songs: Query<(&MidiPlayback, &mut ActiveMidiNotes)>,
    mut commands: Commands,
) {
    for seek in seeks.read() {
        let Ok((playback, mut active)) = songs.get_mut(seek.song) else {
            continue;
        };
        for voices in active.0.values() {
            for &entity in voices {
                commands.entity(entity).try_despawn();
            }
        }
        active.0.clear();
        for (index, note) in playback
            .data
            .sequence
            .notes
            .iter()
            .enumerate()
            .take(playback.next)
        {
            let end = playback.data.note_ends[index];
            if note.kind == NoteKind::On && end.is_none_or(|end| end >= seek.seconds) {
                let event = MidiNoteEvent::from_timed(seek.song, note, end);
                let entity = commands
                    .spawn((MidiNoteEntity { note: event }, ChildOf(seek.song)))
                    .id();
                active
                    .0
                    .entry((note.track, note.channel, note.key))
                    .or_default()
                    .push_back(entity);
            }
        }
    }
}

/// A held MIDI note. Its parent is the song's `AudioPlayer` entity.
#[derive(Component, Debug)]
pub struct MidiNoteEntity {
    pub note: MidiNoteEvent,
}

fn dispatch_notes(
    mut players: Query<(Entity, &mut MidiPlayback)>,
    clock: Res<PlaybackClock>,
    audio_time: Option<Res<Time<Real>>>,
    mut events: MessageWriter<MidiNoteEvent>,
    mut approaches: MessageWriter<MidiNoteApproachEvent>,
    mut stages: MessageWriter<MidiSongStageEvent>,
    mut player: ResMut<MusicPlayer>,
) {
    for (song, mut playback) in &mut players {
        if playback.paused {
            continue;
        }
        playback.update_clock(
            audio_time.as_ref().map(|time| time.elapsed_secs_f64()),
            clock.midi_position_seconds(song),
        );
        if playback.awaiting_seek {
            continue; // Wait for the audio source to acknowledge the seek before new onsets.
        }
        let Some(position) = playback.position_seconds() else {
            continue;
        };
        player.update_midi_tempo(song, playback.bpm_at_seconds(position));
        for stage in playback.due_stages(position) {
            stages.write(MidiSongStageEvent {
                song,
                seconds: stage.seconds,
                label: stage.label.clone(),
            });
        }
        let first_approach = playback.next_approach;
        playback.approaching_notes(position);
        for index in first_approach..playback.next_approach {
            approaches.write(MidiNoteApproachEvent(MidiNoteEvent::from_timed(
                song,
                &playback.data.approaches[index],
                playback.data.approach_ends[index],
            )));
        }
        // Catch up every due event after a slow frame, without dispatching any twice.
        let first_note = playback.next;
        playback.due_notes(position);
        for index in first_note..playback.next {
            events.write(MidiNoteEvent::from_timed(
                song,
                &playback.data.sequence.notes[index],
                playback.data.note_ends[index],
            ));
        }
    }
}

fn spawn_note_entities(
    mut commands: Commands,
    mut events: MessageReader<MidiNoteEvent>,
    mut players: Query<&mut ActiveMidiNotes>,
) {
    for event in events.read() {
        let Ok(mut active) = players.get_mut(event.song) else {
            continue; // The song may have ended or been replaced since this event was queued.
        };
        let key = (event.track, event.channel, event.key);
        match event.kind {
            NoteKind::On => {
                let entity = commands
                    .spawn((
                        Name::new(format!("MIDI note {} at {:.3}s", event.key, event.seconds)),
                        MidiNoteEntity { note: *event },
                        ChildOf(event.song),
                    ))
                    .id();
                active.0.entry(key).or_default().push_back(entity);
            }
            NoteKind::Off => {
                if let Some(voices) = active.0.get_mut(&key) {
                    if let Some(entity) = voices.pop_front() {
                        commands.entity(entity).try_despawn();
                    }
                    if voices.is_empty() {
                        active.0.remove(&key);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(seconds: f64, kind: NoteKind) -> TimedNote {
        TimedNote {
            seconds,
            approach_seconds: seconds - 0.5,
            track: 1,
            channel: 2,
            key: 60,
            velocity: 90,
            kind,
        }
    }

    #[test]
    fn restarts_share_dispatch_tables_and_reset_cursors_without_changing_fifo_releases() {
        let data = Arc::new(MidiPlaybackData::new(MidiSequence {
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.0, NoteKind::On),
                note(0.5, NoteKind::Off),
                note(1.0, NoteKind::Off),
            ],
            ..default()
        }));
        let mut first = MidiPlayback::from_shared(data.clone());
        first.schedule_start(10.0);
        assert_eq!(first.approaching_notes(-0.5).len(), 2);
        assert_eq!(first.due_notes(0.0).len(), 2);
        assert!(first.approaching_notes(0.0).is_empty());
        assert!(first.due_notes(0.0).is_empty());
        let mut restarted = MidiPlayback::from_shared(data.clone());
        assert!(Arc::ptr_eq(&first.data, &restarted.data));
        assert!(Arc::ptr_eq(&restarted.data, &data));
        assert_eq!(restarted.data.note_count, 2);
        assert_eq!(restarted.preroll_seconds(), 0.5);
        assert_eq!(restarted.approaching_notes(-0.5).len(), 2);
        assert_eq!(restarted.data.approach_ends, [Some(0.5), Some(1.0)]);
        assert_eq!(restarted.due_notes(0.0).len(), 2);
        restarted.seek_to(0.75);
        assert_eq!(restarted.next, 3);
        assert_eq!(first.next, 2);
        assert_eq!(restarted.data.note_ends, [Some(0.5), Some(1.0), None, None]);
    }

    #[test]
    fn seeking_repositions_notes_approaches_and_stages_without_replaying_the_gap() {
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.5, NoteKind::Off),
                note(1.0, NoteKind::On),
                note(1.5, NoteKind::Off),
                note(2.0, NoteKind::On),
            ],
            stages: vec![
                SongStage {
                    seconds: 0.0,
                    label: "intro".into(),
                },
                SongStage {
                    seconds: 1.0,
                    label: "verse".into(),
                },
                SongStage {
                    seconds: 2.0,
                    label: "chorus".into(),
                },
            ],
            ..default()
        });
        playback.schedule_start(20.0);
        playback.seek_to(1.25);
        assert_eq!(playback.position_seconds(), Some(1.25));
        assert!(playback.ready_to_start(None));
        assert!(playback.due_notes(1.25).is_empty());
        assert!(playback.approaching_notes(1.25).is_empty());
        assert!(playback.due_stages(1.25).is_empty());
        assert_eq!(playback.stages_through(1.25).last().unwrap().label, "verse");
        assert_eq!(playback.approaching_notes(1.5)[0].seconds, 2.0);
        playback.seek_to(0.75);
        assert_eq!(playback.approaching_notes(0.75)[0].seconds, 1.0);
        assert!(playback.approaching_notes(0.75).is_empty());
        assert_eq!(playback.due_notes(1.0)[0].kind, NoteKind::On);
        assert_eq!(playback.due_stages(1.0)[0].label, "verse");
        playback.seek_to(1.0);
        assert_eq!(playback.due_notes(1.0).len(), 1);
        assert!(playback.due_notes(1.0).is_empty());
        assert!(playback.due_stages(1.0).is_empty()); // Theme restores the boundary stage.
    }

    #[test]
    fn paused_seek_rebuilds_held_voices_and_releases_overlapping_notes_in_fifo_order() {
        let mut app = app();
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.25, NoteKind::On),
                note(1.0, NoteKind::Off),
                note(2.0, NoteKind::Off),
            ],
            ..default()
        });
        playback.set_paused(true, None);
        let song = app.world_mut().spawn(playback).id();
        for (target, count) in [(0.5, 2), (1.5, 1), (1.0, 2), (0.0, 0)] {
            app.world_mut()
                .get_mut::<MidiPlayback>(song)
                .unwrap()
                .seek_to(target);
            app.world_mut().write_message(MidiSeekEvent {
                song,
                seconds: target,
            });
            app.update();
            assert_eq!(notes(&mut app).len(), count);
        }
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .seek_to(1.0);
        app.world_mut()
            .write_message(MidiSeekEvent { song, seconds: 1.0 });
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_paused(false, None);
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(1.0);
        app.update();
        let held = notes(&mut app);
        assert_eq!(held.len(), 1);
        assert_eq!(
            app.world()
                .get::<MidiNoteEntity>(held[0])
                .unwrap()
                .note
                .end_seconds,
            Some(2.0)
        );
        app.world_mut()
            .get_mut::<MidiPlayback>(song)
            .unwrap()
            .set_test_position(2.0);
        app.update();
        assert!(notes(&mut app).is_empty());
    }

    #[test]
    fn catches_up_due_notes_exactly_once() {
        let mut playback = MidiPlayback::new(MidiSequence {
            bpm: None,
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.5, NoteKind::Off),
                note(1.0, NoteKind::On),
            ],
            ..default()
        });
        assert_eq!(playback.due_notes(0.0).len(), 1);
        assert!(playback.due_notes(0.0).is_empty());
        assert_eq!(playback.due_notes(1.2).len(), 2);
        assert!(playback.due_notes(1.2).is_empty());
    }

    #[test]
    fn song_stages_dispatch_once_at_the_audio_deadline_and_catch_up_in_order() {
        let mut playback = MidiPlayback::new(MidiSequence {
            stages: vec![
                SongStage {
                    seconds: 0.0,
                    label: "intro".into(),
                },
                SongStage {
                    seconds: 1.0,
                    label: "silent".into(),
                },
                SongStage {
                    seconds: 2.0,
                    label: "verse".into(),
                },
            ],
            ..default()
        });
        assert!(playback.due_stages(-0.01).is_empty());
        assert_eq!(playback.due_stages(0.0)[0].label, "intro");
        assert!(playback.due_stages(0.0).is_empty());
        playback.set_visual_bpm(90.0);
        let labels = playback
            .due_stages(3.0)
            .iter()
            .map(|stage| stage.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, ["silent", "verse"]);
        assert!(playback.due_stages(3.0).is_empty());
    }

    #[test]
    fn dispatched_notes_keep_their_own_fifo_release_times_across_bpm_changes() {
        let other_track = |seconds, kind| TimedNote {
            track: 2,
            ..note(seconds, kind)
        };
        let other_channel = |seconds, kind| TimedNote {
            channel: 3,
            ..note(seconds, kind)
        };
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.0, NoteKind::On),
                other_track(0.1, NoteKind::On),
                other_channel(0.2, NoteKind::On),
                other_track(0.3, NoteKind::Off),
                other_channel(0.4, NoteKind::Off),
                note(0.5, NoteKind::Off),
                note(1.0, NoteKind::Off),
                note(1.2, NoteKind::On), // Deliberately unmatched.
                TimedNote {
                    key: 61,
                    ..note(1.3, NoteKind::On)
                },
                TimedNote {
                    key: 61,
                    ..note(1.3, NoteKind::Off)
                },
            ],
            ..default()
        });
        playback.set_visual_bpm(240.0);
        playback.update_clock(None, Some(2.0));
        let mut app = app();
        app.world_mut().spawn(playback);
        app.update();
        let messages = app.world().resource::<Messages<MidiNoteEvent>>();
        let mut cursor = messages.get_cursor();
        let dispatched: Vec<_> = cursor
            .read(messages)
            .filter(|note| note.kind == NoteKind::On)
            .collect();
        assert_eq!(
            dispatched
                .iter()
                .map(|note| note.end_seconds)
                .collect::<Vec<_>>(),
            [Some(0.5), Some(1.0), Some(0.3), Some(0.4), None, Some(1.3)]
        );
        assert_eq!(dispatched[0].approach_seconds, -0.25);
        let messages = app.world().resource::<Messages<MidiNoteApproachEvent>>();
        let mut cursor = messages.get_cursor();
        assert_eq!(
            cursor
                .read(messages)
                .map(|note| note.0.end_seconds)
                .collect::<Vec<_>>(),
            [Some(0.5), Some(1.0), Some(0.3), Some(0.4), None, Some(1.3)]
        );
    }

    #[test]
    fn first_notes_have_a_full_visual_lead_before_audio_starts() {
        let mut playback = MidiPlayback::new(MidiSequence {
            bpm: None,
            notes: vec![
                note(0.0, NoteKind::On),
                note(0.5, NoteKind::Off),
                note(1.0, NoteKind::On),
            ],
            ..default()
        });
        playback.schedule_start(20.0);
        assert_eq!(playback.preroll_seconds(), 0.5);
        playback.update_clock(Some(19.5), None);
        assert_eq!(playback.position_seconds(), Some(-0.5));
        assert_eq!(playback.approaching_notes(-0.5).len(), 1);
        assert!(playback.due_notes(-0.5).is_empty());
        playback.update_clock(Some(20.1), None);
        assert!(playback.position_seconds().unwrap() < 0.0);
        playback.update_clock(Some(20.1), Some(0.02));
        assert_eq!(playback.due_notes(0.02).len(), 1);
        assert!(playback.approaching_notes(0.02).is_empty());
        assert_eq!(playback.approaching_notes(0.5).len(), 1);
        assert!(playback.approaching_notes(0.5).is_empty());
    }

    #[test]
    fn speed_changes_preserve_preroll_position_deadlines_and_launched_approaches() {
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![note(0.0, NoteKind::On), note(1.0, NoteKind::On)],
            ..default()
        });
        playback.set_playback_speed(0.5, None);
        playback.schedule_start(21.0); // Half a source second takes one real second.
        playback.update_clock(Some(20.0), None);
        assert_eq!(playback.position_seconds(), Some(-0.5));
        assert_eq!(playback.approaching_notes(-0.5).len(), 1);
        playback.update_clock(Some(20.5), None);
        assert_eq!(playback.position_seconds(), Some(-0.25));
        playback.set_playback_speed(2.0, Some(20.5));
        assert_eq!(playback.position_seconds(), Some(-0.25));
        assert!(!playback.ready_to_start(Some(20.624)));
        assert!(playback.ready_to_start(Some(20.625)));
        playback.update_clock(Some(20.5625), None);
        assert_eq!(playback.position_seconds(), Some(-0.125));
        assert!(playback.approaching_notes(-0.125).is_empty());
        playback.update_clock(Some(20.7), Some(0.02));
        assert_eq!(playback.due_notes(0.02).len(), 1);
        playback.set_playback_speed(0.25, Some(21.0));
        playback.update_clock(Some(22.0), Some(0.5));
        // Once started, the audio source already accounts for speed. Do not scale it.
        assert_eq!(playback.position_seconds(), Some(0.5));
        assert!(playback.due_notes(0.5).is_empty());
        assert_eq!(playback.approaching_notes(0.5).len(), 1);
        assert!(playback.approaching_notes(0.5).is_empty());
    }

    #[test]
    fn changing_speed_during_paused_preroll_keeps_the_frozen_position() {
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![note(0.0, NoteKind::On)],
            ..default()
        });
        playback.schedule_start(20.0);
        playback.update_clock(Some(19.75), None);
        playback.set_paused(true, Some(19.8));
        playback.set_playback_speed(0.5, Some(25.0));
        playback.update_clock(Some(25.0), None);
        assert_eq!(playback.position_seconds(), Some(-0.25));
        assert!(!playback.ready_to_start(Some(25.0)));
        playback.set_playback_speed(2.0, Some(26.0));
        assert_eq!(playback.position_seconds(), Some(-0.25));
        playback.set_paused(false, Some(30.0));
        assert!(!playback.ready_to_start(Some(30.124)));
        assert!(playback.ready_to_start(Some(30.125)));
        playback.update_clock(Some(30.0625), None);
        assert_eq!(playback.position_seconds(), Some(-0.125));
    }

    #[test]
    fn bpm_corrections_reschedule_future_triangles_without_repeating_launched_notes() {
        let mut playback = MidiPlayback::new(MidiSequence {
            bpm: None,
            notes: vec![
                note(0.0, NoteKind::On),
                note(1.0, NoteKind::On),
                note(2.0, NoteKind::On),
            ],
            ..default()
        });
        assert_eq!(playback.approaching_notes(-0.5).len(), 1);
        playback.set_visual_bpm(60.0);
        let approaches = playback.approaching_notes(0.0);
        assert_eq!(approaches.len(), 1);
        assert_eq!(approaches[0].seconds, 1.0);
        assert_eq!(approaches[0].approach_seconds, 0.0);
        playback.set_visual_bpm(240.0);
        assert!(playback.approaching_notes(1.74).is_empty());
        assert_eq!(playback.approaching_notes(1.75).len(), 1);
        assert!(playback.approaching_notes(3.0).is_empty());
        assert_eq!(playback.due_notes(2.0).len(), 3);
    }

    #[test]
    fn visual_clock_follows_the_audio_source_and_freezes_when_playback_pauses() {
        let mut playback = MidiPlayback::new(MidiSequence::default());
        playback.schedule_start(20.0);
        playback.update_clock(Some(22.0), Some(1.9));
        assert_eq!(playback.position_seconds(), Some(1.9));
        playback.update_clock(Some(25.0), None);
        assert_eq!(playback.position_seconds(), Some(1.9));
        playback.update_clock(Some(30.0), Some(2.0));
        assert_eq!(playback.position_seconds(), Some(2.0));
    }

    #[test]
    fn pausing_preroll_preserves_the_remaining_lead_in_and_defers_audio() {
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![note(0.0, NoteKind::On), note(0.5, NoteKind::Off)],
            ..default()
        });
        playback.schedule_start(20.0);
        playback.update_clock(Some(19.5), None);
        assert_eq!(playback.approaching_notes(-0.5).len(), 1);
        playback.update_clock(Some(19.75), None);
        playback.set_paused(true, Some(19.75));
        playback.update_clock(Some(25.0), Some(0.1));
        assert_eq!(playback.position_seconds(), Some(-0.25));
        assert!(!playback.ready_to_start(Some(25.0)));

        playback.set_paused(false, Some(29.75));
        assert!(!playback.ready_to_start(Some(29.99)));
        assert!(playback.ready_to_start(Some(30.0)));
        playback.update_clock(Some(29.875), None);
        assert_eq!(playback.position_seconds(), Some(-0.125));
        assert!(playback.approaching_notes(-0.125).is_empty());
        playback.update_clock(Some(30.02), Some(0.01));
        assert_eq!(playback.due_notes(0.01).len(), 1);
        assert!(playback.due_notes(0.01).is_empty());
    }

    #[test]
    fn pausing_a_started_song_freezes_notes_and_resumes_from_the_audio_source() {
        let mut playback = MidiPlayback::new(MidiSequence {
            notes: vec![note(0.0, NoteKind::On), note(0.5, NoteKind::Off)],
            ..default()
        });
        playback.schedule_start(20.0);
        playback.update_clock(Some(20.25), Some(0.25));
        assert_eq!(playback.due_notes(0.25).len(), 1);
        playback.set_paused(true, Some(20.25));
        playback.update_clock(Some(30.0), Some(0.3));
        assert_eq!(playback.position_seconds(), Some(0.25));
        assert!(playback.due_notes(0.25).is_empty());
        playback.set_paused(false, Some(30.25));
        assert!(playback.ready_to_start(Some(30.25)));
        playback.update_clock(Some(30.5), Some(0.5));
        assert_eq!(playback.position_seconds(), Some(0.5));
        assert_eq!(playback.due_notes(0.5).len(), 1);
        assert!(playback.due_notes(0.5).is_empty());
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MidiPlaybackPlugin));
        app
    }

    fn send(app: &mut App, song: Entity, kind: NoteKind, track: usize) {
        app.world_mut().write_message(MidiNoteEvent {
            song,
            kind,
            track,
            seconds: 0.0,
            approach_seconds: -0.5,
            end_seconds: None,
            channel: 2,
            key: 60,
            velocity: 90,
        });
    }

    fn notes(app: &mut App) -> Vec<Entity> {
        let world = app.world_mut();
        let mut query = world.query_filtered::<Entity, With<MidiNoteEntity>>();
        query.iter(world).collect()
    }

    #[test]
    fn note_events_spawn_entities_and_note_off_releases_the_matching_voice() {
        let mut app = app();
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(MidiSequence::default()))
            .id();
        send(&mut app, song, NoteKind::On, 0);
        send(&mut app, song, NoteKind::On, 1);
        send(&mut app, song, NoteKind::On, 1);
        app.update();
        assert_eq!(notes(&mut app).len(), 3);

        send(&mut app, song, NoteKind::Off, 1);
        app.update();
        assert_eq!(notes(&mut app).len(), 2);
        let remaining = notes(&mut app);
        assert!(remaining.iter().any(|entity| {
            app.world()
                .get::<MidiNoteEntity>(*entity)
                .unwrap()
                .note
                .track
                == 0
        }));

        app.world_mut().entity_mut(song).despawn();
        assert!(notes(&mut app).is_empty());
        send(&mut app, song, NoteKind::On, 0);
        app.update();
        assert!(notes(&mut app).is_empty());
    }

    #[test]
    fn note_on_and_off_in_one_frame_do_not_leak_an_entity() {
        let mut app = app();
        let song = app
            .world_mut()
            .spawn(MidiPlayback::new(MidiSequence::default()))
            .id();
        send(&mut app, song, NoteKind::On, 0);
        send(&mut app, song, NoteKind::Off, 0);
        app.update();
        assert!(notes(&mut app).is_empty());
    }
}
