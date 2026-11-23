use std::{collections::TryReserveError, io, path::PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("read audio {}", path.display())]
    ReadAudio {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("decode audio {}", path.display())]
    DecodeAudio {
        path: PathBuf,
        #[source]
        source: rodio::decoder::DecoderError,
    },
    #[error("read Ogg packets from {}", path.display())]
    ReadOggAudio {
        path: PathBuf,
        #[source]
        source: ogg::OggReadError,
    },
    #[error("decode Ogg Opus audio {}", path.display())]
    DecodeOpus {
        path: PathBuf,
        #[source]
        source: rusty_opus::Error,
    },
    #[error("invalid audio: {0}")]
    InvalidAudio(&'static str),
    #[error("audio buffer is too large")]
    AudioTooLarge,
    #[error("allocate audio buffer")]
    AllocateAudio(#[from] TryReserveError),
    #[error("resample audio: {0}")]
    Resample(String),
    #[error("invalid BS-Roformer-SW model: {0}")]
    InvalidModel(&'static str),
    #[error("parse BS-Roformer-SW stem_names metadata")]
    ParseStemNames(#[source] serde_json::Error),
    #[error("resolve ONNX model {}", path.display())]
    ResolveModelPath {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("load ONNX model {}", path.display())]
    LoadModel {
        path: PathBuf,
        #[source]
        source: ort::Error,
    },
    #[error("ONNX model {} changed during provider fallback", .0.display())]
    ModelChanged(PathBuf),
    #[error("ONNX Runtime error")]
    OnnxRuntime(#[from] ort::Error),
    #[error("ONNX thread count is too large")]
    InvalidThreadCount,
    #[error("run BS-Roformer-SW chunk {chunk} of {total}")]
    Inference {
        chunk: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("BS-Roformer-SW output did not match the model's declared shape")]
    InvalidInferenceOutput,
    #[error("invalid Transkun V2 model: {0}")]
    InvalidTranskunModel(&'static str),
    #[error("parse Transkun V2 pitch_order metadata")]
    ParseTranskunPitches(#[source] serde_json::Error),
    #[error("run Transkun chunk {chunk} of {total}")]
    TranskunInference {
        chunk: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("invalid Transkun output: {0}")]
    InvalidTranskunOutput(&'static str),
    #[error("invalid Tsumugi V1 model: {0}")]
    InvalidTsumugiModel(&'static str),
    #[error("parse Tsumugi instrument_classes metadata")]
    ParseTsumugiInstruments(#[source] serde_json::Error),
    #[error("run Tsumugi window {chunk} of {total}")]
    TsumugiInference {
        chunk: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("invalid Tsumugi output: {0}")]
    InvalidTsumugiOutput(&'static str),
    #[error("invalid Tsumugi velocity model: {0}")]
    InvalidTsumugiVelocityModel(&'static str),
    #[error("parse Tsumugi velocity stem_classes metadata")]
    ParseTsumugiVelocityStems(#[source] serde_json::Error),
    #[error("unknown Tsumugi velocity stem {0:?}")]
    InvalidTsumugiVelocityStem(String),
    #[error("run Tsumugi velocity window {window} of {total}")]
    TsumugiVelocityInference {
        window: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("invalid Tsumugi velocity output: {0}")]
    InvalidTsumugiVelocityOutput(&'static str),
    #[error("parse MIDI template")]
    ParseVelocityMidi(#[source] midly::Error),
    #[error("invalid MIDI template: {0}")]
    InvalidVelocityMidi(&'static str),
    #[error("invalid MDX23C DrumSep model: {0}")]
    InvalidDrumSepModel(&'static str),
    #[error("run MDX23C DrumSep chunk {chunk} of {total}")]
    DrumSepInference {
        chunk: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("invalid MDX23C DrumSep output: {0}")]
    InvalidDrumSepOutput(&'static str),
    #[error("invalid ADTOF Frame_RNN model: {0}")]
    InvalidAdtofModel(&'static str),
    #[error("run ADTOF Frame_RNN on {stem} stem")]
    AdtofInference {
        stem: &'static str,
        #[source]
        source: ort::Error,
    },
    #[error("invalid ADTOF Frame_RNN output: {0}")]
    InvalidAdtofOutput(&'static str),
    #[error("invalid SongFormer model: {0}")]
    InvalidSongFormerModel(&'static str),
    #[error("parse SongFormer labels metadata")]
    ParseSongFormerLabels(#[source] serde_json::Error),
    #[error("run SongFormer window {window} of {total}")]
    SongFormerInference {
        window: usize,
        total: usize,
        #[source]
        source: ort::Error,
    },
    #[error("invalid SongFormer output: {0}")]
    InvalidSongFormerOutput(&'static str),
    #[error("invalid Beat This! final0 model: {0}")]
    InvalidBeatThisModel(&'static str),
    #[error("run Beat This! final0 on the song")]
    BeatThisInference(#[source] ort::Error),
    #[error("invalid Beat This! output tensor {0}")]
    InvalidBeatThisOutput(&'static str),
    #[error("invalid beat DBN configuration: {0}")]
    InvalidBeatDbnOptions(&'static str),
    #[error(
        "invalid beat DBN logits: expected equally sized finite tensors at a positive frame rate"
    )]
    InvalidBeatDbnLogits,
    #[error("beat DBN state space is too large")]
    BeatDbnTooLarge,
    #[error("allocate beat DBN state space")]
    AllocateBeatDbn(#[source] TryReserveError),
    #[error("time between MIDI events exceeds the maximum delta")]
    MidiDeltaTooLarge,
    #[error("write piano transcription as MIDI")]
    WriteMidi(#[source] io::Error),
    #[error("write Tsumugi transcription as MIDI")]
    WriteTsumugiMidi(#[source] io::Error),
    #[error("write drum transcription as MIDI")]
    WriteDrumMidi(#[source] io::Error),
    #[error("write MIDI with predicted velocities")]
    WriteVelocityMidi(#[source] io::Error),
}
