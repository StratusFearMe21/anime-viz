use super::{VisualSettings, model::validate};
use bevy::prelude::*;
use bevy_egui::egui;

const STORAGE_KEY: &str = "oscili.settings";

#[derive(Resource, Default)]
pub(super) struct SettingsFile {
    status: Option<Result<String, String>>,
}

impl SettingsFile {
    pub(super) fn load_default() -> (VisualSettings, Self) {
        let mut file = Self::default();
        let settings = match load_settings() {
            Ok(settings) => settings.unwrap_or_default(),
            Err(error) => {
                let message = format!("Could not load browser settings: {error}. Using defaults.");
                warn!("{message}");
                file.status = Some(Err(message));
                VisualSettings::default()
            }
        };
        (settings, file)
    }

    pub(super) fn is_saving(&self) -> bool {
        false
    }

    pub(super) fn save_tooltip(&self) -> &str {
        "Save all categories in this browser. Saved settings load the next time you open Oscili."
    }

    pub(super) fn save(&mut self, settings: VisualSettings) {
        self.status = Some(
            save_settings(&settings)
                .map(|()| "Saved settings in this browser.".into())
                .map_err(|error| format!("Could not save browser settings: {error}")),
        );
    }

    pub(super) fn show_status(&self, ui: &mut egui::Ui) {
        match &self.status {
            Some(Ok(message)) => ui.small(message),
            Some(Err(error)) => ui.colored_label(ui.visuals().error_fg_color, error),
            None => ui.small("Saved settings load at the next launch."),
        };
    }
}

fn storage() -> Result<web_sys::Storage, String> {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .ok_or_else(|| "Local storage is unavailable".into())
}

fn load_settings() -> Result<Option<VisualSettings>, String> {
    let Some(source) = storage()?
        .get_item(STORAGE_KEY)
        .map_err(|_| "Could not read local storage")?
    else {
        return Ok(None);
    };
    let settings = toml::from_str(&source).map_err(|error| error.to_string())?;
    validate(&settings)?;
    Ok(Some(settings))
}

fn save_settings(settings: &VisualSettings) -> Result<(), String> {
    validate(settings)?;
    let source = toml::to_string_pretty(settings).map_err(|error| error.to_string())?;
    storage()?
        .set_item(STORAGE_KEY, &source)
        .map_err(|_| "Could not write local storage".into())
}
