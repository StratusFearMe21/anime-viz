//! Independent transcriptions of the same recording, sampled on one transport.
use std::{fs, io::ErrorKind, path::Path};

use bevy::prelude::*;

use super::{
    MuScore, MuTexture,
    smart_mix::{Events, Evidence},
};
use crate::midi::{MidiSequence, NoteKind};
use crate::midi_playback::note_end_times;

pub(crate) const SOURCES: [(&str, &str); 5] = [
    ("MuScriptor Large", "muscriptor.mid"),
    ("Dettato", "dettato.mid"),
    ("Tsumugi mix", "tsumugi-mix.mid"),
    ("Tsumugi stems", "tsumugi-stems.mid"),
    ("Ravewave", "ravewave.mid"),
];
pub(crate) const LANES: usize = SOURCES.len();

pub(crate) struct Source {
    pub score: MuScore,
    pub(super) events: Events,
    pub notes: usize,
    pub drums: usize,
}

#[derive(Default)]
pub(crate) struct Scores(pub [Option<Source>; LANES], pub(super) Evidence);

impl Scores {
    pub fn load(song: &Path, texture: Option<&MuTexture>) -> Self {
        let directory = song.with_extension("scores");
        Self(
            std::array::from_fn(|i| {
                let path = directory.join(SOURCES[i].1);
                let bytes = match fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(err) if err.kind() == ErrorKind::NotFound => return None,
                    Err(err) => {
                        warn!("{}: {err}", path.display());
                        return None;
                    }
                };
                let mut sequence = MidiSequence::parse(&bytes)
                    .map_err(|err| warn!("{}: {err}", path.display()))
                    .ok()?;
                sequence.mu_texture = texture.cloned();
                let ends = note_end_times(&sequence.notes);
                let (mut notes, mut drums) = (0, 0);
                for note in &sequence.notes {
                    if note.kind == NoteKind::On && note.velocity > 0 {
                        if note.channel == 9 {
                            drums += 1;
                        } else {
                            notes += 1;
                        }
                    }
                }
                Some(Source {
                    events: Events::read(&sequence, &ends),
                    score: MuScore::new(&sequence, &ends),
                    notes,
                    drums,
                })
            }),
            Evidence::beside(song, &directory),
        )
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Preview {
    #[default]
    Companion,
    Compare,
    Smart,
    Solo(usize),
}

// Rectangles are normalized to the native window, with the origin at top left.
// Export has no egui pass and retains the full-frame companion view.
#[derive(Resource, Clone, PartialEq)]
pub(crate) struct Studio {
    pub preview: Preview,
    pub panels: Vec<Rect>,
    pub compare_mix: bool,
}
impl Default for Studio {
    fn default() -> Self {
        Self {
            preview: Preview::Companion,
            compare_mix: false,
            panels: vec![Rect::new(0., 0., 1., 1.)],
        }
    }
}

impl Studio {
    pub fn native() -> Self {
        Self {
            preview: Preview::Compare,
            compare_mix: true,
            ..Self::default()
        }
    }

    pub fn waiting_for_comparison(&self, has_song: bool) -> bool {
        !has_song && matches!(self.preview, Preview::Compare | Preview::Smart)
    }

    pub fn uses_mix(&self) -> bool {
        self.preview == Preview::Smart || self.preview == Preview::Compare && self.compare_mix
    }
}
