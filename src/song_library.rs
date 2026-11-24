use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use bevy::{
    prelude::AssetServer,
    tasks::{IoTaskPool, Task, block_on, poll_once},
};
use bevy_egui::egui;

use crate::{
    midi::COMPANION_EXTENSIONS,
    player::{AUDIO_EXTENSIONS, MusicPlayer},
};

type ScanResult = io::Result<Vec<LibrarySong>>;

#[derive(Default)]
pub(crate) struct SongLibrary {
    scan: Option<Task<ScanResult>>,
    result: Option<ScanResult>,
    search: String,
}

struct LibrarySong {
    path: PathBuf,
    relative: PathBuf,
    title: String,
    search_key: String,
    has_companion: bool,
}

impl SongLibrary {
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        player: &mut MusicPlayer,
        server: &AssetServer,
    ) {
        let width = (ui.ctx().viewport_rect().width() - 40.0).clamp(180.0, 380.0);
        ui.set_width(width);
        let refresh = ui
            .horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search songs")
                        .desired_width(width - 80.0),
                );
                ui.add_enabled(self.scan.is_none(), egui::Button::new("Refresh"))
                    .clicked()
            })
            .inner;
        if refresh || (self.scan.is_none() && self.result.is_none()) {
            self.scan = Some(
                IoTaskPool::get()
                    .spawn(async { scan_library(&std::env::current_dir()?.join("songs")) }),
            );
        }
        if let Some(scan) = &mut self.scan {
            let Some(result) = block_on(poll_once(scan)) else {
                ui.spinner();
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                return;
            };
            self.result = Some(result);
            self.scan = None;
        }

        let songs = match &self.result {
            Some(Ok(songs)) if songs.is_empty() => {
                ui.label("No audio files found in songs/.");
                return;
            }
            Some(Ok(songs)) => songs,
            Some(Err(error)) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Could not read songs/. {error}"),
                );
                return;
            }
            None => return,
        };

        let search = self.search.to_lowercase();
        let mut matches = songs
            .iter()
            .filter(|song| {
                search
                    .split_whitespace()
                    .all(|word| song.search_key.contains(word))
            })
            .peekable();
        if matches.peek().is_none() {
            ui.label("No matching songs.");
            return;
        }

        ui.separator();
        let mut selection = None;
        let list_height = (ui.ctx().viewport_rect().height() - 140.0).clamp(80.0, 360.0);
        egui::ScrollArea::vertical()
            .min_scrolled_height(list_height)
            .max_height(list_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for song in matches {
                    let current = player.current_path() == Some(song.path.as_path());
                    ui.horizontal(|ui| {
                        if ui
                            .small_button("+")
                            .on_hover_text("Add to Up next")
                            .clicked()
                        {
                            player.queue.push_back(song.path.clone());
                        }
                        if ui
                            .add_enabled(
                                !player.is_busy(),
                                egui::Button::selectable(current, &song.title)
                                    .min_size(egui::vec2(ui.available_width(), 25.0))
                                    .truncate(),
                            )
                            .on_hover_text(song.relative.display().to_string())
                            .clicked()
                        {
                            selection = Some(song.path.clone());
                        }
                    });
                }
            });
        if let Some(path) = selection {
            player.load_selected_song(path, server);
            ui.close();
        }
    }
}

fn scan_library(root: &Path) -> ScanResult {
    let mut songs = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            // The library or a subdirectory may disappear while it is being scanned.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() && is_song_audio(&path) {
                let relative = path
                    .strip_prefix(root)
                    .expect("entry inside songs/")
                    .to_path_buf();
                let title = path
                    .file_stem()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                let title = title.into_owned();
                let has_companion = COMPANION_EXTENSIONS
                    .iter()
                    .any(|ext| path.with_extension(ext).is_file());
                songs.push(LibrarySong {
                    title,
                    search_key: relative.to_string_lossy().to_lowercase(),
                    path,
                    relative,
                    has_companion,
                });
            }
        }
    }

    // The built-in processor copies root-level input beside its generated MIDI.
    let processed_copies: HashSet<_> = songs
        .iter()
        .filter(|song| {
            song.has_companion
                && song.relative.components().count() == 2
                && song.path.parent().and_then(Path::file_name) == song.path.file_stem()
        })
        .filter_map(|song| song.path.file_name().map(|name| name.to_os_string()))
        .collect();
    songs.retain(|song| {
        song.has_companion
            || song.relative.components().count() != 1
            || song
                .path
                .file_name()
                .is_none_or(|name| !processed_copies.contains(name))
    });

    let mut counts = HashMap::new();
    for song in &songs {
        *counts.entry(song.title.to_lowercase()).or_insert(0) += 1;
    }
    songs.sort_by_cached_key(|song| (song.title.to_lowercase(), song.relative.clone()));
    for song in &mut songs {
        if counts[&song.title.to_lowercase()] > 1 {
            song.title = song.relative.display().to_string();
        }
    }
    Ok(songs)
}

fn is_song_audio(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    !stem.ends_with(".loudest")
        && !stem.ends_with(")_BS-Roformer-SW")
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                AUDIO_EXTENSIONS
                    .iter()
                    .any(|audio_ext| ext.eq_ignore_ascii_case(audio_ext))
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn discovers_song_pairs_without_showing_processing_artifacts_or_duplicate_inputs() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = TestDirectory(std::env::temp_dir().join(format!("oscili-library-{unique}")));
        assert!(scan_library(&root.0).unwrap().is_empty());
        for file in [
            "Demo.flac",
            "Demo/Demo.flac",
            "Demo/Demo.MIDI",
            "Demo/Demo_(bass)_BS-Roformer-SW.flac",
            "Demo/Demo.loudest.wav",
            "fight-through-the-pain-adcbd1c93211/fight-through-the-pain.flac",
            "fight-through-the-pain-adcbd1c93211/fight-through-the-pain.mid",
            "other/demo.mp3",
            "Loose.WAV",
            ".capybara-pending/Unfinished.flac",
        ] {
            let path = root.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, []).unwrap();
        }

        let songs = scan_library(&root.0).unwrap();
        let tracks: Vec<_> = songs.iter().map(|song| song.relative.as_path()).collect();
        assert_eq!(
            tracks,
            [
                Path::new("Demo/Demo.flac"),
                Path::new("other/demo.mp3"),
                Path::new("fight-through-the-pain-adcbd1c93211/fight-through-the-pain.flac"),
                Path::new("Loose.WAV"),
            ]
        );
        assert!(songs[0].has_companion && songs[2].has_companion);
        assert!(songs[1].title.contains("other"));
        assert_eq!(songs[3].title, "Loose");
    }
}
