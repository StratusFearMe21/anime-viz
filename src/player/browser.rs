use std::io::Cursor;

use js_sys::Uint8Array;
use rfd::FileHandle;
use wasm_bindgen_futures::JsFuture;

use super::*;

pub(super) type SongSelection = Result<LoadedSong<AudioSource>, String>;

pub(super) fn open_song_dialog() -> Task<Option<SongSelection>> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose a song and its optional matching MIDI file")
        .add_filter(
            "Audio and MIDI",
            &["mp3", "wav", "ogg", "flac", "mid", "midi"],
        )
        .pick_files();
    IoTaskPool::get().spawn_local(async move {
        let files = dialog.await?;
        Some(load_selection(files).await)
    })
}

async fn load_selection(files: Vec<FileHandle>) -> SongSelection {
    let files: Vec<_> = files
        .into_iter()
        .map(|file| (PathBuf::from(file.file_name()), file))
        .collect();
    let mut audio = files.iter().filter(|(path, _)| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "mp3" | "wav" | "ogg" | "flac"
                )
            })
    });
    let Some((path, file)) = audio.next() else {
        return Err("Choose an MP3, WAV, Ogg/Vorbis, or FLAC song.".into());
    };
    if audio.next().is_some() {
        return Err("Choose one song and its optional matching MIDI file.".into());
    }

    let (sample, duration_seconds) = load_audio(file)
        .await
        .map_err(|error| format!("Could not load {}: {error}", song_name(path)))?;
    Ok(LoadedSong {
        path: path.clone(),
        sample,
        duration_seconds,
        midi: load_companion(path, &files).await,
    })
}

async fn read_file(file: &FileHandle) -> Result<Vec<u8>, String> {
    let bytes = JsFuture::from(file.inner().array_buffer())
        .await
        .map_err(|_| format!("Could not read {}", file.file_name()))?;
    Ok(Uint8Array::new(&bytes).to_vec())
}

async fn load_audio(file: &FileHandle) -> Result<(AudioSource, f64), String> {
    let sample = AudioSource {
        bytes: read_file(file).await?.into(),
    };
    // Match Bevy's AudioSource::decoder without unwrapping an invalid file on Wasm.
    let decoder = rodio::Decoder::builder()
        .with_byte_len(sample.bytes.len() as u64)
        .with_data(Cursor::new(sample.clone()))
        .build()
        .map_err(|error| error.to_string())?;
    Ok((sample, decoded_duration(decoder)?))
}

async fn load_companion(path: &Path, files: &[(PathBuf, FileHandle)]) -> PreparedMidiResult {
    for extension in ["mid", "midi", "MID", "MIDI"] {
        let companion = path.with_extension(extension);
        if let Some((_, file)) = files.iter().find(|(name, _)| *name == companion) {
            let bytes = read_file(file).await?;
            let sequence = midi::MidiSequence::parse(&bytes)
                .map_err(|error| format!("{}: {error}", song_name(&companion)))?;
            return Ok(Some(PreparedCompanion {
                path: companion,
                data: Arc::new(MidiPlaybackData::new(sequence)),
            }));
        }
    }
    Ok(None)
}

#[derive(SystemParam)]
pub(super) struct SongLoader<'w> {
    samples: ResMut<'w, Assets<AudioSource>>,
}

impl SongLoader<'_> {
    pub(super) fn take_ready(
        &mut self,
        player: &mut MusicPlayer,
    ) -> Result<Option<LoadedSong>, String> {
        player.poll_selection().transpose().map(|selection| {
            selection.map(
                |LoadedSong {
                     path,
                     sample,
                     midi,
                     duration_seconds,
                 }| LoadedSong {
                    path,
                    sample: self.samples.add(sample),
                    midi,
                    duration_seconds,
                },
            )
        })
    }
}
