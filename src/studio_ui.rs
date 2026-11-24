//! Native song transport, settings and synchronized portrait score previews.
use bevy::{ecs::system::NonSendMarker, prelude::*};
use bevy_egui::{EguiContexts, egui};

use crate::{
    midi_playback::{MidiNoteEntity, MidiPlayback},
    mu_twin::comparison::{Preview, SOURCES, Scores, Studio},
    mu_twin::smart_mix::SmartMix,
    player::MusicPlayer,
    settings::{self, SceneStyle, SettingsUi},
    song_library::SongLibrary,
};

#[derive(Resource)]
pub(crate) struct Sidebar {
    visible: bool,
    windowed: bool,
    other_mode_visible: bool,
}
impl Default for Sidebar {
    fn default() -> Self {
        Self {
            visible: true,
            windowed: true,
            other_mode_visible: false,
        }
    }
}
pub(crate) fn window_mode(In(windowed): In<bool>, mut sidebar: ResMut<Sidebar>) {
    if sidebar.windowed != windowed {
        sidebar.windowed = windowed;
        let sidebar = &mut *sidebar;
        std::mem::swap(&mut sidebar.visible, &mut sidebar.other_mode_visible);
    }
}

fn toggle_shortcut(ctx: &egui::Context, shortcut: &egui::KeyboardShortcut) -> bool {
    ctx.input_mut(|input| {
        let fresh_press = input.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::S,
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        });
        input.consume_shortcut(shortcut) && fresh_press
    })
}

fn preview_name(mode: Preview) -> &'static str {
    match mode {
        Preview::Companion => "Song companion",
        Preview::Smart => "Smart Mix",
        Preview::Compare => "Compare all",
        Preview::Solo(i) => SOURCES[i].0,
    }
}

fn preview_picker(
    ui: &mut egui::Ui,
    studio: &mut Studio,
    settings: &mut SettingsUi,
    scores: Option<&Scores>,
    has_song: bool,
) {
    // The empty native window can offer comparison before a song is chosen.
    // Preserve the saved scene for a first song with just a companion MIDI.
    let scene = if studio.waiting_for_comparison(has_song) {
        SceneStyle::MuTwin
    } else {
        settings.values.background.scene
    };
    let initial = (scene, studio.preview);
    let mut choice = initial;
    if choice.0 == SceneStyle::Standard {
        choice.1 = Preview::Companion;
    }
    let label = if choice.0 == SceneStyle::Standard {
        "Standard scene"
    } else {
        preview_name(choice.1)
    };
    egui::ComboBox::from_id_salt("preview source")
        .selected_text(label)
        .width(ui.available_width())
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut choice,
                (SceneStyle::Standard, Preview::Companion),
                "Standard scene",
            );
            ui.selectable_value(
                &mut choice,
                (SceneStyle::MuTwin, Preview::Companion),
                "Mu twin · song companion",
            );
            ui.selectable_value(
                &mut choice,
                (SceneStyle::MuTwin, Preview::Compare),
                "Compare all",
            );
            ui.selectable_value(
                &mut choice,
                (SceneStyle::MuTwin, Preview::Smart),
                "Smart Mix",
            );
            if let Some(scores) = scores {
                for (i, &(name, _)) in SOURCES.iter().enumerate() {
                    if scores.0[i].is_some() {
                        ui.selectable_value(
                            &mut choice,
                            (SceneStyle::MuTwin, Preview::Solo(i)),
                            name,
                        );
                    }
                }
            }
        });
    if choice != initial && choice.0 != settings.values.background.scene {
        settings.values.background.scene = choice.0;
    }
    studio.preview = choice.1;
}

fn mix_controls(
    ui: &mut egui::Ui,
    options: &mut settings::SmartMixSettings,
    scores: Option<&Scores>,
    mix: &SmartMix,
) {
    use settings::MixStrategy::*;
    settings::choice(
        ui,
        "Mix strategy",
        &mut options.strategy,
        &[
            (Adaptive, "Adaptive blend"),
            (RiffFocus, "Riff focus"),
            (Balanced, "Balanced"),
            (Agreement, "Model agreement"),
            (PitchChanges, "Follow pitch changes"),
            (VocalContour, "Follow vocal pitch"),
            (HarmonicRescue, "Overtone rescue"),
            (AllEvents, "Keep everything"),
            (Deduplicate, "Merge nearby duplicates"),
        ],
    );
    match options.strategy {
        Adaptive => {
            ui.weak("Uses the recording to fill gaps in notes and drums.");
        }
        RiffFocus => {
            ui.weak("Favors audible runs when the sources disagree.");
        }
        Deduplicate => {
            ui.checkbox(&mut options.match_instruments, "Match instrument families");
        }
        _ => {}
    }
    egui::CollapsingHeader::new("Mix sources")
        .default_open(true)
        .show(ui, |ui| {
            for (i, (name, _)) in SOURCES.iter().enumerate() {
                let present = scores.is_some_and(|s| s.0[i].is_some());
                ui.add_enabled(present, egui::Checkbox::new(&mut options.sources[i], *name))
                    .on_disabled_hover_text("No score for this recording");
            }
        });
    match &mix.result {
        Some(Ok(m)) => {
            ui.weak(format!(
                "{} notes · {} shared · {} drums",
                m.notes, m.matched, m.drums
            ));
        }
        Some(Err(msg)) => {
            ui.weak(msg);
        }
        None => {
            ui.weak(if scores.is_some() {
                "Preparing Smart Mix…"
            } else {
                "Choose a comparison song in Songs."
            });
        }
    }
}

// Reserve titles and counts outside each black render surface. On a narrow window
// split the row while keeping every source visible at the same song position.
fn cards(area: egui::Rect, count: usize) -> Vec<egui::Rect> {
    let columns = ((area.width() / 142.0).floor() as usize).clamp(1, count);
    let rows = count.div_ceil(columns);
    let cell = area.size() / egui::vec2(columns as f32, rows as f32);
    let w = (cell.x - 12.).min((cell.y - 64.) * 0.465).max(1.);
    (0..count)
        .map(|i| {
            let row = i / columns;
            let row_len = (count - row * columns).min(columns);
            let center = egui::pos2(
                area.center().x + (i % columns) as f32 * cell.x
                    - (row_len - 1) as f32 * cell.x * 0.5,
                area.top() + (row as f32 + 0.5) * cell.y,
            );
            egui::Rect::from_center_size(center, egui::vec2(w, w / 0.465))
        })
        .collect()
}

fn normalized(r: egui::Rect, screen: egui::Rect) -> Rect {
    let min = (r.min - screen.min) / screen.size();
    let max = (r.max - screen.min) / screen.size();
    Rect::new(min.x, min.y, max.x, max.y)
}

fn previews(
    mix: &SmartMix,
    ui: &mut egui::Ui,
    area: egui::Rect,
    screen: egui::Rect,
    studio: &mut Studio,
    scores: Option<&Scores>,
) {
    if studio.preview != Preview::Compare {
        studio.panels = vec![normalized(area, screen)];
        if studio.preview == Preview::Smart && !matches!(mix.result, Some(Ok(_))) {
            let message = mix.result.as_ref().and_then(|r| r.as_ref().err()).map_or(
                if scores.is_some() {
                    "Preparing Smart Mix…"
                } else {
                    "Choose a comparison song in Songs."
                },
                String::as_str,
            );
            ui.painter().text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                message,
                egui::FontId::proportional(14.),
                egui::Color32::LIGHT_GRAY,
            );
        }
        if let Preview::Solo(i) = studio.preview
            && scores.is_none_or(|s| s.0[i].is_none())
        {
            ui.painter().text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                "Score unavailable for this song",
                egui::FontId::proportional(14.),
                egui::Color32::LIGHT_GRAY,
            );
        }
        return;
    }
    if scores.is_none_or(|s| s.0.iter().all(Option::is_none)) {
        studio.panels.clear();
        ui.painter().text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            "Choose a (Compare) track in Songs to see its transcriptions.",
            egui::FontId::proportional(14.),
            egui::Color32::LIGHT_GRAY,
        );
        return;
    }
    let scores = scores.unwrap();
    let count = if scores.0[4].is_some() { 5 } else { 4 };
    let rects = cards(area.shrink(4.), count + usize::from(studio.compare_mix));
    let painter = ui.painter_at(area);
    for (i, &r) in rects.iter().enumerate() {
        painter.rect_stroke(
            r.expand(1.),
            3.,
            egui::Stroke::new(1., egui::Color32::from_gray(56)),
            egui::StrokeKind::Outside,
        );
        painter.text(
            r.center_top() - egui::vec2(0., 9.),
            egui::Align2::CENTER_BOTTOM,
            if i == count {
                "Smart Mix"
            } else {
                SOURCES[i].0
            },
            egui::FontId::proportional(14.),
            egui::Color32::from_gray(225),
        );
        let caption = if i == count {
            match &mix.result {
                Some(Ok(s)) => format!("{} notes · {} drums", s.notes, s.drums),
                Some(Err(_)) => "No mix".into(),
                None => "Preparing…".into(),
            }
        } else {
            scores.0[i].as_ref().map_or_else(
                || "Unavailable".into(),
                |s| format!("{} notes · {} drums", s.notes, s.drums),
            )
        };
        painter.text(
            r.center_bottom() + egui::vec2(0., 9.),
            egui::Align2::CENTER_TOP,
            caption,
            egui::FontId::proportional(11.),
            egui::Color32::from_gray(165),
        );
    }
    studio.panels = rects.into_iter().map(|r| normalized(r, screen)).collect();
    if studio.compare_mix && count < SOURCES.len() {
        studio.panels.insert(count, Rect::default());
    }
}

pub(crate) fn toolbar(
    mut contexts: EguiContexts,
    mut player: ResMut<MusicPlayer>,
    browser: (
        Res<AssetServer>,
        Local<SongLibrary>,
        Local<Option<std::path::PathBuf>>,
    ),
    queries: (Query<&MidiPlayback>, Query<&MidiNoteEntity>),
    mut settings: SettingsUi,
    state: (ResMut<Studio>, ResMut<Sidebar>, Res<SmartMix>),
    // The native song picker must be constructed on the macOS main thread.
    _main_thread: NonSendMarker,
) -> Result {
    let (mut studio, mut sidebar, mix) = state;
    let (server, mut library, mut previous_path) = browser;
    let ctx = contexts.ctx_mut()?;
    let screen = ctx.viewport_rect();
    let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
    if toggle_shortcut(ctx, &shortcut) {
        sidebar.visible = !sidebar.visible;
    }
    let mut ui = egui::Ui::new(
        ctx.clone(),
        "viewport".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(screen),
    );
    let playback = player.song_entity().and_then(|e| queries.0.get(e).ok());
    let scores = playback.map(MidiPlayback::comparisons);
    if let Some(path) = player.current_path()
        && previous_path.as_deref() != Some(path)
    {
        if scores.is_some_and(|s| s.0.iter().any(Option::is_some)) {
            settings.values.background.scene = SceneStyle::MuTwin;
            if studio.preview != Preview::Smart {
                studio.preview = Preview::Compare;
            }
        } else {
            studio.preview = Preview::Companion;
        }
        *previous_path = Some(path.to_owned());
    }
    if sidebar.visible {
        let max_width = (screen.width() * 0.62).clamp(100., 460.);
        egui::Panel::left("controls")
            .resizable(true)
            .default_size(286.)
            .size_range(190_f32.min(max_width)..=max_width)
            .show(&mut ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Oscili");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("Hide controls")
                            .on_hover_text(ctx.format_shortcut(&shortcut))
                            .clicked()
                        {
                            sidebar.visible = false;
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("studio controls")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            egui::menu::MenuButton::new("Songs")
                                .config(
                                    egui::menu::MenuConfig::new().close_behavior(
                                        egui::PopupCloseBehavior::CloseOnClickOutside,
                                    ),
                                )
                                .ui(ui, |ui| library.show(ui, &mut player, &server));
                            ui.menu_button("File", |ui| {
                                if ui
                                    .add_enabled(!player.is_busy(), egui::Button::new("Play…"))
                                    .clicked()
                                {
                                    player.open_song_dialog();
                                    ui.close();
                                }
                            });
                            if player.is_busy() {
                                ui.spinner();
                            }
                        });
                        ui.label(player.status());
                        if let Some(err) = &player.error {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                        }
                        settings::transport(ui, &mut player);
                        if !player.queue.is_empty() {
                            ui.horizontal(|ui| {
                                ui.menu_button(format!("Up next ({})", player.queue.len()), |ui| {
                                    for p in &player.queue {
                                        ui.label(
                                            p.file_stem()
                                                .unwrap_or_default()
                                                .to_string_lossy()
                                                .trim_end_matches(" (Compare)"),
                                        );
                                    }
                                });
                                if ui
                                    .add_enabled(!player.is_busy(), egui::Button::new("Next"))
                                    .clicked()
                                {
                                    player.next_queued(&server);
                                }
                            });
                        }
                        if let (Some(progress), Some(playback)) = (player.progress(), playback) {
                            let stages = playback.mu_stages_through(f64::INFINITY);
                            let index = stages.partition_point(|s| s.seconds <= progress.position);
                            if !stages.is_empty() {
                                egui::ComboBox::from_id_salt("song sections")
                                    .selected_text(
                                        index.checked_sub(1).map_or("Jump to section", |i| {
                                            stages[i].label.as_str()
                                        }),
                                    )
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for (i, section) in stages.iter().enumerate() {
                                            let seconds = section.seconds as u64;
                                            if ui
                                                .selectable_label(
                                                    Some(i) == index.checked_sub(1),
                                                    format!(
                                                        "{}:{:02}   {}",
                                                        seconds / 60,
                                                        seconds % 60,
                                                        section.label
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                player.seek_to(section.seconds);
                                            }
                                        }
                                    });
                            }
                        }
                        ui.separator();
                        ui.strong("Preview");
                        let has_song = player.current_path().is_some();
                        preview_picker(ui, &mut studio, &mut settings, scores, has_song);
                        if settings.values.background.scene == SceneStyle::MuTwin
                            || studio.waiting_for_comparison(has_song)
                        {
                            ui.separator();
                            let mut background = settings.values.background.clone();
                            if studio.preview == Preview::Compare {
                                ui.checkbox(&mut studio.compare_mix, "Compare with Smart Mix");
                            }
                            if studio.uses_mix() {
                                mix_controls(ui, &mut background.smart_mix, scores, &mix);
                            }
                            settings::mu_effect_controls(ui, &mut background);
                            if background.anticipate_drops
                                && let Some(playback) = playback
                            {
                                let cues = playback.drop_cues();
                                if cues.len() == 0 {
                                    ui.weak("No drop cues in this companion");
                                } else {
                                    ui.menu_button("Audition a drop cue", |ui| {
                                        for (landing, start) in cues {
                                            let seconds = landing.round() as u64;
                                            if ui
                                                .button(format!(
                                                    "{}:{:02}",
                                                    seconds / 60,
                                                    seconds % 60
                                                ))
                                                .clicked()
                                            {
                                                player.seek_to(start);
                                                ui.close();
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_text("Jump four beats before the selected landing.");
                                }
                            }
                            let drum_keys = playback.map_or(0, |p| match studio.preview {
                                Preview::Companion => p.mu_score().drum_keys,
                                Preview::Smart => mix
                                    .result
                                    .as_ref()
                                    .and_then(|r| r.as_ref().ok())
                                    .map_or(0, |r| r.score.drum_keys),
                                Preview::Solo(i) => p.comparisons().0[i]
                                    .as_ref()
                                    .map_or(0, |s| s.score.drum_keys),
                                Preview::Compare => p
                                    .comparisons()
                                    .0
                                    .iter()
                                    .flatten()
                                    .fold(0, |keys, s| keys | s.score.drum_keys),
                            });
                            egui::CollapsingHeader::new("Percussion")
                                .default_open(true)
                                .show(ui, |ui| {
                                    settings::mu_percussion_controls(
                                        ui,
                                        &mut background.mu_percussion,
                                        drum_keys,
                                    );
                                });
                            if background != settings.values.background {
                                settings.values.background = background;
                            }
                        }
                        ui.separator();
                        ui.toggle_value(&mut settings.panel.open, "Settings");
                        if settings.panel.open {
                            settings.show(ui);
                        }
                        if let Some(status) = player.midi_status() {
                            ui.separator();
                            ui.weak(status);
                            ui.small(format!("Held notes: {}", queries.1.iter().count()))
                                .on_hover_ui(|ui| {
                                    for held in &queries.1 {
                                        ui.label(format!(
                                            "Pitch {} / channel {}",
                                            held.note.key,
                                            held.note.channel + 1
                                        ));
                                    }
                                });
                        }
                    });
            });
    } else {
        egui::Area::new("show studio controls".into())
            .fixed_pos(screen.left_top() + egui::vec2(8., 8.))
            .show(ctx, |ui| {
                if ui
                    .small_button("Controls")
                    .on_hover_text(ctx.format_shortcut(&shortcut))
                    .clicked()
                {
                    sidebar.visible = true;
                }
            });
    }
    let area = ui.available_rect_before_wrap();
    previews(&mix, &mut ui, area, screen, &mut studio, scores);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_s_toggles_once_even_if_held_and_requires_the_modifier() {
        let ctx = egui::Context::default();
        let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        for (repeat, modifiers, expected) in [
            (false, egui::Modifiers::COMMAND, true),
            (true, egui::Modifiers::COMMAND, false),
            (false, egui::Modifiers::NONE, false),
        ] {
            ctx.begin_pass(egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::S,
                    physical_key: None,
                    pressed: true,
                    repeat,
                    modifiers,
                }],
                ..default()
            });
            assert_eq!(toggle_shortcut(&ctx, &shortcut), expected);
            ctx.end_pass().textures_delta.clear();
        }
    }

    #[test]
    fn native_comparison_opens_with_the_mix_and_export_uses_the_companion() {
        let mut native = Studio::native();
        assert!(native.preview == Preview::Compare && native.uses_mix());
        assert!(native.waiting_for_comparison(false));
        assert!(!native.waiting_for_comparison(true));
        native.compare_mix = false;
        assert!(!native.uses_mix());
        native.preview = Preview::Smart;
        assert!(native.uses_mix());
        let export = Studio::default();
        assert!(export.preview == Preview::Companion && !export.uses_mix());
    }

    #[test]
    fn portrait_cards_reflow_inside_the_visible_area() {
        for width in [268., 740., 1400.] {
            let area = egui::Rect::from_min_size(egui::pos2(250., 15.), egui::vec2(width, 800.));
            let frames = cards(area, 5);
            for (i, frame) in frames.iter().enumerate() {
                assert!(area.contains_rect(*frame));
                assert!(frames[..i].iter().all(|other| !frame.intersects(*other)));
            }
        }
    }
}
