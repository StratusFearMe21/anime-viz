//! MIDI helpers and compatibility exports for the processing library.

use crate::Error;

pub(crate) use oscili_media::midi::TempoMap;
pub use oscili_media::midi::{
    BeatTimeline, CompanionMidi, DRUM_CHANNEL, LoudestMoment, LoudestTracks, MERGED_PPQ,
    MergedTempoMap, MidiLoadResult, MidiSequence, NoteKind, RegionPitchRanges,
    SONGFORMER_TRACK_NAME, SongStage, SongTempo, StemRouting, TimedNote, TrackColors,
    Transcription, load_companion, merge_transcriptions,
};

pub(crate) fn midi_delta(delta: u64) -> Result<midly::num::u28, Error> {
    u32::try_from(delta)
        .ok()
        .and_then(midly::num::u28::try_from)
        .ok_or(Error::MidiDeltaTooLarge)
}
