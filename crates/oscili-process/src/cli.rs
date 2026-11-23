//! Clap arguments for Oscili's offline processing commands.

pub(crate) mod run;

pub use run::run;

use std::{num::NonZeroUsize, path::PathBuf};

use clap::{Args, Parser, Subcommand};

use crate::BeatDbnOptions;

/// Arguments for the standalone `oscili-process` executable.
#[derive(Parser, Debug)]
#[command(
    version,
    about = "Separate stems, transcribe audio and analyze beats and song sections with ONNX Runtime",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Processing subcommands shared by the standalone CLI and other applications.
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Process a song into six stems and a playback-ready companion MIDI.
    Process(ProcessArgs),
    /// Separate a song into six stems with BS-Roformer-SW.
    Separate(SeparateArgs),
    /// Transcribe piano audio to MIDI with Transkun V2.
    Transcribe(TranscribeArgs),
    /// Transcribe audio to instrument tracks with a Tsumugi V1 ONNX model.
    TranscribeTsumugi(TranscribeArgs),
    /// Predict MIDI note velocities from the paired stem audio with Tsumugi.
    PredictVelocity(PredictVelocityArgs),
    /// Transcribe an isolated drum kit with MDX23C DrumSep and ADTOF.
    TranscribeDrums(TranscribeDrumsArgs),
    /// Detect labeled song sections with SongFormer and print JSON to stdout.
    Sections(SectionsArgs),
    /// Track beats and downbeats with Beat This! final0 and print timestamps as JSON.
    Beats(BeatsArgs),
}

#[derive(Args, Debug)]
pub struct ProcessArgs {
    /// Mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus song.
    pub file: PathBuf,
    /// Directory containing the exported pipeline models.
    #[arg(long, default_value = "tools/checkpoints")]
    pub models_dir: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
    /// Delete stem audio and MIDI caches after publishing the companion.
    #[arg(long)]
    pub cleanup_stems: bool,
}

#[derive(Args, Debug)]
pub struct SeparateArgs {
    /// Mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus input.
    pub input: PathBuf,
    /// Model exported by tools/export_bs_roformer_onnx.py.
    #[arg(long)]
    pub model: PathBuf,
    /// Directory for the six float32 WAV files.
    #[arg(short, long)]
    pub output_dir: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
}

#[derive(Args, Debug)]
pub struct TranscribeArgs {
    /// Mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus input.
    pub input: PathBuf,
    /// ONNX model for the selected transcription engine.
    #[arg(long)]
    pub model: PathBuf,
    /// Destination MIDI file.
    #[arg(short, long)]
    pub output: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
}

#[derive(Args, Debug)]
pub struct PredictVelocityArgs {
    /// Isolated mono or stereo stem in WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus.
    pub input: PathBuf,
    /// MIDI transcription on the same timeline as the audio.
    #[arg(long)]
    pub midi: PathBuf,
    /// Stem classification for the velocity model.
    #[arg(long, value_parser = ["bass", "drums", "guitar", "other", "piano", "vocals", "unknown"])]
    pub stem: String,
    /// Model exported by tools/export_tsumugi_velocity_onnx.py.
    #[arg(long)]
    pub model: PathBuf,
    /// Destination MIDI file.
    #[arg(short, long)]
    pub output: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
}

#[derive(Args, Debug)]
pub struct TranscribeDrumsArgs {
    /// Isolated mono or stereo drum stem in WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus.
    pub input: PathBuf,
    /// Five-stem MDX23C model exported by tools/export_mdx23c_onnx.py.
    #[arg(long)]
    pub drumsep_model: PathBuf,
    /// ADTOF Frame_RNN model exported by tools/export_adtof_onnx.py.
    #[arg(long)]
    pub adtof_model: PathBuf,
    /// Destination percussion MIDI file.
    #[arg(short, long)]
    pub output: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
}

#[derive(Args, Debug)]
pub struct SectionsArgs {
    /// Mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus input.
    pub input: PathBuf,
    /// Graph exported by tools/export_songformer_onnx.py, beside its external weights.
    #[arg(long)]
    pub model: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
}

#[derive(Args, Debug)]
pub struct BeatsArgs {
    /// Mono or stereo WAV, FLAC, MP3, Ogg/Vorbis, or Ogg Opus input.
    pub input: PathBuf,
    /// Model exported by tools/export_beat_this_onnx.py.
    #[arg(long)]
    pub model: PathBuf,
    /// CPU inference threads (defaults to available parallelism, capped at eight).
    #[arg(long)]
    pub threads: Option<NonZeroUsize>,
    /// Write framewise logits as JSON.
    #[arg(long)]
    pub logits: bool,
    /// Comma-separated candidate numbers of beats per bar.
    #[arg(long, value_delimiter = ',', default_values_t = BeatDbnOptions::default().beats_per_bar)]
    pub beats_per_bar: Vec<usize>,
    /// Minimum tempo in BPM.
    #[arg(long, default_value_t = BeatDbnOptions::default().min_bpm)]
    pub min_bpm: f64,
    /// Maximum tempo in BPM.
    #[arg(long, default_value_t = BeatDbnOptions::default().max_bpm)]
    pub max_bpm: f64,
    /// Number of tempo hypotheses before using a logarithmic grid.
    #[arg(long, default_value_t = BeatDbnOptions::default().num_tempi)]
    pub num_tempi: usize,
    /// Penalty for changing tempo between beats.
    #[arg(long, default_value_t = BeatDbnOptions::default().transition_lambda)]
    pub transition_lambda: f64,
    /// Reciprocal of the fraction of a beat interval used to observe its peak.
    #[arg(long, default_value_t = BeatDbnOptions::default().observation_lambda)]
    pub observation_lambda: usize,
    /// Activation threshold for trimming leading and trailing frames (0 keeps all frames).
    #[arg(long, default_value_t = BeatDbnOptions::default().threshold)]
    pub threshold: f64,
    /// Snap decoded beats to activation peaks within their predicted beat regions.
    #[arg(long)]
    pub correct: bool,
}
