use std::collections::HashMap;

use super::*;

#[derive(Default)]
pub(in crate::player) struct SongLibrary {
    open: bool,
    catalog: Option<Task<Result<Vec<SongListEntry>, String>>>,
    songs: Vec<SongListEntry>,
    thumbnails: HashMap<String, Thumbnail>,
    import_url: Option<String>,
    load: Option<SongLoad>,
    error: Option<String>,
}

enum Thumbnail {
    Loading(Task<Result<egui::ColorImage, String>>),
    Ready(egui::TextureHandle),
    Unavailable,
}

struct SongLoad {
    task: Task<SongSelection>,
    progress: Arc<Mutex<LoadProgress>>,
    is_import: bool,
}

impl SongLibrary {
    pub(in crate::player) fn open(&mut self) {
        if self.open {
            return;
        }
        self.open = true;
        if self.load.is_none() {
            self.catalog = Some(IoTaskPool::get().spawn_local(api::list_songs()));
            self.songs.clear();
            self.thumbnails.clear();
            self.import_url = None;
            self.error = None;
        }
    }

    pub(in crate::player) fn is_loading(&self) -> bool {
        self.load.is_some()
    }

    fn can_close(&self) -> bool {
        self.load.as_ref().is_none_or(|load| !load.is_import)
    }

    pub(super) fn take_ready(&mut self) -> Option<SongSelection> {
        let result = block_on(poll_once(&mut self.load.as_mut()?.task))?;
        self.load = None;
        match result {
            Ok(song) => {
                self.open = false;
                self.songs.clear();
                self.thumbnails.clear();
                Some(Ok(song))
            }
            Err(error) if self.open => {
                self.error = Some(error);
                None
            }
            Err(error) => Some(Err(error)),
        }
    }

    pub(in crate::player) fn show(&mut self, context: &egui::Context) {
        if !self.open {
            return;
        }
        if let Some(result) = self
            .catalog
            .as_mut()
            .and_then(|task| block_on(poll_once(task)))
        {
            self.catalog = None;
            match result {
                Ok(songs) => self.songs = songs,
                Err(error) => {
                    self.error = Some(format!("Could not load the song library. {error}"))
                }
            }
        }

        let modal = egui::Modal::new(egui::Id::new("song_library")).show(context, |ui| {
            ui.set_width((context.content_rect().width() - 32.0).clamp(120.0, 460.0));
            ui.horizontal(|ui| {
                ui.heading("Songs");
                if self.can_close() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(if self.is_loading() { "Hide" } else { "Close" })
                            .clicked()
                        {
                            ui.close();
                        }
                    });
                }
            });
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(load) = &self.load {
                egui::ScrollArea::vertical()
                    .id_salt("import_progress")
                    .max_height((context.content_rect().height() * 0.3).clamp(48.0, 180.0))
                    .show(ui, |ui| load.progress.lock().unwrap().show(ui));
            }
            if self.catalog.is_some() {
                show_spinner(ui, "Loading songs…");
            } else if self.songs.is_empty() && self.error.is_none() {
                ui.label("No songs yet.");
            }
            ui.add_enabled_ui(!self.is_loading(), |ui| self.show_list(ui));
            ui.separator();
            ui.add_enabled_ui(self.catalog.is_none() && !self.is_loading(), |ui| {
                self.show_import_prompt(ui);
            });
        });
        if self.can_close() && modal.should_close() {
            self.open = false;
        }
    }

    fn show_list(&mut self, ui: &mut egui::Ui) {
        if self.songs.is_empty() {
            return;
        }
        let selected = egui::ScrollArea::vertical()
            .id_salt("song_list")
            .max_height((ui.ctx().content_rect().height() * 0.46).clamp(56.0, 350.0))
            .auto_shrink([false, true])
            .show_rows(ui, 52.0, self.songs.len(), |ui, rows| {
                let mut selected = None;
                for index in rows {
                    let song = &self.songs[index];
                    let image = song
                        .metadata
                        .thumbnail_url
                        .as_deref()
                        .and_then(|url| thumbnail(ui.ctx(), &mut self.thumbnails, url));
                    if song_button(ui, song, image).clicked() {
                        selected = Some(index);
                    }
                }
                selected
            })
            .inner;
        if let Some(index) = selected {
            self.load_song(self.songs[index].clone());
        }
    }

    fn show_import_prompt(&mut self, ui: &mut egui::Ui) {
        let add_clicked = ui.button("Add Song").clicked();
        if add_clicked {
            self.import_url.get_or_insert_with(String::new);
        }
        let Some(url) = &mut self.import_url else {
            return;
        };
        ui.label("YouTube link");
        let input = ui.add(egui::TextEdit::singleline(url).desired_width(ui.available_width()));
        if add_clicked {
            input.request_focus();
        }
        let link = url.trim();
        let enter = input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let (submit, cancel) = ui
            .horizontal(|ui| {
                (
                    ui.add_enabled(!link.is_empty(), egui::Button::new("Import"))
                        .clicked(),
                    ui.button("Cancel").clicked(),
                )
            })
            .inner;
        if (submit || enter) && !link.is_empty() {
            let link = link.to_owned();
            self.import_song(link);
        } else if cancel {
            self.import_url = None;
        }
    }

    fn load_song(&mut self, song: SongListEntry) {
        self.error = None;
        self.import_url = None;
        self.load = Some(SongLoad {
            is_import: false,
            progress: Arc::new(Mutex::new(LoadProgress::Loading)),
            task: IoTaskPool::get().spawn_local(async move {
                api::load_song(song.metadata.title, &song.opus_url, &song.midi_url)
                    .await
                    .map_err(|error| format!("Could not play the song. {error}"))
            }),
        });
    }

    fn import_song(&mut self, url: String) {
        self.error = None;
        self.import_url = None;
        let progress = Arc::new(Mutex::new(LoadProgress::StartingImport));
        let updates = Arc::clone(&progress);
        self.load = Some(SongLoad {
            is_import: true,
            progress,
            task: IoTaskPool::get().spawn_local(async move {
                let song =
                    api::import_song(url, |progress| updates.lock().unwrap().update(progress))
                        .await
                        .map_err(|error| format!("YouTube import failed. {error}"))?;
                *updates.lock().unwrap() = LoadProgress::Loading;
                let filename = api::media_name(&song.opus_url);
                let title = filename
                    .strip_suffix(".opus")
                    .unwrap_or(&filename)
                    .to_owned();
                api::load_song(title, &song.opus_url, &song.midi_url)
                    .await
                    .map_err(|error| format!("Could not play the imported song. {error}"))
            }),
        });
    }
}

fn song_button(
    ui: &mut egui::Ui,
    song: &SongListEntry,
    image: Option<egui::load::SizedTexture>,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.0), egui::Sense::click());
    let visuals = ui.style().interact(&response);
    ui.painter().rect(
        rect,
        visuals.corner_radius,
        visuals.bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );

    let artwork = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 42.0, rect.center().y),
        egui::vec2(72.0, 40.0),
    );
    ui.painter()
        .rect_filled(artwork, 3, ui.visuals().extreme_bg_color);
    if let Some(image) = image {
        let scale = (artwork.width() / image.size.x).min(artwork.height() / image.size.y);
        egui::Image::new(image).paint_at(
            ui,
            egui::Rect::from_center_size(artwork.center(), image.size * scale),
        );
    }

    let title = song.metadata.title.replace('\n', " ");
    let channel = song
        .metadata
        .channel
        .as_ref()
        .map(|channel| channel.replace('\n', " "));
    let text_start = rect.center().y - if channel.is_some() { 16.0 } else { 8.0 };
    let text_rect = egui::Rect::from_min_max(
        egui::pos2(artwork.right() + 8.0, text_start),
        rect.right_bottom() - egui::vec2(6.0, 0.0),
    );
    let mut text = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    text.style_mut().interaction.selectable_labels = false;
    text.spacing_mut().item_spacing.y = 1.0;
    text.add(egui::Label::new(egui::RichText::new(&title).strong()).truncate());
    if let Some(channel) = &channel {
        text.add(egui::Label::new(egui::RichText::new(channel).small()).truncate());
    }

    let label = channel.map_or_else(|| title.clone(), |channel| format!("{title}\n{channel}"));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label)
    });
    response.on_hover_text(label)
}

fn thumbnail(
    context: &egui::Context,
    thumbnails: &mut HashMap<String, Thumbnail>,
    url: &str,
) -> Option<egui::load::SizedTexture> {
    let thumbnail = thumbnails.entry(url.to_owned()).or_insert_with(|| {
        let url = url.to_owned();
        Thumbnail::Loading(IoTaskPool::get().spawn_local(async move { api::thumbnail(&url).await }))
    });
    if let Thumbnail::Loading(task) = thumbnail
        && let Some(result) = block_on(poll_once(task))
    {
        *thumbnail = match result {
            Ok(image) => {
                Thumbnail::Ready(context.load_texture(url, image, egui::TextureOptions::LINEAR))
            }
            Err(_) => Thumbnail::Unavailable,
        };
    }
    match thumbnail {
        Thumbnail::Ready(texture) => Some(egui::load::SizedTexture::from_handle(texture)),
        _ => None,
    }
}
