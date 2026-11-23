//! Offline audio processing for Oscili.

mod audio;
mod beat_this;
#[cfg(feature = "cli")]
pub mod cli;
mod drums;
mod error;
pub mod midi;
mod opus;
#[cfg(feature = "cli")]
mod process;
mod progress;
mod separation;
mod session;
mod songformer;
#[cfg(feature = "cli")]
mod stem_loudness;
mod transcription;
mod tsumugi;
mod tsumugi_velocity;

pub use audio::{Audio, resample_planar};
pub use beat_this::{BeatDbnOptions, BeatLogits, BeatThis, BeatTimes, infer_beats, track_beats};
pub use drums::{DrumNote, DrumTranscriber, DrumTranscription, transcribe_drums};
pub use error::Error;
pub use oscili_media::midi::SongSection;
#[cfg(feature = "cli")]
pub use process::process_song;
pub use progress::{NoProgress, ProgressReporter, ProgressTask};
pub use separation::{BsRoformer, MODEL_SAMPLE_RATE, STEM_NAMES, StemAudio};
pub use songformer::{SongFormer, analyze_song_sections};
pub use transcription::{PianoEvent, PianoTranscription, Transkun, transcribe_piano};
pub use tsumugi::{
    Tsumugi, TsumugiInstrument, TsumugiNote, TsumugiTranscription, transcribe_tsumugi,
};
pub use tsumugi_velocity::{TsumugiVelocity, predict_tsumugi_velocity};
