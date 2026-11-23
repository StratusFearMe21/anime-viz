//! JSON payloads for the Oscili web API.

use serde::{Deserialize, Serialize};

/// JSON request body for `POST /songs/youtube`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRequest {
    pub url: String,
}

/// Metadata stored alongside a song and returned in its listing entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongMetadata {
    pub title: String,
    pub channel: Option<String>,
    /// Thumbnail path relative to the server origin, when available.
    pub thumbnail_url: Option<String>,
}

/// One entry in the JSON array returned by `GET /songs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongListEntry {
    #[serde(flatten)]
    pub metadata: SongMetadata,
    /// Audio download path relative to the server origin. The catalog retains
    /// the `opus_url` field name for all supported formats.
    pub opus_url: String,
    /// MIDI download path relative to the server origin.
    pub midi_url: String,
}

/// Payload of the terminal `complete` SSE event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportComplete {
    /// Opus download path relative to the server origin.
    pub opus_url: String,
    /// MIDI download path relative to the server origin.
    pub midi_url: String,
}

/// Payload of a `progress` SSE event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum ImportProgress {
    Download {
        percent: Option<f32>,
    },
    Postprocess,
    Process {
        task_id: usize,
        task: String,
        completed: usize,
        /// `None` for tasks with indeterminate length.
        total: Option<usize>,
        status: ProcessStatus,
    },
}

/// State of a processing task within a YouTube import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessStatus {
    Started,
    Running,
    Finished,
}

/// Payload of the terminal `error` SSE event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportError {
    pub error: ErrorReport,
}

/// JSON body of an HTTP route error and the report nested in an `ImportError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReport {
    /// Error messages in order from outermost context to root cause.
    pub chain: Vec<String>,
    pub spantrace: Vec<SpanFrame>,
}

/// One frame in a captured tracing span trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanFrame {
    pub module_path: Option<String>,
    pub name: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub fields: String,
}
