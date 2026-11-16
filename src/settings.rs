use bevy::{ecs::system::SystemParam, prelude::*};
use bevy_egui::egui;

pub struct VisualSettingsPlugin;

impl Plugin for VisualSettingsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VisualSettings>()
            .init_resource::<SettingsPanel>();
    }
}

#[derive(Resource, Clone, PartialEq)]
pub struct VisualSettings {
    pub start_songs_paused: bool,
    pub bloom_amount: f32,
    pub triangle_stroke_width: f32,
    pub circle_stroke_width: f32,
    pub dancer_stroke_width: f32,
    pub circle_max_stroke_width: f32,
    /// Preferred fraction of the nearest-edge distance; minimum retirement
    /// radius and edge contact can extend the fade.
    pub circle_fade_start: f32,
    pub circle_fade_end: f32,
}

impl Default for VisualSettings {
    fn default() -> Self {
        Self {
            start_songs_paused: false,
            bloom_amount: 0.5,
            triangle_stroke_width: 2.5,
            circle_stroke_width: 2.5,
            dancer_stroke_width: 2.5,
            circle_max_stroke_width: 14.0,
            circle_fade_start: 0.75,
            circle_fade_end: 0.95,
        }
    }
}

#[derive(Resource, Default)]
pub struct SettingsPanel {
    pub open: bool,
}

#[derive(SystemParam)]
pub struct SettingsUi<'w> {
    pub panel: ResMut<'w, SettingsPanel>,
    pub values: ResMut<'w, VisualSettings>,
}

pub fn show_settings(
    context: &egui::Context,
    panel: &mut SettingsPanel,
    settings: &mut VisualSettings,
) {
    egui::Window::new("Settings")
        .open(&mut panel.open)
        .resizable(false)
        .default_width(310.0)
        .show(context, |ui| {
            ui.strong("Playback");
            ui.checkbox(&mut settings.start_songs_paused, "Start songs paused");
            ui.small("Applies to the next song loaded. Press Space to play or pause.");
            ui.separator();
            ui.strong("Bloom");
            let mut bloom = settings.bloom_amount * 100.0;
            ui.add(egui::Slider::new(&mut bloom, 0.0..=100.0).text("Amount").suffix("%"));
            settings.bloom_amount = bloom / 100.0;
            ui.small("Glow around the outlines and note shapes. Set to 0% to disable.");
            ui.separator();
            ui.strong("Stroke widths");
            egui::Grid::new("stroke_widths").spacing([20.0, 10.0]).show(ui, |ui| {
                ui.label("Triangles / diamonds");
                ui.add(egui::DragValue::new(&mut settings.triangle_stroke_width)
                    .range(0.5..=20.0).speed(0.1).suffix(" px"));
                ui.end_row();
                ui.label("Circles / drums");
                ui.add(egui::DragValue::new(&mut settings.circle_stroke_width)
                    .range(0.5..=20.0).speed(0.1).suffix(" px"));
                ui.end_row();
                ui.label("Girl outline");
                ui.add(egui::DragValue::new(&mut settings.dancer_stroke_width)
                    .range(0.5..=20.0).speed(0.1).suffix(" px"));
                ui.end_row();
                settings.circle_max_stroke_width = settings.circle_max_stroke_width.max(settings.circle_stroke_width);
                ui.label("Circle / drum max");
                ui.add(egui::DragValue::new(&mut settings.circle_max_stroke_width)
                    .range(settings.circle_stroke_width..=40.0).speed(0.1).suffix(" px"));
                ui.end_row();
            });
            ui.separator();
            ui.strong("Circle / drum fade");
            let mut start = settings.circle_fade_start * 100.0;
            let mut end = settings.circle_fade_end * 100.0;
            ui.add(egui::Slider::new(&mut start, 0.0..=end - 5.0).text("Begins").suffix("%"));
            ui.add(egui::Slider::new(&mut end, start + 5.0..=100.0).text("Gone by").suffix("%"));
            settings.circle_fade_start = start / 100.0;
            settings.circle_fade_end = end / 100.0;
            ui.small(format!("Distance to the nearest screen edge, including stroke margin. Rings stay visible until their radius reaches {:.0} px and the nearest edge.", crate::visualizer::BASS_MIN_DESPAWN_RADIUS));
            ui.separator();
            if ui.button("Reset to defaults").clicked() {
                *settings = VisualSettings::default();
            }
        });
}
