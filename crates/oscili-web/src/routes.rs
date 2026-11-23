use std::{convert::Infallible, io::ErrorKind, path::Path};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response, Sse, sse::KeepAlive},
    routing::{get, post},
};
use color_eyre::eyre::{ContextCompat, Report, WrapErr, eyre};
use futures_util::stream::poll_fn;
use oscili_web_schema::{ImportComplete, ImportError, ImportRequest, SongListEntry};
use percent_encoding::percent_decode_str;
use tokio::{fs, sync::mpsc, task::spawn_blocking};
use tower::Layer;
use tower_http::services::{ServeDir, ServeFile};
use tracing::instrument;

use crate::{
    ApiState,
    error::{EyreError, WithStatusCode, error_report},
    youtube::{self, SONGS_DIR, event, song_file_url},
};

const AUDIO_FORMATS: [(&str, &str); 6] = [
    ("opus", "audio/ogg"),
    ("flac", "audio/flac"),
    ("wav", "audio/wav"),
    ("mp3", "audio/mpeg"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
];

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route("/songs", get(list_songs))
        .route("/songs/youtube", post(import_youtube))
        .route("/songs/{song}/{file}", get(song_file))
        .fallback_service(
            middleware::from_fn(cache_web_assets).layer(
                ServeDir::new("dist/web")
                    .precompressed_gzip()
                    .precompressed_br(),
            ),
        )
}

async fn cache_web_assets(request: Request, next: Next) -> Response {
    let path = percent_decode_str(request.uri().path()).decode_utf8_lossy();
    let filename = path.rsplit('/').next().unwrap_or_default();
    let filename = filename.strip_suffix(".gz").unwrap_or(filename);
    let filename = filename.strip_suffix(".br").unwrap_or(filename);
    let cacheable_extension = Path::new(filename)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("js") || extension.eq_ignore_ascii_case("wasm")
        });

    let mut response = next.run(request).await;
    if cacheable_extension
        && (response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED)
    {
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    response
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

    while let Some(entry) = entries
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
        if !has_song_file(&directory, basename, "json").await?
            || !has_song_file(&directory, basename, "mid").await?
        {
            continue;
        }
        let Some(audio_extension) = find_audio_extension(&directory, basename).await? else {
            continue;
        };

        let path = directory.join(format!("{basename}.json"));
        let bytes = match fs::read(&path).await {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => result.wrap_err_with(|| format!("Read song metadata {}", path.display()))?,
        };
        let metadata = serde_json::from_slice(&bytes)
            .wrap_err_with(|| format!("Parse song metadata {}", path.display()))?;
        songs.push(SongListEntry {
            metadata,
            opus_url: song_file_url(basename, &audio_extension),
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

async fn has_song_file(directory: &Path, basename: &str, extension: &str) -> Result<bool, Report> {
    let path = directory.join(format!("{basename}.{extension}"));
    match fs::symlink_metadata(&path).await {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).wrap_err_with(|| format!("Read song file metadata for {}", path.display()))
        }
    }
}

fn audio_format(extension: &str) -> Option<(usize, &'static str)> {
    AUDIO_FORMATS
        .iter()
        .enumerate()
        .find(|(_, (suffix, _))| extension.eq_ignore_ascii_case(suffix))
        .map(|(priority, (_, mime))| (priority, *mime))
}

async fn find_audio_extension(directory: &Path, basename: &str) -> Result<Option<String>, Report> {
    let read_error = || format!("Read song directory {}", directory.display());
    let mut entries = fs::read_dir(directory).await.wrap_err_with(read_error)?;
    let mut selected: Option<(usize, String)> = None;

    while let Some(entry) = entries.next_entry().await.wrap_err_with(read_error)? {
        let filename = entry.file_name();
        let Some(extension) = filename
            .to_str()
            .and_then(|name| song_extension(name, basename))
        else {
            continue;
        };
        let Some((priority, _)) = audio_format(extension) else {
            continue;
        };
        if selected.as_ref().is_some_and(|(rank, suffix)| {
            (priority, extension != AUDIO_FORMATS[priority].0, extension)
                >= (*rank, suffix != AUDIO_FORMATS[*rank].0, suffix.as_str())
        }) {
            continue;
        }
        if entry
            .file_type()
            .await
            .wrap_err_with(|| format!("Read song file metadata for {}", entry.path().display()))?
            .is_file()
        {
            selected = Some((priority, extension.to_owned()));
        }
    }
    Ok(selected.map(|(_, extension)| extension))
}

fn song_extension<'a>(filename: &'a str, basename: &str) -> Option<&'a str> {
    filename.strip_prefix(basename)?.strip_prefix('.')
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
    let invalid_name =
        || eyre!("Expected a supported audio, MIDI, or JPEG filename for {song:?}, got {file:?}");
    let extension = song_extension(&file, &song)
        .ok_or_else(invalid_name)
        .with_status_code(not_found)?;
    let mime = match extension {
        "mid" => "audio/midi",
        "jpg" => "image/jpeg",
        _ => audio_format(extension)
            .map(|(_, mime)| mime)
            .ok_or_else(invalid_name)
            .with_status_code(not_found)?,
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

    for extension in std::iter::once("mid").chain((extension != "mid").then_some(extension)) {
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

    if matches!(extension, "mid" | "jpg")
        && find_audio_extension(&directory, &song)
            .await
            .with_status_code(not_found)?
            .is_none()
    {
        return Err(eyre!("Expected a supported audio companion for {song:?}"))
            .with_status_code(not_found);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_includes_every_audio_format_without_artwork() -> Result<(), Report> {
        let root = tempfile::tempdir()?;
        for (basename, extensions) in [
            ("FLAC", &["FLAC", "mid"][..]),
            ("MP3", &["mp3", "mid"]),
            ("Ogg", &["ogg", "mid"]),
            ("Oga", &["oga", "mid"]),
            ("Opus", &["opus", "flac", "mid"]),
            ("WAV", &["wav", "mid"]),
            ("No MIDI", &["flac"]),
            ("Unsupported", &["aac", "mid"]),
        ] {
            let directory = root.path().join(basename);
            fs::create_dir(&directory).await?;
            let metadata = serde_json::json!({"title": basename, "thumbnail_url": null});
            fs::write(
                directory.join(format!("{basename}.json")),
                metadata.to_string(),
            )
            .await?;
            for extension in extensions {
                fs::write(directory.join(format!("{basename}.{extension}")), []).await?;
            }
        }

        let songs = read_songs(root.path()).await?;
        let expected = [
            ("FLAC", "FLAC"),
            ("MP3", "mp3"),
            ("Oga", "oga"),
            ("Ogg", "ogg"),
            ("Opus", "opus"),
            ("WAV", "wav"),
        ];
        assert_eq!(songs.len(), expected.len());
        for (song, (basename, extension)) in songs.iter().zip(expected) {
            assert_eq!(song.metadata.title, basename);
            assert_eq!(song.metadata.thumbnail_url, None);
            assert_eq!(song.opus_url, song_file_url(basename, extension));
            assert_eq!(song.midi_url, song_file_url(basename, "mid"));
        }
        Ok(())
    }
}
