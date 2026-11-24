//! The instrument texture used by Cassette's phone preview. An optional sibling
//! .mu.json accepts the original lab track JSON (extra analysis streams are ignored).
use bevy::prelude::*;
use serde::Deserialize;
use std::{
    fs::File,
    io::{BufReader, ErrorKind},
    path::Path,
    sync::Arc,
};

#[derive(Clone, Debug)]
pub(crate) struct MuTexture {
    rate: f32,
    frames: Arc<[Vec4]>, // texture XYZ, integrated motion
    waveform: Arc<[f32]>,
    duration: f32,
}

#[derive(Deserialize)]
struct LabTrack {
    duration: f32,
    waveform: Vec<f32>,
    neural: Streams,
}
#[derive(Deserialize)]
struct Streams {
    mert2_instrument_l14: Stream,
}
#[derive(Deserialize)]
struct Stream {
    rate: f32,
    color: Vec<[f32; 3]>,
    motion: Vec<f32>,
}

impl MuTexture {
    pub(crate) fn beside(song: &Path) -> Option<Self> {
        let path = song.with_extension("mu.json");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return None,
            Err(err) => {
                warn!("{}: {err}", path.display());
                return None;
            }
        };
        let result = serde_json::from_reader(BufReader::new(file))
            .map_err(|e| e.to_string())
            .and_then(Self::from_track);
        match result {
            Ok(texture) => Some(texture),
            Err(err) => {
                warn!("Skipping Mu texture {}: {err}", path.display());
                None
            }
        }
    }

    fn from_track(track: LabTrack) -> Result<Self, String> {
        let stream = track.neural.mert2_instrument_l14;
        if !(stream.rate.is_finite()
            && stream.rate > 0.0
            && track.duration.is_finite()
            && track.duration > 0.0)
            || stream.color.is_empty()
            || stream.color.len() != stream.motion.len()
            || track.waveform.is_empty()
            || !track
                .waveform
                .iter()
                .chain(&stream.motion)
                .chain(stream.color.iter().flatten())
                .all(|v| v.is_finite())
        {
            return Err("invalid texture timeline".into());
        }
        let mut phase = 0.0;
        let frames = stream
            .color
            .into_iter()
            .zip(stream.motion)
            .enumerate()
            .map(|(i, (xyz, motion))| {
                if i > 0 {
                    phase += motion.clamp(0.0, 1.0) / stream.rate;
                }
                Vec3::from_array(xyz)
                    .clamp(Vec3::ZERO, Vec3::ONE)
                    .extend(phase * 4.0 * 1.8 * 0.34)
            })
            .collect();
        Ok(Self {
            rate: stream.rate,
            frames,
            waveform: track.waveform.into(),
            duration: track.duration,
        })
    }

    pub(super) fn sample(&self, seconds: f64) -> Vec4 {
        let at = |ago: f32| {
            let p = ((seconds as f32 - ago) * self.rate).clamp(0.0, (self.frames.len() - 1) as f32);
            let i = p as usize;
            self.frames[i].lerp(self.frames[(i + 1).min(self.frames.len() - 1)], p.fract())
        };
        at(0.0) * 0.5 + at(0.014) * 0.3 + at(0.040) * 0.2
    }

    pub(super) fn body(&self, seconds: f64) -> f32 {
        let p = (seconds as f32 / self.duration * self.waveform.len() as f32)
            .clamp(0.0, (self.waveform.len() - 1) as f32);
        let i = p as usize;
        let level = self.waveform[i].lerp(
            self.waveform[(i + 1).min(self.waveform.len() - 1)],
            p.fract(),
        );
        ((level - 0.004) / 0.18).clamp(0.0, 1.0)
    }
}
