use std::{
    cell::Cell,
    fs,
    io::{BufRead, BufReader, ErrorKind},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

use axum::response::sse::Event;
use color_eyre::eyre::{OptionExt, Report, Result, WrapErr, ensure};
use image::{ImageReader, imageops::FilterType};
use oscili_process::{ProgressReporter, ProgressTask, cli::ProcessArgs, process_song};
use oscili_web_schema::{ImportProgress, ProcessStatus, SongMetadata};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::Sender;
use url::Url;

pub(super) const SONGS_DIR: &str = "songs";
const THUMBNAIL_MAX_EDGE: u32 = 320;

#[derive(Deserialize)]
struct DownloadOutput {
    filepath: PathBuf,
    title: String,
    channel: Option<String>,
    #[serde(default, rename = "thumbnails.:.filepath")]
    thumbnails: Vec<PathBuf>,
}

pub(super) fn video_id(input: &str) -> Option<String> {
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let id = match url.host_str()? {
        "youtu.be" | "www.youtu.be" => url.path().strip_prefix('/')?.to_owned(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            match url.path() {
                "/watch" => url
                    .query_pairs()
                    .find(|(name, _)| name == "v")?
                    .1
                    .into_owned(),
                path => {
                    let (kind, id) = path.strip_prefix('/')?.split_once('/')?;
                    if !matches!(kind, "shorts" | "live" | "embed") {
                        return None;
                    }
                    id.to_owned()
                }
            }
        }
        _ => return None,
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(id)
}

pub(super) fn is_basename(name: &str) -> bool {
    !name.contains(['/', '\\', '\0'])
        && matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
}

pub(super) fn song_file_url(basename: &str, extension: &str) -> String {
    let name = utf8_percent_encode(basename, NON_ALPHANUMERIC);
    format!("/songs/{name}/{name}.{extension}")
}

pub(super) fn import(
    video_id: &str,
    models_dir: PathBuf,
    events: &Sender<Event>,
) -> Result<String, (&'static str, Report)> {
    let (basename, file) =
        download(video_id, events).map_err(|error| ("YouTube download failed", error))?;

    let progress = SseProgress {
        events,
        next_task_id: Cell::new(0),
    };
    process_song(
        ProcessArgs {
            file,
            models_dir,
            threads: None,
            cleanup_stems: true,
        },
        &progress,
    )
    .map_err(|error| ("Song processing failed", error))?;

    Ok(basename)
}

fn download(video_id: &str, events: &Sender<Event>) -> Result<(String, PathBuf)> {
    let songs = Path::new(SONGS_DIR);
    fs::create_dir_all(songs)?;
    let staging = tempfile::Builder::new()
        .prefix(".youtube-")
        .tempdir_in(songs)?;
    let staging_path = staging.path().canonicalize()?;
    let url = format!("https://www.youtube.com/watch?v={video_id}");
    let _ = events.blocking_send(event(
        "progress",
        ImportProgress::Download { percent: None },
    ));
    let mut child = Command::new("yt-dlp")
        .current_dir(&staging_path)
        .args([
            "--ignore-config",
            "--no-playlist",
            "-f",
            "ba",
            "-x",
            "--audio-format",
            "opus",
            "--write-thumbnail",
            // Leave room for the suffixes added to the pipeline's cache filenames.
            "-o",
            "%(title).42s [%(id)s].%(ext)s",
            "--no-simulate",
            "--no-quiet",
            "--encoding",
            "utf-8",
            "--progress",
            "--newline",
            "--progress-delta",
            "0.2",
            "--progress-template",
            "download:download %(progress._percent_str)s",
            "--progress-template",
            "postprocess:postprocess",
            "--print",
            "after_move:files %(.{filepath,title,channel,thumbnails.:.filepath})j",
            "--",
            &url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .wrap_err("start yt-dlp")?;
    let stdout = child.stdout.take().expect("yt-dlp stdout piped");
    let output = read_download_output(BufReader::new(stdout), events);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().wrap_err("wait for yt-dlp")?;
    let output = output?;
    ensure!(status.success(), "yt-dlp exited with {status}");

    let output = output.ok_or_eyre("yt-dlp did not report its downloaded files")?;
    let source = staged_file(&staging_path, &output.filepath)?;
    ensure!(
        source.extension().is_some_and(|ext| ext == "opus"),
        "expected an Opus file"
    );
    let basename = source
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| is_basename(name))
        .ok_or_eyre("invalid Opus basename")?;
    let small_thumbnail = if let Some(thumbnail) = output.thumbnails.first() {
        let thumbnail = staged_file(&staging_path, thumbnail)?;
        let small_thumbnail = staging_path.join("small-thumbnail.jpg");
        resize_thumbnail(&thumbnail, &small_thumbnail)?;
        Some(small_thumbnail)
    } else {
        None
    };
    let directory = songs.join(basename);
    fs::create_dir_all(&directory)?;
    ensure!(
        directory.symlink_metadata()?.is_dir(),
        "invalid song directory"
    );
    let opus = directory.join(format!("{basename}.opus"));
    // Preserve the song and its caches when another import already published this file.
    match fs::hard_link(&source, &opus) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            ensure!(opus.symlink_metadata()?.is_file(), "invalid existing song");
        }
        Err(error) => return Err(error).wrap_err("publish downloaded Opus"),
    }
    let thumbnail_path = opus.with_extension("jpg");
    if let Some(thumbnail) = small_thumbnail {
        fs::rename(thumbnail, &thumbnail_path).wrap_err("publish song thumbnail")?;
    }
    let metadata = SongMetadata {
        title: output.title,
        channel: output.channel,
        thumbnail_url: thumbnail_path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
            .then(|| song_file_url(basename, "jpg")),
    };
    let staged_metadata = staging_path.join("song-metadata.json");
    fs::write(&staged_metadata, serde_json::to_vec_pretty(&metadata)?)
        .wrap_err("write song metadata")?;
    fs::rename(staged_metadata, opus.with_extension("json")).wrap_err("publish song metadata")?;
    Ok((basename.to_owned(), opus))
}

fn staged_file(staging: &Path, path: &Path) -> Result<PathBuf> {
    let path = staging.join(path);
    let metadata = path
        .symlink_metadata()
        .wrap_err_with(|| format!("read downloaded file metadata for {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "expected a regular file at {}",
        path.display()
    );
    let path = path.canonicalize()?;
    ensure!(
        path.parent() == Some(staging),
        "unexpected yt-dlp output path"
    );
    Ok(path)
}

fn resize_thumbnail(source: &Path, destination: &Path) -> Result<()> {
    let image = ImageReader::open(source)
        .wrap_err("open downloaded thumbnail")?
        .with_guessed_format()
        .wrap_err("detect downloaded thumbnail format")?
        .decode()
        .wrap_err("decode downloaded thumbnail")?;
    let width = image.width().min(THUMBNAIL_MAX_EDGE);
    let height = image.height().min(THUMBNAIL_MAX_EDGE);
    image
        .resize(width, height, FilterType::Lanczos3)
        .into_rgb8()
        .save(destination)
        .wrap_err("write resized thumbnail")
}

fn read_download_output(
    output: impl BufRead,
    events: &Sender<Event>,
) -> Result<Option<DownloadOutput>> {
    let mut files = None;
    let mut postprocessing = false;
    for line in output.lines() {
        let line = line.wrap_err("read yt-dlp output")?;
        if let Some(percent) = line.strip_prefix("download ") {
            let percent = percent
                .trim()
                .strip_suffix('%')
                .and_then(|value| value.parse().ok());
            let _ = events.try_send(event("progress", ImportProgress::Download { percent }));
        } else if line == "postprocess" && !postprocessing {
            postprocessing = true;
            let _ = events.blocking_send(event("progress", ImportProgress::Postprocess));
        } else if let Some(details) = line.strip_prefix("files ") {
            files = Some(serde_json::from_str(details).wrap_err("parse yt-dlp download details")?);
        }
    }
    Ok(files)
}

pub(super) fn event(name: &str, data: impl Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(data)
        .expect("SSE data is serializable")
}

struct SseProgress<'a> {
    events: &'a Sender<Event>,
    next_task_id: Cell<usize>,
}

impl ProgressReporter for SseProgress<'_> {
    fn start(&self, description: &str, length: Option<usize>) -> Box<dyn ProgressTask + '_> {
        let task_id = self.next_task_id.get();
        self.next_task_id.set(task_id + 1);
        let task = SseTask {
            events: self.events,
            task_id,
            description: description.to_owned(),
            completed: Cell::new(0),
            total: length,
        };
        let _ = self
            .events
            .blocking_send(task.update(ProcessStatus::Started));
        Box::new(task)
    }
}

struct SseTask<'a> {
    events: &'a Sender<Event>,
    task_id: usize,
    description: String,
    completed: Cell<usize>,
    total: Option<usize>,
}

impl SseTask<'_> {
    fn update(&self, status: ProcessStatus) -> Event {
        event(
            "progress",
            ImportProgress::Process {
                task_id: self.task_id,
                task: self.description.clone(),
                completed: self.completed.get(),
                total: self.total,
                status,
            },
        )
    }
}

impl ProgressTask for SseTask<'_> {
    fn inc(&self, amount: usize) {
        self.completed.set(self.completed.get() + amount);
        let _ = self.events.try_send(self.update(ProcessStatus::Running));
    }

    fn finish(self: Box<Self>) {
        let _ = self
            .events
            .blocking_send(self.update(ProcessStatus::Finished));
    }
}
