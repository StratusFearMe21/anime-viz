use std::{convert::Infallible, io::ErrorKind, path::Path};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response, Sse, sse::KeepAlive},
    routing::{get, post},
};
use color_eyre::eyre::{ContextCompat, Report, WrapErr, eyre};
use futures_util::stream::poll_fn;
use oscili_web_schema::{ImportComplete, ImportError, ImportRequest, SongListEntry};
use tokio::{fs, sync::mpsc, task::spawn_blocking};
use tower_http::services::ServeFile;
use tracing::instrument;

use crate::{
    ApiState,
    error::{EyreError, WithStatusCode, error_report},
    youtube::{self, SONGS_DIR, event, song_file_url},
};

const SONG_EXTENSIONS: [&str; 2] = ["opus", "mid"];

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/songs", get(list_songs))
        .route("/songs/youtube", post(import_youtube))
        .route("/songs/{song}/{file}", get(song_file))
}

#[instrument]
async fn list_songs() -> Result<Json<Vec<SongListEntry>>, EyreError> {
    let songs = read_songs(Path::new(SONGS_DIR))
        .await
        .with_status_code(StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(songs))
}

async fn read_songs(root: &Path) -> Result<Vec<SongListEntry>, Report> {
    let mut entries = match fs::read_dir(root).await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.wrap_err_with(|| format!("Read songs directory {}", root.display()))?,
    };
    let mut songs = Vec::new();

    'entries: while let Some(entry) = entries
        .next_entry()
        .await
        .wrap_err_with(|| format!("Read entry in songs directory {}", root.display()))?
    {
        let name = entry.file_name();
        let Some(basename) = name.to_str().filter(|name| youtube::is_basename(name)) else {
            continue;
        };
        let directory = entry.path();
        if !entry
            .file_type()
            .await
            .wrap_err_with(|| format!("Read file type for {}", directory.display()))?
            .is_dir()
        {
            continue;
        }

        // Metadata can be published before the MIDI companion is ready.
        for extension in ["json"].into_iter().chain(SONG_EXTENSIONS) {
            let path = directory.join(format!("{basename}.{extension}"));
            match fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => continue 'entries,
                Err(error) if error.kind() == ErrorKind::NotFound => continue 'entries,
                Err(error) => {
                    return Err(error).wrap_err_with(|| {
                        format!("Read song file metadata for {}", path.display())
                    });
                }
            }
        }

        let path = directory.join(format!("{basename}.json"));
        let bytes = match fs::read(&path).await {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => result.wrap_err_with(|| format!("Read song metadata {}", path.display()))?,
        };
        let metadata = serde_json::from_slice(&bytes)
            .wrap_err_with(|| format!("Parse song metadata {}", path.display()))?;
        songs.push(SongListEntry {
            metadata,
            opus_url: song_file_url(basename, "opus"),
            midi_url: song_file_url(basename, "mid"),
        });
    }

    songs.sort_unstable_by(|a, b| {
        a.metadata
            .title
            .cmp(&b.metadata.title)
            .then_with(|| a.opus_url.cmp(&b.opus_url))
    });
    Ok(songs)
}

#[instrument(skip(state))]
async fn import_youtube(
    State(state): State<ApiState>,
    Json(request): Json<ImportRequest>,
) -> Result<impl IntoResponse, EyreError> {
    let video_id = youtube::video_id(&request.url)
        .wrap_err("Expected a YouTube video URL")
        .with_status_code(StatusCode::BAD_REQUEST)?;
    let (events, mut stream) = mpsc::channel(32);

    tokio::spawn(async move {
        let updates = events.clone();
        let result =
            spawn_blocking(move || youtube::import(&video_id, state.models_dir, &updates)).await;
        let report = match result {
            Ok(Ok(basename)) => {
                let complete = ImportComplete {
                    opus_url: song_file_url(&basename, "opus"),
                    midi_url: song_file_url(&basename, "mid"),
                };
                let _ = events.send(event("complete", complete)).await;
                return;
            }
            Ok(Err((message, error))) => {
                tracing::error!(?error, "{message}");
                error
            }
            Err(error) => {
                tracing::error!(%error, "YouTube import worker stopped");
                eyre!("YouTube import worker stopped")
            }
        };
        let error = ImportError {
            error: error_report(&report),
        };
        let _ = events.send(event("error", error)).await;
    });

    let stream = poll_fn(move |cx| {
        stream
            .poll_recv(cx)
            .map(|item| item.map(Ok::<_, Infallible>))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new()))
}

#[instrument(skip(request))]
async fn song_file(
    RoutePath((song, file)): RoutePath<(String, String)>,
    request: Request,
) -> Result<Response, EyreError> {
    let not_found = StatusCode::NOT_FOUND;
    if !youtube::is_basename(&song) {
        return Err(eyre!("Invalid song basename {song:?}")).with_status_code(not_found);
    }
    let (mime, required_extensions): (&str, &[&str]) = match file.strip_prefix(&song) {
        Some(".opus") => ("audio/ogg", &SONG_EXTENSIONS),
        Some(".mid") => ("audio/midi", &SONG_EXTENSIONS),
        Some(".jpg") => ("image/jpeg", &["opus", "mid", "jpg"]),
        _ => {
            return Err(eyre!(
                "Expected an Opus, MIDI, or JPEG filename for {song:?}, got {file:?}"
            ))
            .with_status_code(not_found);
        }
    };
    let directory = Path::new(SONGS_DIR).join(&song);
    let metadata = fs::symlink_metadata(&directory)
        .await
        .wrap_err_with(|| format!("Read song directory metadata for {}", directory.display()))
        .with_status_code(not_found)?;
    if !metadata.is_dir() {
        return Err(eyre!(
            "Expected a song directory at {}",
            directory.display()
        ))
        .with_status_code(not_found);
    }

    for extension in required_extensions {
        let path = directory.join(format!("{song}.{extension}"));
        let metadata = fs::symlink_metadata(&path)
            .await
            .wrap_err_with(|| format!("Read song file metadata for {}", path.display()))
            .with_status_code(not_found)?;
        if !metadata.is_file() {
            return Err(eyre!("Expected a regular song file at {}", path.display()))
                .with_status_code(not_found);
        }
    }

    let mime = mime
        .parse()
        .wrap_err("Parse song file content type")
        .with_status_code(StatusCode::INTERNAL_SERVER_ERROR)?;
    let path = directory.join(file);
    let result = ServeFile::new_with_mime(&path, &mime)
        .try_call(request)
        .await;
    let status = if result.as_ref().is_err_and(|error| {
        matches!(
            error.kind(),
            ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::NotADirectory
        )
    }) {
        not_found
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let response = result
        .wrap_err_with(|| format!("Serve song file {}", path.display()))
        .with_status_code(status)?;
    if response.status() == not_found {
        return Err(eyre!("Song file {} is unavailable", path.display()))
            .with_status_code(not_found);
    }
    Ok(response.into_response())
}
