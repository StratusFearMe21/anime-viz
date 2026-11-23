//! One source-song clock for MIDI and visuals, sampled once per frame.

use bevy::prelude::*;

#[cfg(feature = "video-export")]
use crate::export::ExportClock;
use crate::{
    midi_playback::MidiSeekEvent,
    player::{AudioPlayhead, MusicPlayer},
    settings::VisualSettings,
};

#[derive(Resource, Default)]
pub(crate) struct PlaybackClock {
    song: Option<Entity>,
    seconds: Option<f64>,
    running: bool,
    #[cfg(feature = "video-export")]
    exporting: bool,
    smooth: SmoothAudioClock,
}

impl PlaybackClock {
    /// Audio-confirmed source time; paused playback and preroll hold the dancer.
    pub fn position_seconds(&self, song: Entity) -> Option<f64> {
        self.midi_position_seconds(song)
            .filter(|&seconds| seconds >= 0.0)
    }

    /// Export also supplies negative, exact preroll timestamps.
    pub fn midi_position_seconds(&self, song: Entity) -> Option<f64> {
        (self.song == Some(song) && self.running)
            .then_some(self.seconds)
            .flatten()
    }

    fn seek(&mut self, song: Entity, seconds: f64) {
        self.song = Some(song);
        self.seconds = Some(seconds);
        self.running = false;
        self.smooth = SmoothAudioClock::default();
    }

    fn sample_audio(
        &mut self,
        song: Option<Entity>,
        elapsed: f64,
        playhead: Option<f64>,
        speed: f64,
        settings: &VisualSettings,
    ) {
        let reset = self.song != song;
        #[cfg(feature = "video-export")]
        let reset = reset || self.exporting;
        if reset {
            *self = Self { song, ..default() };
        }
        self.running = playhead.is_some_and(f64::is_finite);
        if let Some(seconds) = self.smooth.sample(elapsed, playhead, speed, settings) {
            self.seconds = Some(seconds);
        }
    }

    #[cfg(feature = "video-export")]
    fn sample_export(&mut self, export: &ExportClock) {
        self.song = export.song;
        self.seconds = Some(export.seconds);
        self.running = export.song.is_some();
        self.exporting = true;
        self.smooth = SmoothAudioClock::default();
    }
}

#[derive(Default)]
struct SmoothAudioClock {
    seconds: f64,
    elapsed: Option<f64>,
    playhead: Option<f64>,
    observed_at: f64,
    speed: f64,
}

impl SmoothAudioClock {
    fn sample(
        &mut self,
        elapsed: f64,
        playhead: Option<f64>,
        speed: f64,
        settings: &VisualSettings,
    ) -> Option<f64> {
        let previous_elapsed = self.elapsed.replace(elapsed);
        let Some(playhead) = playhead.filter(|seconds| seconds.is_finite()) else {
            // Pauses and pending sink creation/seeks must not accumulate wall time.
            self.observed_at = elapsed;
            self.speed = speed;
            return None;
        };
        let Some(previous_playhead) = self.playhead else {
            self.seconds = playhead;
            self.playhead = Some(playhead);
            self.observed_at = elapsed;
            self.speed = speed;
            return Some(playhead);
        };
        let delta = previous_elapsed.map_or(0.0, |previous| (elapsed - previous).max(0.0));
        let predicted = self.seconds + delta * self.speed;
        let corrected = if playhead != previous_playhead {
            let observed_delta = (elapsed - self.observed_at).max(0.0);
            self.playhead = Some(playhead);
            self.observed_at = elapsed;
            if delta >= settings.smoothing_frame_limit.max(0.001) {
                playhead
            } else {
                let weight =
                    1.0 - (-observed_delta / settings.clock_correction_seconds.max(0.001)).exp();
                predicted + (playhead - predicted) * weight
            }
        } else {
            // A repeated playhead is not a new measurement. Advance from Bevy's
            // elapsed time without repeatedly pulling toward the stale position.
            predicted
        };
        self.seconds = corrected.max(self.seconds);
        self.speed = speed;
        Some(self.seconds)
    }
}

pub(crate) fn update_playback_clock(
    mut clock: ResMut<PlaybackClock>,
    player: Res<MusicPlayer>,
    audio: AudioPlayhead,
    time: Option<Res<Time<Real>>>,
    #[cfg(feature = "video-export")] export: Option<Res<ExportClock>>,
    mut seeks: MessageReader<MidiSeekEvent>,
    settings: Res<VisualSettings>,
) {
    #[cfg(feature = "video-export")]
    if let Some(export) = export {
        seeks.clear();
        clock.sample_export(&export);
        return;
    }
    let song = player.song_entity();
    for seek in seeks.read().filter(|seek| Some(seek.song) == song) {
        clock.seek(seek.song, seek.seconds);
    }
    let playhead = song
        .filter(|_| !player.is_paused())
        .and_then(|song| audio.position_seconds(song));
    clock.sample_audio(
        song,
        time.as_ref().map_or(0.0, |time| time.elapsed_secs_f64()),
        playhead,
        player.playback_speed(),
        &settings,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_clock_advances_between_audio_updates_at_each_playback_speed() {
        let settings = VisualSettings::default();
        let song = Entity::PLACEHOLDER;
        for speed in [0.25, 0.5, 1.0, 2.0] {
            let mut clock = PlaybackClock::default();
            clock.sample_audio(Some(song), 0.0, Some(0.0), speed, &settings);
            let mut previous = 0.0;
            let mut previous_playhead = 0.0;
            for frame in 1..=240 {
                let elapsed = f64::from(frame) / 120.0;
                let playhead = (elapsed / 0.05).floor() * 0.05 * speed;
                clock.sample_audio(Some(song), elapsed, Some(playhead), speed, &settings);
                let position = clock.position_seconds(song).unwrap();
                assert!(position > previous);
                assert!((position - elapsed * speed).abs() < 0.05 * speed);
                if playhead == previous_playhead {
                    assert!((position - previous - speed / 120.0).abs() < 1e-12);
                }
                previous = position;
                previous_playhead = playhead;
            }
        }
    }

    #[test]
    fn fresh_playheads_correct_drift_and_stale_playheads_do_not_repeat_the_correction() {
        let settings = VisualSettings::default();
        let mut clock = PlaybackClock::default();
        let song = Entity::PLACEHOLDER;
        clock.sample_audio(Some(song), 0.0, Some(0.0), 1.0, &settings);
        clock.sample_audio(Some(song), 0.01, Some(0.0), 1.0, &settings);
        assert_eq!(clock.position_seconds(song), Some(0.01));
        clock.sample_audio(Some(song), 0.02, Some(0.01), 1.0, &settings);
        let corrected = clock.position_seconds(song).unwrap();
        assert!(corrected > 0.01 && corrected < 0.02);
        clock.sample_audio(Some(song), 0.03, Some(0.01), 1.0, &settings);
        assert!((clock.position_seconds(song).unwrap() - corrected - 0.01).abs() < 1e-12);
        clock.sample_audio(Some(song), 1.0, Some(0.95), 1.0, &settings);
        assert_eq!(clock.position_seconds(song), Some(0.95));
    }

    #[test]
    fn pauses_freeze_the_shared_clock_without_accumulating_a_resume_jump() {
        let settings = VisualSettings::default();
        let mut clock = PlaybackClock::default();
        let song = Entity::PLACEHOLDER;
        clock.sample_audio(Some(song), 1.0, Some(0.5), 1.0, &settings);
        clock.sample_audio(Some(song), 1.01, Some(0.5), 1.0, &settings);
        let frozen = clock.seconds;
        for elapsed in [1.02, 5.0, 10.0] {
            clock.sample_audio(Some(song), elapsed, None, 2.0, &settings);
            assert_eq!(clock.position_seconds(song), None);
            assert_eq!(clock.seconds, frozen);
        }
        clock.sample_audio(Some(song), 10.01, Some(0.5), 2.0, &settings);
        assert!((clock.position_seconds(song).unwrap() - frozen.unwrap() - 0.02).abs() < 1e-12);
    }

    #[test]
    fn rate_changes_rebase_prediction_without_rescaling_source_seconds() {
        let settings = VisualSettings::default();
        let mut clock = PlaybackClock::default();
        let song = Entity::PLACEHOLDER;
        clock.sample_audio(Some(song), 1.0, Some(2.0), 0.5, &settings);
        clock.sample_audio(Some(song), 1.01, Some(2.0), 2.0, &settings);
        assert!((clock.position_seconds(song).unwrap() - 2.005).abs() < 1e-12);
        clock.sample_audio(Some(song), 1.02, Some(2.0), 2.0, &settings);
        assert!((clock.position_seconds(song).unwrap() - 2.025).abs() < 1e-12);
    }

    #[test]
    fn seeks_replacements_and_completion_discard_the_previous_clock_history() {
        let settings = VisualSettings::default();
        let mut clock = PlaybackClock::default();
        let mut world = World::new();
        let song = world.spawn_empty().id();
        let replacement = world.spawn_empty().id();
        clock.sample_audio(Some(song), 1.0, Some(5.0), 1.0, &settings);
        clock.seek(song, 0.25);
        clock.sample_audio(Some(song), 2.0, None, 1.0, &settings);
        assert_eq!(clock.seconds, Some(0.25));
        assert_eq!(clock.position_seconds(song), None); // Await the sink seek.
        clock.sample_audio(Some(song), 2.01, Some(0.25), 1.0, &settings);
        assert_eq!(clock.position_seconds(song), Some(0.25));
        clock.seek(song, 10.0);
        clock.sample_audio(Some(song), 2.02, Some(10.0), 1.0, &settings);
        assert_eq!(clock.position_seconds(song), Some(10.0));
        clock.sample_audio(None, 3.0, None, 1.0, &settings);
        assert_eq!(clock.position_seconds(song), None);
        clock.sample_audio(Some(replacement), 3.01, None, 1.0, &settings);
        assert_eq!(clock.position_seconds(replacement), None);
        clock.sample_audio(Some(replacement), 3.02, Some(0.0), 1.0, &settings);
        assert_eq!(clock.position_seconds(replacement), Some(0.0));
        assert_eq!(clock.position_seconds(song), None);
    }

    #[cfg(feature = "video-export")]
    #[test]
    fn export_bypasses_audio_smoothing_for_exact_preroll_repeated_and_backward_times() {
        let settings = VisualSettings::default();
        let mut clock = PlaybackClock::default();
        let song = Entity::PLACEHOLDER;
        clock.sample_audio(Some(song), 10.0, Some(9.0), 2.0, &settings);
        for seconds in [-0.5, -0.1, 0.0, 1.0 / 60.0, 2.0, 2.0, 0.25] {
            clock.sample_export(&ExportClock {
                song: Some(song),
                seconds,
            });
            assert_eq!(clock.midi_position_seconds(song), Some(seconds));
            assert_eq!(
                clock.position_seconds(song),
                (seconds >= 0.0).then_some(seconds)
            );
        }
        clock.sample_audio(Some(song), 20.0, Some(0.0), 1.0, &settings);
        assert_eq!(clock.position_seconds(song), Some(0.0));
    }
}
