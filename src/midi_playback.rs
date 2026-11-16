//! Dispatch notes from the audio playhead and turn them into short-lived Bevy entities.

use std::collections::{HashMap, VecDeque};

use bevy::prelude::*;
use bevy_seedling::{
    pool::Sampler,
    prelude::{Audio, AudioTime},
};

use crate::{
    midi::{DRUM_CHANNEL, MidiSequence, NoteKind, SongStage, TimedNote},
    player::MusicPlayerSystems,
};

pub struct MidiPlaybackPlugin;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MidiPlaybackSystems;

impl Plugin for MidiPlaybackPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<MidiNoteEvent>()
            .add_message::<MidiNoteApproachEvent>()
            .add_message::<MidiSongStageEvent>()
            .add_systems(
                Update,
                (dispatch_notes, spawn_note_entities)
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

#[derive(Component)]
#[require(ActiveMidiNotes, Transform, Visibility)]
pub struct MidiPlayback {
    sequence: MidiSequence,
    approaches: Vec<TimedNote>,
    note_ends: Vec<Option<f64>>,
    approach_ends: Vec<Option<f64>>,
    next: usize,
    next_approach: usize,
    next_stage: usize,
    lowest_drum_key: Option<u8>,
    audio_start: Option<f64>,
    position: Option<f64>,
    started: bool,
    paused: bool,
    paused_at: Option<f64>,
}

impl MidiPlayback {
    pub fn new(mut sequence: MidiSequence) -> Self {
        sequence.ensure_pitch_ranges();
        let note_ends = note_end_times(&sequence.notes);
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
        // Inspect the whole song so shapes do not change when a lower drum first plays.
        let lowest_drum_key = approaches
            .iter()
            .filter(|note| note.channel == DRUM_CHANNEL)
            .map(|note| note.key)
            .min();
        Self {
            sequence,
            approaches,
            note_ends,
            approach_ends,
            next: 0,
            next_approach: 0,
            next_stage: 0,
            lowest_drum_key,
            audio_start: None,
            position: None,
            started: false,
            paused: false,
            paused_at: None,
        }
    }

    pub fn schedule_start(&mut self, audio_start: f64) {
        self.audio_start = Some(audio_start);
        self.position = Some(-self.preroll_seconds());
    }

    pub fn preroll_seconds(&self) -> f64 {
        self.sequence.preroll_seconds()
    }

    pub fn set_paused(&mut self, paused: bool, audio_now: Option<f64>) {
        if self.paused == paused {
            return;
        }
        if paused {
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
    pub fn set_visual_bpm(&mut self, bpm: f64) {
        self.sequence.set_visual_bpm(bpm);
        if bpm.is_finite() && bpm > 0.0 {
            for note in &mut self.approaches {
                note.approach_seconds = note.seconds - 60.0 / bpm;
            }
        }
    }

    pub fn position_seconds(&self) -> Option<f64> {
        self.position
    }

    pub fn lowest_drum_key(&self) -> Option<u8> {
        self.lowest_drum_key
    }

    pub fn is_loudest_at(&self, track: usize, seconds: f64) -> bool {
        self.sequence.is_loudest_at(track, seconds)
    }

    pub fn pitch_blend_at(&self, seconds: f64, key: u8) -> f32 {
        self.sequence.pitch_blend_at(seconds, key)
    }

    fn update_clock(&mut self, audio_now: Option<f64>, sampler_position: Option<f64>) {
        if self.paused {
            return;
        }
        if let Some(position) = sampler_position {
            self.position = Some(position);
            self.started = true;
        } else if !self.started
            && let Some((now, start)) = audio_now.zip(self.audio_start)
        {
            // Hold just before zero until the sampler confirms the audio actually started.
            self.position = Some((now - start).min(-f64::EPSILON));
        }
    }

    fn approaching_notes(&mut self, seconds: f64) -> &[TimedNote] {
        let start = self.next_approach;
        while let Some(note) = self.approaches.get(self.next_approach)
            && note.approach_seconds <= seconds
        {
            self.next_approach += 1;
        }
        &self.approaches[start..self.next_approach]
    }

    fn due_notes(&mut self, seconds: f64) -> &[TimedNote] {
        let start = self.next;
        while let Some(note) = self.sequence.notes.get(self.next)
            && note.seconds <= seconds
        {
            self.next += 1;
        }
        &self.sequence.notes[start..self.next]
    }

    fn due_stages(&mut self, seconds: f64) -> &[SongStage] {
        let start = self.next_stage;
        while let Some(stage) = self.sequence.stages.get(self.next_stage)
            && stage.seconds <= seconds
        {
            self.next_stage += 1;
        }
        &self.sequence.stages[start..self.next_stage]
    }
}

/// Pair releases with the oldest held voice, matching `spawn_note_entities`.
/// Cache by event index so even simultaneous identical note-ons keep their own end.
fn note_end_times(notes: &[TimedNote]) -> Vec<Option<f64>> {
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

/// A held MIDI note. Its parent is the song's `SamplePlayer` entity.
#[derive(Component, Debug)]
pub struct MidiNoteEntity {
    pub note: MidiNoteEvent,
}

fn dispatch_notes(
    mut players: Query<(Entity, Option<&Sampler>, &mut MidiPlayback)>,
    audio_time: Option<Res<Time<Audio>>>,
    mut events: MessageWriter<MidiNoteEvent>,
    mut approaches: MessageWriter<MidiNoteApproachEvent>,
    mut stages: MessageWriter<MidiSongStageEvent>,
) {
    for (song, sampler, mut playback) in &mut players {
        if playback.paused {
            continue;
        }
        let sampler_position = sampler
            .filter(|sampler| sampler.is_playing())
            .and_then(|sampler| sampler.try_playhead_seconds())
            .map(|position| position.0);
        playback.update_clock(
            audio_time.as_ref().map(|time| time.now().0),
            sampler_position,
        );
        let Some(position) = playback.position_seconds() else {
            continue;
        };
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
                &playback.approaches[index],
                playback.approach_ends[index],
            )));
        }
        // Catch up every due event after a slow frame, without dispatching any twice.
        let first_note = playback.next;
        playback.due_notes(position);
        for index in first_note..playback.next {
            events.write(MidiNoteEvent::from_timed(
                song,
                &playback.sequence.notes[index],
                playback.note_ends[index],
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
    fn drum_baseline_uses_all_drum_note_ons_including_later_tracks() {
        let drum = |seconds, key, track, kind| TimedNote {
            channel: DRUM_CHANNEL,
            key,
            track,
            ..note(seconds, kind)
        };
        let sequence = MidiSequence {
            bpm: None,
            notes: vec![
                TimedNote {
                    key: 12,
                    ..note(0.0, NoteKind::On)
                },
                drum(0.0, 51, 0, NoteKind::On),
                drum(1.0, 20, 0, NoteKind::Off),
                drum(2.0, 42, 1, NoteKind::On),
                drum(100.0, 35, 2, NoteKind::On),
            ],
            ..default()
        };
        let mut playback = MidiPlayback::new(sequence);
        assert_eq!(playback.lowest_drum_key(), Some(35));
        playback.due_notes(2.0);
        playback.set_visual_bpm(90.0);
        assert_eq!(playback.lowest_drum_key(), Some(35));
        assert_eq!(
            MidiPlayback::new(MidiSequence {
                bpm: None,
                notes: vec![note(0.0, NoteKind::On)],
                ..default()
            })
            .lowest_drum_key(),
            None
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
    fn visual_clock_follows_the_sampler_and_freezes_when_playback_pauses() {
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
    fn pausing_a_started_song_freezes_notes_and_resumes_from_the_sampler() {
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
