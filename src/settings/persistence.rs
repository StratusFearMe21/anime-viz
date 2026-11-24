use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use bevy::tasks::{IoTaskPool, Task, block_on, poll_once};

use super::model::validate;
use super::*;

const SETTINGS_FILE: &str = "oscili.toml";

#[derive(Resource)]
pub(super) struct SettingsFile {
    path: Result<PathBuf, String>,
    pending: Option<Task<Result<String, String>>>,
    status: Option<Result<String, String>>,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            path: std::env::current_dir()
                .map(|directory| directory.join(SETTINGS_FILE))
                .map_err(|error| format!("Cannot locate the working directory: {error}")),
            pending: None,
            status: None,
        }
    }
}

impl SettingsFile {
    pub(super) fn load_from_file(path: &Path) -> Result<(VisualSettings, Self), String> {
        let resolved = path
            .canonicalize()
            .map_err(|error| format!("Cannot load {}: {error}", path.display()))?;
        let settings = load_settings(&resolved)
            .and_then(|settings| settings.ok_or_else(|| "File no longer exists".into()))
            .map_err(|error| format!("Cannot load {}: {error}", path.display()))?;
        Ok((
            settings,
            Self {
                path: Ok(resolved),
                pending: None,
                status: None,
            },
        ))
    }

    pub(super) fn load_from_working_directory() -> (VisualSettings, Self) {
        Self::default().load()
    }

    // Called during plugin construction, before the render and audio loops start.
    fn load(mut self) -> (VisualSettings, Self) {
        let result = self.path.as_ref().map_err(Clone::clone).and_then(|path| {
            load_settings(path).map_err(|error| format!("Cannot load {}: {error}", path.display()))
        });
        let settings = match result {
            Ok(Some(settings)) => settings,
            Ok(None) => VisualSettings::default(),
            Err(error) => {
                warn!("{error}; using default settings");
                self.status = Some(Err(format!("{error}; using default settings")));
                VisualSettings::default()
            }
        };
        (settings, self)
    }

    pub(super) fn is_saving(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn save_tooltip(&self) -> String {
        match &self.path {
            Ok(path) => format!(
                "Save all categories to {}. Saved settings load when using this file at the next launch.",
                path.display()
            ),
            Err(error) => error.clone(),
        }
    }

    pub(super) fn save(&mut self, settings: VisualSettings) {
        let path = match &self.path {
            Ok(path) => path.clone(),
            Err(error) => {
                self.status = Some(Err(error.clone()));
                return;
            }
        };
        self.status = None;
        self.pending = Some(IoTaskPool::get().spawn(async move {
            save_settings(&path, &settings)
                .map(|()| format!("Saved {}", path.display()))
                .map_err(|error| format!("Cannot save {}: {error}", path.display()))
        }));
    }

    pub(super) fn show_status(&self, ui: &mut egui::Ui) {
        if self.is_saving() {
            ui.small("Saving settings…");
        } else {
            match &self.status {
                Some(Ok(message)) => {
                    ui.small(message);
                }
                Some(Err(error)) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                None => {
                    ui.small("Saved settings load at the next launch.");
                }
            }
        }
    }
}

pub(super) fn poll_save(mut file: ResMut<SettingsFile>) {
    if let Some(result) = file
        .pending
        .as_mut()
        .and_then(|task| block_on(poll_once(task)))
    {
        file.pending = None;
        file.status = Some(result);
    }
}

fn load_settings(path: &Path) -> Result<Option<VisualSettings>, String> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let settings: VisualSettings = toml::from_str(&source).map_err(|error| error.to_string())?;
    validate(&settings)?;
    Ok(Some(settings))
}

fn save_settings(path: &Path, settings: &VisualSettings) -> Result<(), String> {
    validate(settings)?;
    let source = toml::to_string_pretty(settings).map_err(|error| error.to_string())?;
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(
        path.file_name()
            .ok_or("Configuration path has no filename")?,
    );
    temporary_name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
    ));
    let temporary = path.with_file_name(temporary_name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| error.to_string())?;
    // Replace the previous file only after writing the entire new configuration.
    let result = (|| {
        file.write_all(source.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error: io::Error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_display_restores_legacy_choices_and_saves_the_new_mode() {
        assert_eq!(
            BackgroundSettings::default().chord_display,
            ChordDisplay::Hidden
        );
        for (old, expected) in [
            (true, ChordDisplay::SingleLight),
            (false, ChordDisplay::IndividualNotes),
        ] {
            let mut settings: VisualSettings =
                toml::from_str(&format!("[background]\ngroup_chords={old}")).unwrap();
            assert_eq!(settings.background.chord_display, expected);
            settings.background.chord_display = ChordDisplay::BackgroundTint;
            let saved = toml::to_string(&settings).unwrap();
            assert!(!saved.contains("group_chords"));
            assert_eq!(
                toml::from_str::<VisualSettings>(&saved)
                    .unwrap()
                    .background
                    .chord_display,
                ChordDisplay::BackgroundTint
            );
        }
    }

    #[test]
    fn baked_defaults_and_all_category_defaults_match_the_manifest_configuration() {
        let source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/oscili.toml"));
        let expected: VisualSettings = toml::from_str(source).unwrap();
        let defaults = VisualSettings::default();
        assert!(defaults == expected);
        assert_eq!(defaults.background.mu_optics.backdrop, 0.25);
        assert_eq!(RenderingSettings::default(), expected.rendering);
        assert_eq!(TransitionSettings::default(), expected.transitions);
        assert_eq!(PaletteSettings::default(), expected.palettes);
        assert_eq!(ScenePalette::default(), expected.palettes.idle_palette);
        assert_eq!(DancerVisualSettings::default(), expected.dancer);
        assert_eq!(ShapeSettings::default(), expected.shapes);
        assert_eq!(BackgroundSettings::default(), expected.background);
        validate(&defaults).unwrap();
    }

    struct SettingsDirectory(PathBuf);

    impl SettingsDirectory {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let directory = std::env::temp_dir().join(format!(
                "oscili-settings-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn path(&self) -> PathBuf {
            self.0.join(SETTINGS_FILE)
        }

        fn file(&self) -> SettingsFile {
            SettingsFile {
                path: Ok(self.path()),
                ..default()
            }
        }
    }

    impl Drop for SettingsDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn explicit_configuration_is_loaded_once_and_saves_back_to_the_selected_file() {
        let directory = SettingsDirectory::new();
        let custom = directory.0.join("show.toml");
        let fallback = "bloom_amount = 0.25\n";
        fs::write(directory.path(), fallback).unwrap();
        fs::write(&custom, "bloom_amount = 0.75\n[dancer]\nenabled = false\n").unwrap();
        let loaded = LoadedSettings::from_file(&directory.0.join(".").join("show.toml")).unwrap();
        let mut expected = VisualSettings {
            bloom_amount: 0.75,
            ..default()
        };
        expected.dancer.enabled = false;
        assert!(loaded.settings == expected);
        // The validated settings must reach the scene without reading the file again.
        fs::write(&custom, "[broken").unwrap();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(loaded)
            .add_plugins(VisualSettingsPlugin);
        assert!(*app.world().resource::<VisualSettings>() == expected);
        assert!(!app.world().contains_resource::<LoadedSettings>());
        let file = app.world().resource::<SettingsFile>();
        assert_eq!(file.path.as_ref().unwrap(), &custom.canonicalize().unwrap());
        assert!(file.save_tooltip().contains("show.toml"));
        expected.bloom_amount = 0.5;
        app.world_mut()
            .resource_mut::<SettingsFile>()
            .save(expected.clone());
        let started = std::time::Instant::now();
        while app.world().resource::<SettingsFile>().is_saving() {
            app.update();
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(load_settings(&custom).unwrap().unwrap() == expected);
        assert_eq!(fs::read_to_string(directory.path()).unwrap(), fallback);
        let status = &app.world().resource::<SettingsFile>().status;
        assert!(
            status
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .contains("show.toml")
        );
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 2);
    }

    #[test]
    fn explicit_configuration_errors_include_the_path_and_never_use_defaults() {
        let directory = SettingsDirectory::new();
        let custom = directory.0.join("show.toml");
        let error = LoadedSettings::from_file(&custom).err().unwrap();
        assert!(error.contains("show.toml"));
        for source in [
            "[broken",
            "bloom_amount = nan",
            "[shapes]\ncircle_resolution = 0",
        ] {
            fs::write(&custom, source).unwrap();
            let error = LoadedSettings::from_file(&custom).err().unwrap();
            assert!(error.contains("show.toml"), "{error}");
        }
        fs::remove_file(&custom).unwrap();
        fs::create_dir(&custom).unwrap();
        assert!(LoadedSettings::from_file(&custom).is_err());
    }

    #[test]
    fn save_button_persists_every_category_and_startup_restores_them() {
        let directory = SettingsDirectory::new();
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(directory.file())
            .add_systems(Update, poll_save);
        let mut settings = VisualSettings {
            start_songs_paused: true,
            playback_speed: 1.25,
            bloom_amount: 0.7,
            circle_stroke_width: 6.0,
            ..default()
        };
        settings.background.layout = LayoutMode::Portrait;
        settings.background.movement_curve = MotionCurve::ExponentialInOut;
        settings.background.duration_scale = 3.0;
        settings.shapes.diamonds_enabled = true;
        settings.dancer.full_outline = true;
        settings.palettes.colors[9][2] = [1, 23, 45];
        settings.palettes.idle_palette = ScenePalette::FlameAndIce;
        settings.transitions.points = 7;
        settings.rendering.bloom_mode = BloomCompositeMode::EnergyConserving;
        settings.rendering.msaa = Msaa::Sample8;
        settings.rendering.tonemapping = Tonemapping::AgX;
        settings.rendering.unfocused_updates = RedrawPolicy::Reactive;
        let original = settings.clone();
        let context = egui::Context::default();
        context.all_styles_mut(|style| style.animation_time = 0.0);
        let mut panel = SettingsPanel {
            open: true,
            ..default()
        };
        let mut draw = |events| {
            context.begin_pass(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 1000.0),
                )),
                events,
                ..default()
            });
            show_settings_with_capabilities(
                &context,
                &mut panel,
                &mut settings,
                &RenderingCapabilities::default(),
                None,
                &mut app.world_mut().resource_mut::<SettingsFile>(),
            );
            let mut output = context.end_pass();
            output.textures_delta.clear();
            output
        };
        for _ in 0..3 {
            draw(vec![]);
        }
        fn button_center(shape: &egui::Shape) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == "Save settings" => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(button_center),
                _ => None,
            }
        }
        let position = draw(vec![])
            .shapes
            .iter()
            .find_map(|s| button_center(&s.shape))
            .unwrap();
        for pressed in [true, false] {
            draw(vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert!(settings == original);
        assert!(app.world().resource::<SettingsFile>().is_saving());
        let started = std::time::Instant::now();
        while app.world().resource::<SettingsFile>().is_saving() {
            app.update();
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(matches!(
            &app.world().resource::<SettingsFile>().status,
            Some(Ok(_))
        ));
        let (loaded, file) = directory.file().load();
        assert!(loaded == original);
        assert!(file.status.is_none());
        // A second save replaces the existing file, including settings resets.
        save_settings(&directory.path(), &VisualSettings::default()).unwrap();
        assert!(load_settings(&directory.path()).unwrap().unwrap() == VisualSettings::default());
    }

    #[test]
    fn tone_mapping_round_trips_passthrough_linear_and_tone_curves() {
        for mode in [Tonemapping::None, Tonemapping::Linear, Tonemapping::AgX] {
            let mut settings = VisualSettings::default();
            settings.rendering.tonemapping = mode;
            let source = toml::to_string_pretty(&settings).unwrap();
            let loaded: VisualSettings = toml::from_str(&source).unwrap();
            assert_eq!(loaded.rendering.tonemapping, mode);
        }
    }

    #[test]
    fn partial_files_keep_defaults_for_missing_categories_and_nested_fields() {
        let directory = SettingsDirectory::new();
        fs::write(directory.path(), "start_songs_paused = true\n[background]\nfade_beats = 4.5\n[dancer]\nfull_outline = true\n").unwrap();
        let (settings, file) = directory.file().load();
        let mut expected = VisualSettings {
            start_songs_paused: true,
            ..default()
        };
        expected.background.fade_beats = 4.5;
        expected.dancer.full_outline = true;
        assert!(settings == expected);
        assert!(file.status.is_none());
    }

    #[test]
    fn missing_invalid_and_unreadable_files_use_defaults_with_error_feedback() {
        let directory = SettingsDirectory::new();
        let (settings, file) = directory.file().load();
        assert!(settings == VisualSettings::default());
        assert!(file.status.is_none());
        for source in [
            "[broken",
            "playback_speed = 'fast'",
            "[rendering]\nmsaa = 'Sample16'",
            "bloom_amount = nan",
            "playback_speed = inf",
            "bloom_amount = 1e100",
            "[rendering]\nreactive_interval_ms = -1",
            "[transitions]\npoints = 4294967295",
            "[shapes]\ncircle_resolution = 0",
        ] {
            fs::write(directory.path(), source).unwrap();
            let (settings, file) = directory.file().load();
            assert!(settings == VisualSettings::default(), "{source}");
            assert!(matches!(file.status, Some(Err(_))), "{source}");
        }
        fs::remove_file(directory.path()).unwrap();
        fs::create_dir(directory.path()).unwrap();
        let (settings, file) = directory.file().load();
        assert!(settings == VisualSettings::default());
        assert!(matches!(file.status, Some(Err(_))));
    }

    #[test]
    fn failed_saves_preserve_the_previous_destination_and_remove_temporary_files() {
        let directory = SettingsDirectory::new();
        fs::write(directory.path(), "start_songs_paused = true\n").unwrap();
        let invalid = VisualSettings {
            bloom_amount: f32::NAN,
            ..default()
        };
        assert!(save_settings(&directory.path(), &invalid).is_err());
        assert_eq!(
            fs::read_to_string(directory.path()).unwrap(),
            "start_songs_paused = true\n"
        );
        fs::remove_file(directory.path()).unwrap();
        fs::create_dir(directory.path()).unwrap();
        assert!(save_settings(&directory.path(), &VisualSettings::default()).is_err());
        assert!(directory.path().is_dir());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }
}
