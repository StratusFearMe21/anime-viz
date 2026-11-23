use std::{collections::BTreeMap, sync::Mutex};

use bevy_egui::egui;
use oscili_web_schema::{ImportProgress, ProcessStatus, SongListEntry};

use super::*;

mod api;
mod library;

pub(super) use library::SongLibrary;

type SongSelection = Result<LoadedSong<AudioSource>, String>;

enum LoadProgress {
    Loading,
    StartingImport,
    Download(Option<f32>),
    Postprocess,
    Process(BTreeMap<usize, ProcessingTask>),
}

struct ProcessingTask {
    name: String,
    completed: usize,
    total: Option<usize>,
}

impl LoadProgress {
    fn update(&mut self, progress: ImportProgress) {
        match progress {
            ImportProgress::Download { percent } => *self = Self::Download(percent),
            ImportProgress::Postprocess => *self = Self::Postprocess,
            ImportProgress::Process {
                task_id,
                task,
                completed,
                total,
                status,
            } => {
                if !matches!(self, Self::Process(_)) {
                    *self = Self::Process(BTreeMap::new());
                }
                let Self::Process(tasks) = self else {
                    unreachable!()
                };
                if status == ProcessStatus::Finished {
                    tasks.remove(&task_id);
                } else {
                    tasks.insert(
                        task_id,
                        ProcessingTask {
                            name: task,
                            completed,
                            total,
                        },
                    );
                }
            }
        }
    }

    fn show(&self, ui: &mut egui::Ui) {
        match self {
            Self::Loading => show_spinner(ui, "Loading audio and MIDI…"),
            Self::StartingImport => show_spinner(ui, "Starting YouTube import…"),
            Self::Download(None) => show_spinner(ui, "Downloading from YouTube…"),
            Self::Download(Some(percent)) => {
                ui.label("Downloading from YouTube…");
                ui.add(egui::ProgressBar::new(percent / 100.0).show_percentage());
            }
            Self::Postprocess => show_spinner(ui, "Preparing Opus audio…"),
            Self::Process(tasks) => {
                if tasks.is_empty() {
                    show_spinner(ui, "Processing song…");
                }
                for task in tasks.values() {
                    if let Some(total) = task.total.filter(|total| *total > 0) {
                        ui.label(&task.name);
                        let fraction = task.completed as f32 / total as f32;
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .text(format!("{} / {total}", task.completed)),
                        );
                    } else {
                        show_spinner(ui, &task.name);
                    }
                }
            }
        }
    }
}

fn show_spinner(ui: &mut egui::Ui, label: &str) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(label);
    });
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
        let Some(selection) = player.library.take_ready() else {
            return Ok(None);
        };
        let LoadedSong {
            path,
            sample,
            midi,
            duration_seconds,
        } = selection?;
        Ok(Some(LoadedSong {
            path,
            sample: self.samples.add(sample),
            midi,
            duration_seconds,
        }))
    }
}
