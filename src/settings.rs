use crate::player::{MusicPlayer, PlaybackProgress};
use bevy::{ecs::system::SystemParam, prelude::*};
use bevy::{post_process::bloom::BloomCompositeMode, render::view::Tonemapping, winit::UpdateMode};
use bevy_egui::egui;

mod drums;
mod persistence;
use persistence::{SettingsFile, poll_save};

// The shared model gets runtime defaults here and Bake derives in build.rs.
macro_rules! settings_type {
    (resource $($item:tt)*) => {
        settings_type! { #[derive(bevy::prelude::Resource)] $($item)* }
    };
    ($(#[$attribute:meta])* pub struct $name:ident { $($fields:tt)* }) => {
        $(#[$attribute])*
        #[serde(default)]
        pub struct $name { $($fields)* }
    };
    ($item:item) => { $item };
}
macro_rules! rendering_enum {
    ($remote:literal, $($path:ident)::+, enum $name:ident as $adapter:ident { $($variant:ident),* $(,)? }) => {
        use $($path)::+::$name;
        #[derive(Serialize, Deserialize)]
        #[serde(remote = $remote)]
        pub(super) enum $adapter { $($variant),* }
    };
}
mod model;

pub use model::{
    BackgroundSettings, ChordDisplay, DancerVisualSettings, DrumRule, DrumSurface, DrumTarget,
    HeldLight, LayoutMode, MixStrategy, MotionCurve, MuOptics, MuPaletteMix, MuPercussionLayout,
    MuPercussionSettings, MuTransition, PaletteSettings, RedrawPolicy, RenderingSettings,
    RiffMotion, ScenePalette, SceneStyle, ShapeSettings, SmartMixSettings, TransitionSettings,
    VisualSettings,
};

include!(concat!(env!("OUT_DIR"), "/settings_defaults.rs"));

/// Explicit settings validated before initializing the window, audio or GPU.
#[derive(Resource)]
pub struct LoadedSettings {
    settings: VisualSettings,
    file: SettingsFile,
}

impl LoadedSettings {
    pub fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let (settings, file) = SettingsFile::load_from_file(path)?;
        Ok(Self { settings, file })
    }
}

pub struct VisualSettingsPlugin;

impl Plugin for VisualSettingsPlugin {
    fn build(&self, app: &mut App) {
        let LoadedSettings { settings, file } = app
            .world_mut()
            .remove_resource::<LoadedSettings>()
            .unwrap_or_else(|| {
                let (settings, file) = SettingsFile::load_from_working_directory();
                LoadedSettings { settings, file }
            });
        app.insert_resource(settings)
            .insert_resource(file)
            .init_resource::<SettingsPanel>()
            .init_resource::<RenderingCapabilities>()
            .add_systems(Update, poll_save);
    }
}

impl Default for VisualSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS
    }
}

impl MotionCurve {
    const ALL: [Self; 23] = [
        Self::Linear,
        Self::SmoothStep,
        Self::QuadraticIn,
        Self::QuadraticOut,
        Self::QuadraticInOut,
        Self::CubicIn,
        Self::CubicOut,
        Self::CubicInOut,
        Self::QuarticIn,
        Self::QuarticOut,
        Self::QuarticInOut,
        Self::QuinticIn,
        Self::QuinticOut,
        Self::QuinticInOut,
        Self::SineIn,
        Self::SineOut,
        Self::SineInOut,
        Self::CircularIn,
        Self::CircularOut,
        Self::CircularInOut,
        Self::ExponentialIn,
        Self::ExponentialOut,
        Self::ExponentialInOut,
    ];
    pub fn sample(self, t: f32) -> f32 {
        let curve = match self {
            Self::Linear => EaseFunction::Linear,
            Self::SmoothStep => EaseFunction::SmoothStep,
            Self::QuadraticIn => EaseFunction::QuadraticIn,
            Self::QuadraticOut => EaseFunction::QuadraticOut,
            Self::QuadraticInOut => EaseFunction::QuadraticInOut,
            Self::CubicIn => EaseFunction::CubicIn,
            Self::CubicOut => EaseFunction::CubicOut,
            Self::CubicInOut => EaseFunction::CubicInOut,
            Self::QuarticIn => EaseFunction::QuarticIn,
            Self::QuarticOut => EaseFunction::QuarticOut,
            Self::QuarticInOut => EaseFunction::QuarticInOut,
            Self::QuinticIn => EaseFunction::QuinticIn,
            Self::QuinticOut => EaseFunction::QuinticOut,
            Self::QuinticInOut => EaseFunction::QuinticInOut,
            Self::SineIn => EaseFunction::SineIn,
            Self::SineOut => EaseFunction::SineOut,
            Self::SineInOut => EaseFunction::SineInOut,
            Self::CircularIn => EaseFunction::CircularIn,
            Self::CircularOut => EaseFunction::CircularOut,
            Self::CircularInOut => EaseFunction::CircularInOut,
            Self::ExponentialIn => EaseFunction::ExponentialIn,
            Self::ExponentialOut => EaseFunction::ExponentialOut,
            Self::ExponentialInOut => EaseFunction::ExponentialInOut,
        };
        curve.sample_clamped(t.clamp(0.0, 1.0)).clamp(0.0, 1.0)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::SmoothStep => "Smooth step",
            Self::QuadraticIn => "Quadratic in",
            Self::QuadraticOut => "Quadratic out",
            Self::QuadraticInOut => "Quadratic inout",
            Self::CubicIn => "Cubic in",
            Self::CubicOut => "Cubic out",
            Self::CubicInOut => "Cubic inout",
            Self::QuarticIn => "Quartic in",
            Self::QuarticOut => "Quartic out",
            Self::QuarticInOut => "Quartic inout",
            Self::QuinticIn => "Quintic in",
            Self::QuinticOut => "Quintic out",
            Self::QuinticInOut => "Quintic inout",
            Self::SineIn => "Sine in",
            Self::SineOut => "Sine out",
            Self::SineInOut => "Sine inout",
            Self::CircularIn => "Circular in",
            Self::CircularOut => "Circular out",
            Self::CircularInOut => "Circular inout",
            Self::ExponentialIn => "Exponential in",
            Self::ExponentialOut => "Exponential out",
            Self::ExponentialInOut => "Exponential inout",
        }
    }
}
fn curve_control(ui: &mut egui::Ui, label: &str, value: &mut MotionCurve) {
    egui::ComboBox::from_label(label)
        .selected_text(value.label())
        .show_ui(ui, |ui| {
            for curve in MotionCurve::ALL {
                ui.selectable_value(value, curve, curve.label());
            }
        });
}

impl Default for BackgroundSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.background
    }
}

impl Default for SmartMixSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.background.smart_mix
    }
}

impl Default for MuOptics {
    fn default() -> Self {
        DEFAULT_SETTINGS.background.mu_optics
    }
}

impl Default for MuPercussionSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.background.mu_percussion
    }
}

impl Default for ShapeSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.shapes
    }
}

impl Default for DancerVisualSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.dancer
    }
}

impl Default for PaletteSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.palettes
    }
}

impl Default for ScenePalette {
    fn default() -> Self {
        DEFAULT_SETTINGS.palettes.idle_palette
    }
}

impl Default for TransitionSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.transitions
    }
}

impl RedrawPolicy {
    pub fn mode(self, milliseconds: f64) -> UpdateMode {
        match self {
            Self::Continuous => UpdateMode::Continuous,
            Self::Reactive => {
                UpdateMode::reactive(std::time::Duration::from_secs_f64(milliseconds * 0.001))
            }
        }
    }
}
#[derive(Resource, Clone)]
pub struct RenderingCapabilities {
    pub msaa: Vec<Msaa>,
}
impl Default for RenderingCapabilities {
    fn default() -> Self {
        Self {
            msaa: vec![Msaa::Off, Msaa::Sample4],
        }
    }
}

impl Default for RenderingSettings {
    fn default() -> Self {
        DEFAULT_SETTINGS.rendering
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsCategory {
    #[default]
    General,
    Rendering,
    Transitions,
    Palettes,
    Dancer,
    Shapes,
    Background,
}

impl SettingsCategory {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Background,
        Self::Shapes,
        Self::Dancer,
        Self::Palettes,
        Self::Transitions,
        Self::Rendering,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::General => "Playback",
            Self::Rendering => "Rendering",
            Self::Transitions => "Transitions",
            Self::Palettes => "Palettes",
            Self::Dancer => "Dancer",
            Self::Shapes => "Note shapes",
            Self::Background => "Background",
        }
    }
}

#[derive(Resource, Default)]
pub struct SettingsPanel {
    pub open: bool,
    pub category: SettingsCategory,
}

#[derive(SystemParam)]
pub struct SettingsUi<'w> {
    pub panel: ResMut<'w, SettingsPanel>,
    pub values: ResMut<'w, VisualSettings>,
    pub capabilities: Res<'w, RenderingCapabilities>,
    file: ResMut<'w, SettingsFile>,
}

impl SettingsUi<'_> {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let mut values = self.values.clone();
        settings_contents(
            ui,
            &mut self.panel.category,
            &mut values,
            &self.capabilities,
            &mut self.file,
        );
        self.values.set_if_neq(values);
    }
}

fn number<N: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    suffix: &str,
) {
    let previous = *value;
    ui.push_id(label, |ui| {
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::DragValue::new(value)
                    .range(range)
                    .max_decimals(if N::INTEGRAL { 0 } else { 6 })
                    .speed(if N::INTEGRAL {
                        1.0
                    } else if label == "Bloom threshold" {
                        0.0001
                    } else if matches!(suffix, " px" | " ms" | "°") {
                        0.1
                    } else {
                        0.01
                    })
                    .suffix(suffix),
            );
            response.labelled_by(ui.label(label).id);
        });
    });
    if !value.to_f64().is_finite() {
        *value = previous;
    }
}

fn background_controls(ui: &mut egui::Ui, s: &mut BackgroundSettings) {
    egui::ComboBox::from_label("Scene")
        .selected_text(match s.scene {
            SceneStyle::Standard => "Standard",
            SceneStyle::MuTwin => "Mu twin",
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.scene, SceneStyle::Standard, "Standard");
            ui.selectable_value(&mut s.scene, SceneStyle::MuTwin, "Mu twin");
        });
    ui.separator();
    if s.scene == SceneStyle::MuTwin {
        mu_effect_controls(ui, s);
        ui.collapsing("Percussion", |ui| {
            mu_percussion_controls(ui, &mut s.mu_percussion, 0)
        });
        return;
    }
    ui.checkbox(&mut s.enabled, "Enable background note segments")
        .on_hover_text("Spawn moving pitch-class regions from dominant melodic tracks. Existing regions finish when disabled.");
    ui.small("Appearance updates live. Minimum, travel and fade durations apply to new notes.");
    number(
        ui,
        "Minimum note duration",
        &mut s.min_note_seconds,
        0.0..=60.0,
        " s",
    );
    ui.small("Skip notes shorter than the minimum, before multiplying travel time.");
    number(
        ui,
        "Travel duration multiplier",
        &mut s.duration_scale,
        0.001..=64.0,
        " ×",
    );
    ui.small("Travel time = note duration × multiplier.");
    number(
        ui,
        "Fade-out duration",
        &mut s.fade_beats,
        0.0..=64.0,
        " beats",
    );
    ui.small("Fade from full opacity at onset. Zero disables fading.");
    curve_control(ui, "Movement easing", &mut s.movement_curve);
    number(
        ui,
        "Increasing-direction pitch classes",
        &mut s.direction_split,
        0..=12,
        "",
    );
    ui.add(
        egui::Slider::new(&mut s.lightness, 0.0..=1.0)
            .text("Note lightness")
            .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
    )
    .on_hover_text("Base lightness before the overlap brightness boost. Updates active notes too.");
    number(
        ui,
        "Overlap brightness boost",
        &mut s.overlap_lightness,
        0.0..=100.0,
        "%",
    );
    ui.small("Each additional overlapping note adds this many Oklab lightness percentage points.");
    number(
        ui,
        "Edge brightness boost",
        &mut s.edge_lightness,
        0.0..=100.0,
        "%",
    );
    number(
        ui,
        "Edge brightness coverage",
        &mut s.edge_coverage,
        0.0..=100.0,
        "%",
    );
    ui.small("Coverage splits evenly between both short ends. Both controls update live.");
    egui::ComboBox::from_label("Layout")
        .selected_text(format!("{:?}", s.layout))
        .show_ui(ui, |ui| {
            for layout in [
                LayoutMode::Automatic,
                LayoutMode::Landscape,
                LayoutMode::Portrait,
            ] {
                ui.selectable_value(&mut s.layout, layout, format!("{layout:?}"));
            }
        });
    number(
        ui,
        "Automatic portrait height/width threshold",
        &mut s.portrait_ratio,
        0.01..=10.0,
        "",
    );
}

pub(crate) fn mu_effect_controls(ui: &mut egui::Ui, s: &mut BackgroundSettings) {
    ui.checkbox(&mut s.section_themes, "Section themes");
    if s.section_themes {
        choice(
            ui,
            "Transition",
            &mut s.mu_optics.transition,
            &[
                (MuTransition::LiquidBloom, "Liquid bloom"),
                (MuTransition::Silk, "Aurora veil"),
                (MuTransition::Star, "Star wipe"),
                (MuTransition::ColorsOnly, "Color change only"),
            ],
        );
        choice(
            ui,
            "Palette",
            &mut s.mu_optics.palette_mix,
            &[
                (MuPaletteMix::ClearAccents, "Clear accents"),
                (MuPaletteMix::InstrumentColors, "Instrument colors"),
                (MuPaletteMix::FullPalette, "Full palette"),
            ],
        );
    }
    ui.collapsing("Light levels", |ui| {
        ui.add(
            egui::Slider::new(&mut s.mu_optics.backdrop, 0.0..=1.5)
                .text("Backdrop")
                .fixed_decimals(2),
        );
        ui.add(
            egui::Slider::new(&mut s.mu_optics.accents, 0.25..=2.5)
                .text("Notes & hits")
                .fixed_decimals(2),
        );
    });
    choice(
        ui,
        "Riff motion",
        &mut s.riff_motion,
        &[
            (RiffMotion::HorizontalSteps, "Horizontal steps"),
            (RiffMotion::FollowPhrase, "Follow the phrase"),
            (RiffMotion::Spiral, "Spiral inward"),
            (RiffMotion::SpiralJet, "Spiral jet"),
            (RiffMotion::PatternStream, "Pattern stream"),
            (RiffMotion::PitchSteps, "Vertical pitch steps"),
            (RiffMotion::Steps, "Fly down in steps"),
            (RiffMotion::FlyThrough, "Fly toward camera"),
        ],
    );
    choice(
        ui,
        "Chords",
        &mut s.chord_display,
        &[
            (ChordDisplay::Hidden, "Hidden"),
            (ChordDisplay::ChangePulse, "Pulse on changes"),
            (ChordDisplay::BackgroundTint, "Background tint"),
            (ChordDisplay::SingleLight, "One moving light"),
            (ChordDisplay::IndividualNotes, "Individual notes"),
        ],
    );
    ui.checkbox(&mut s.anticipate_drops, "Anticipate drops")
        .on_hover_text("Draw inward before a marked drop or a detected bass return.");
    egui::ComboBox::from_label("Held notes")
        .selected_text(match s.held_light {
            HeldLight::Classic => "Classic",
            HeldLight::Halos => "Breathing halos",
            HeldLight::Satellites => "Orbiting sparks",
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.held_light, HeldLight::Classic, "Classic");
            ui.selectable_value(&mut s.held_light, HeldLight::Halos, "Breathing halos");
            ui.selectable_value(&mut s.held_light, HeldLight::Satellites, "Orbiting sparks");
        });
}

pub(crate) fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    selected: &mut T,
    options: &[(T, &str)],
) {
    let text = options
        .iter()
        .find(|(key, _)| key == selected)
        .map_or("", |(_, name)| *name);
    egui::ComboBox::from_label(label)
        .selected_text(text)
        .show_ui(ui, |ui| {
            for &(key, name) in options {
                ui.selectable_value(selected, key, name);
            }
        });
}

pub(crate) fn mu_percussion_controls(
    ui: &mut egui::Ui,
    settings: &mut MuPercussionSettings,
    active_keys: u128,
) {
    use MuPercussionLayout::*;
    const PLACEMENTS: &[(MuPercussionLayout, &str)] = &[
        (EdgePulse, "Border pulse"),
        (FollowLights, "Follow the notes"),
        (Corners, "Corner relay"),
        (OrbitNotes, "Orbit the notes"),
        (Orbit, "Border orbit"),
        (Bands, "Border bands"),
        (Lantern, "Lantern"),
        (Sparks, "Sparks"),
        (Compass, "Compass"),
        (Off, "Off"),
    ];
    const SHAPES: &[(DrumSurface, &str)] = &[
        (DrumSurface::Graphic, "Graphic"),
        (DrumSurface::EchoContours, "Echo contours"),
        (DrumSurface::StrikeMarks, "Strike marks"),
        (DrumSurface::Liquid, "Liquid"),
    ];
    choice(ui, "Default hit shape", &mut settings.surface, SHAPES);
    choice(ui, "Default placement", &mut settings.layout, PLACEMENTS);
    ui.separator();
    let id = ui.make_persistent_id("percussion target");
    let mut target = ui
        .data(|data| data.get_temp::<DrumTarget>(id))
        .unwrap_or(DrumTarget::Kick);
    egui::ComboBox::from_label("Instrument")
        .selected_text(target.label())
        .show_ui(ui, |ui| {
            for family in DrumTarget::FAMILIES {
                ui.selectable_value(&mut target, family, family.label());
            }
            ui.separator();
            ui.weak(if active_keys == 0 {
                "MIDI keys"
            } else {
                "Keys in this preview"
            });
            for key in 0..128 {
                let sound = DrumTarget::Midi(key);
                if (active_keys == 0 && (35..=82).contains(&key))
                    || active_keys & (1u128 << key) != 0
                    || settings.instruments.iter().any(|r| r.target == sound)
                {
                    ui.selectable_value(&mut target, sound, sound.label());
                }
            }
        });
    ui.data_mut(|data| data.insert_temp(id, target));
    let original = settings.rule(target);
    let mut rule = original;
    let inherited_shape = if matches!(target, DrumTarget::Midi(_)) {
        "Use family shape"
    } else {
        "Use default shape"
    };
    let shape_label = SHAPES
        .iter()
        .find(|(s, _)| Some(*s) == rule.surface)
        .map_or(inherited_shape, |(_, name)| *name);
    egui::ComboBox::from_label("Hit shape")
        .selected_text(shape_label)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut rule.surface, None, inherited_shape);
            for &(shape, label) in SHAPES {
                ui.selectable_value(&mut rule.surface, Some(shape), label);
            }
        });
    let inherit = if matches!(target, DrumTarget::Midi(_)) {
        "Use family placement"
    } else {
        "Use default placement"
    };
    let place = PLACEMENTS
        .iter()
        .find(|(layout, _)| Some(*layout) == rule.placement)
        .map_or(inherit, |(_, name)| *name);
    egui::ComboBox::from_label("Placement")
        .selected_text(place)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut rule.placement, None, inherit);
            for &(layout, name) in PLACEMENTS {
                ui.selectable_value(&mut rule.placement, Some(layout), name);
            }
        });
    ui.add(
        egui::Slider::new(&mut rule.level, 0.0..=2.5)
            .text("Hit level")
            .fixed_decimals(2),
    );
    if original != rule {
        settings.set_rule(rule);
    }
    ui.collapsing("Percussion mix", |ui| {
        number(ui, "Brightness", &mut settings.brightness, 0.0..=2.5, "×");
        number(ui, "Size", &mut settings.size, 0.25..=2.5, "×");
        ui.add(
            egui::Slider::new(&mut settings.section_response, 0.0..=1.0).text("Section response"),
        );
        number(ui, "Kick", &mut settings.kick, 0.0..=2.5, "×");
        number(ui, "Snare / clap", &mut settings.snare, 0.0..=2.5, "×");
        number(ui, "Hi-hats", &mut settings.hats, 0.0..=2.5, "×");
        number(ui, "Other percussion", &mut settings.other, 0.0..=2.5, "×");
    });
}

fn shapes_controls(ui: &mut egui::Ui, s: &mut ShapeSettings) {
    ui.checkbox(&mut s.triangles_enabled, "Enable triangles")
        .on_hover_text(
            "Spawn incoming triangles. Existing flights finish when disabled; enabled outgoing phases still start at note onset.",
        );
    ui.checkbox(&mut s.outgoing_enabled, "Enable outgoing triangles")
        .on_hover_text(
            "Spawn outgoing triangles at note onset. Existing outgoing phases finish when disabled.",
        );
    ui.checkbox(&mut s.diamonds_enabled, "Enable diamonds")
        .on_hover_text(
            "Spawn expanding diamonds at note onset, independently of triangles. Existing diamonds finish when disabled.",
        );
    ui.checkbox(&mut s.bass_rings_enabled, "Enable bass rings")
        .on_hover_text(
            "Spawn bass circles and drum outlines. Existing outlines finish when disabled; dancer flashes continue independently.",
        );
    ui.add_enabled(
        !s.bass_spawn_circle_enabled,
        egui::Slider::new(&mut s.bass_spawn_fraction, 0.0..=1.0)
            .text("Ring spawn distance")
            .step_by(0.01)
            .custom_formatter(|value, _| format!("{:.0}%", value * 100.0))
            .custom_parser(|text| {
                text.trim().trim_end_matches('%').trim().parse::<f64>().ok()
                    .filter(|value| value.is_finite())
                    .map(|value| value / 100.0)
            }),
    )
    .on_hover_text("Distance from screen center toward the dancer's beat target. 0% is screen center; 100% is the dancer's point.");
    ui.checkbox(&mut s.bass_spawn_circle_enabled, "Lock spawn point to circle")
        .on_hover_text("Place the spawn point where the line toward the dancer intersects a circle centered on the screen. The circle radius replaces the percentage distance while locked.");
    ui.add_enabled(
        s.bass_spawn_circle_enabled,
        egui::Slider::new(&mut s.bass_spawn_circle_radius, 0.0..=2048.0)
            .text("Spawn circle radius")
            .suffix(" px")
            .step_by(1.0),
    );
    ui.checkbox(&mut s.show_bass_spawn_point, "Show ring spawn point")
        .on_hover_text("Draw the ring origin, the line toward the dancer, and the spawn circle when its lock is enabled.");
    number(ui, "Bass pitch cutoff", &mut s.bass_cutoff, 0..=128, "");
    number(
        ui,
        "Bass expansion duration",
        &mut s.bass_expansion_beats,
        0.001..=64.0,
        " beats",
    );
    curve_control(
        ui,
        "Bass / drum expansion easing",
        &mut s.bass_expansion_curve,
    );
    number(
        ui,
        "Minimum bass retirement radius",
        &mut s.min_despawn_radius,
        0.0..=8192.0,
        " px",
    );
    curve_control(
        ui,
        "Incoming movement easing",
        &mut s.incoming_movement_curve,
    );
    number(
        ui,
        "Diamond expansion duration",
        &mut s.diamond_expansion_beats,
        0.001..=64.0,
        " beats",
    );
    curve_control(
        ui,
        "Diamond expansion easing",
        &mut s.diamond_expansion_curve,
    );
    number(
        ui,
        "Diamond starting radius",
        &mut s.diamond_start_radius,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Diamond end fraction of width + height",
        &mut s.diamond_end_factor,
        0.001..=4.0,
        "",
    );
    number(
        ui,
        "Diamond edge margin",
        &mut s.diamond_margin,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Outgoing travel duration",
        &mut s.outgoing_duration_beats,
        0.001..=64.0,
        " beats",
    );
    curve_control(ui, "Outgoing growth easing", &mut s.outgoing_growth_curve);
    curve_control(
        ui,
        "Outgoing movement easing",
        &mut s.outgoing_movement_curve,
    );
    ui.checkbox(&mut s.outgoing_nose_past_base, "Push nose past base");
    ui.add_enabled_ui(s.outgoing_nose_past_base, |ui| {
        number(
            ui,
            "Nose depth past base",
            &mut s.outgoing_nose_depth,
            0.0..=50.0,
            " × initial depth",
        );
    });
    number(
        ui,
        "Outgoing starting stroke",
        &mut s.outgoing_start_stroke_width,
        0.5..=40.0,
        " px",
    );
    number(
        ui,
        "Outgoing ending stroke",
        &mut s.outgoing_end_stroke_width,
        0.5..=40.0,
        " px",
    );
    number(
        ui,
        "Triangle base size",
        &mut s.triangle_base_size,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Triangle velocity size",
        &mut s.triangle_velocity_size,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Outgoing base span / window diagonal",
        &mut s.outgoing_end_factor,
        0.001..=4.0,
        "",
    );
    number(
        ui,
        "Outgoing exit margin",
        &mut s.outgoing_edge_margin,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Bass initial fraction of shorter dimension",
        &mut s.bass_start_fraction,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Bass end fraction of diagonal",
        &mut s.bass_end_factor,
        0.001..=4.0,
        "",
    );
    number(
        ui,
        "Circle / heart segments",
        &mut s.circle_resolution,
        3..=2048,
        "",
    );
    number(
        ui,
        "Additional fade stroke margin",
        &mut s.fade_margin,
        0.0..=1024.0,
        " px",
    );
    number(
        ui,
        "Single-track color blend",
        &mut s.fallback_track_blend,
        0.0..=1.0,
        "",
    );
    ui.small("Sizes and easing update live. Durations and bass classification apply to new animation phases.");
}

fn dancer_controls(ui: &mut egui::Ui, s: &mut DancerVisualSettings) {
    ui.checkbox(&mut s.enabled, "Enable dancer")
        .on_hover_text("Show the dancer. Its animation stays in sync while hidden.");
    number(ui, "Minimum height", &mut s.min_height, 0.0..=8192.0, " px");
    number(
        ui,
        "Window height fraction",
        &mut s.height_fraction,
        0.0..=2.0,
        "",
    );
    number(
        ui,
        "Window width fraction",
        &mut s.width_fraction,
        0.0..=2.0,
        "",
    );
    number(
        ui,
        "Bass flash decay",
        &mut s.flash_decay_seconds,
        0.001..=60.0,
        " s",
    );
    number(
        ui,
        "Bass flash minimum strength",
        &mut s.flash_floor,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Bass flash velocity gain",
        &mut s.flash_velocity_gain,
        0.0..=4.0,
        "",
    );
    number(
        ui,
        "Bass flash lightness headroom",
        &mut s.flash_headroom,
        0.0..=1.0,
        "",
    );
    ui.checkbox(&mut s.full_outline, "Full outline");
    ui.small("Flash decay applies to new hits. Outline, fit and brightness update live.");
}

fn color_editor(ui: &mut egui::Ui, label: &str, color: &mut [u8; 3]) {
    ui.push_id(label, |ui| {
        ui.horizontal(|ui| {
            ui.color_edit_button_srgb(color);
            let id = ui.make_persistent_id("hex");
            let current = format!("{:02X}{:02X}{:02X}", color[0], color[1], color[2]);
            let mut hex = if ui.memory(|m| m.has_focus(id)) {
                ui.data(|d| d.get_temp::<String>(id))
                    .unwrap_or_else(|| current.clone())
            } else {
                current
            };
            ui.label("#");
            let response = ui.add(
                egui::TextEdit::singleline(&mut hex)
                    .id(id)
                    .desired_width(75.0)
                    .char_limit(7),
            );
            let digits = hex.strip_prefix('#').unwrap_or(&hex);
            if response.changed()
                && digits.len() == 6
                && let Ok(rgb) = u32::from_str_radix(digits, 16)
            {
                *color = [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8];
            }
            ui.data_mut(|d| d.insert_temp(id, hex));
            response.labelled_by(ui.label(label).id);
        });
    });
}

fn palettes_controls(ui: &mut egui::Ui, s: &mut PaletteSettings) {
    number(
        ui,
        "Minimum palette distance",
        &mut s.minimum_distance,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Note brightness multiplier",
        &mut s.note_brightness_gain,
        0.0..=16.0,
        " ×",
    );
    ui.small("Colors update live. Distance and weights affect the next song's shuffled order.");
    let previous = s.distance_weights;
    for (i, role) in [
        "Primary distance weight",
        "Color 2 distance weight",
        "Color 3 distance weight",
    ]
    .iter()
    .enumerate()
    {
        number(ui, role, &mut s.distance_weights[i], 0.0..=1.0, "");
    }
    if s.distance_weights.iter().sum::<f32>() <= f32::EPSILON {
        s.distance_weights = previous;
    }
    egui::ComboBox::from_label("Initial idle palette")
        .selected_text(s.idle_palette.name())
        .show_ui(ui, |ui| {
            for palette in ScenePalette::ALL {
                ui.selectable_value(&mut s.idle_palette, palette, palette.name());
            }
        });
    for (i, palette) in ScenePalette::ALL.into_iter().enumerate() {
        ui.push_id(i, |ui| {
            ui.collapsing(palette.name(), |ui| {
                for (role, color) in [
                    "Background / dancer",
                    "Color 2 / first track",
                    "Color 3 / last track",
                ]
                .into_iter()
                .zip(&mut s.colors[i])
                {
                    color_editor(ui, role, color);
                }
                if ui.button("Restore palette colors").clicked() {
                    s.colors[i] = PaletteSettings::default().colors[i];
                }
            });
        });
    }
}

fn transitions_controls(ui: &mut egui::Ui, s: &mut TransitionSettings) {
    number(
        ui,
        "Wipe duration",
        &mut s.wipe_beats,
        0.001..=64.0,
        " beats",
    );
    number(
        ui,
        "Growth and fade-in fraction",
        &mut s.cover_fraction,
        0.01..=0.99,
        "",
    );
    number(
        ui,
        "Star inner radius ratio",
        &mut s.inner_radius,
        0.01..=0.99,
        "",
    );
    number(
        ui,
        "Transparent star brightness",
        &mut s.fade_brightness,
        0.0..=16.0,
        " ×",
    );
    number(
        ui,
        "Peak HDR star brightness",
        &mut s.peak_brightness,
        0.0..=16.0,
        " ×",
    );
    number(
        ui,
        "HDR boost opacity threshold",
        &mut s.hdr_boost_start,
        0.0..=0.999,
        "",
    );
    number(ui, "Star points", &mut s.points, 3..=32, "");
    number(
        ui,
        "Star rotation",
        &mut s.rotation_degrees,
        -360.0..=360.0,
        "°",
    );
    number(
        ui,
        "Star coverage margin",
        &mut s.coverage_margin,
        0.0..=8192.0,
        " px",
    );
    curve_control(ui, "Star growth easing", &mut s.growth_curve);
    curve_control(ui, "Star opacity easing", &mut s.fade_curve);
    curve_control(ui, "Star HDR boost easing", &mut s.brightness_curve);
    ui.small(
        "Duration and covering fraction apply when each wipe starts. Appearance updates live.",
    );
}

fn rendering_controls(
    ui: &mut egui::Ui,
    s: &mut RenderingSettings,
    capabilities: &RenderingCapabilities,
) {
    number(
        ui,
        "Bloom threshold",
        &mut s.bloom_threshold,
        0.0..=16.0,
        "",
    );
    number(
        ui,
        "Bloom low-frequency boost",
        &mut s.low_frequency_boost,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Reactive redraw interval",
        &mut s.reactive_interval_ms,
        1.0..=1000.0,
        " ms",
    );
    color_editor(ui, "Background color", &mut s.background_color);
    egui::ComboBox::from_label("Bloom compositing")
        .selected_text(format!("{:?}", s.bloom_mode))
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.bloom_mode, BloomCompositeMode::Additive, "Additive");
            ui.selectable_value(
                &mut s.bloom_mode,
                BloomCompositeMode::EnergyConserving,
                "Energy conserving",
            );
        });
    egui::ComboBox::from_label("Antialiasing")
        .selected_text(format!("{}×", s.msaa.samples()))
        .show_ui(ui, |ui| {
            for &mode in &capabilities.msaa {
                ui.selectable_value(
                    &mut s.msaa,
                    mode,
                    if mode == Msaa::Off {
                        "Off".into()
                    } else {
                        format!("{}× MSAA", mode.samples())
                    },
                );
            }
        });
    egui::ComboBox::from_label("Tone mapping")
        .selected_text(format!("{:?}", s.tonemapping))
        .show_ui(ui, |ui| {
            for mode in [
                Tonemapping::None,
                Tonemapping::Linear,
                Tonemapping::Reinhard,
                Tonemapping::ReinhardLuminance,
                Tonemapping::AcesFitted,
                Tonemapping::AgX,
                Tonemapping::SomewhatBoringDisplayTransform,
                Tonemapping::TonyMcMapface,
                Tonemapping::BlenderFilmic,
                Tonemapping::KhronosPbrNeutral,
            ] {
                ui.selectable_value(&mut s.tonemapping, mode, format!("{mode:?}"));
            }
        });
    for (label, mode) in [
        ("Focused redraw", &mut s.focused_updates),
        ("Unfocused redraw", &mut s.unfocused_updates),
    ] {
        egui::ComboBox::from_label(label)
            .selected_text(format!("{mode:?}"))
            .show_ui(ui, |ui| {
                ui.selectable_value(mode, RedrawPolicy::Continuous, "Continuous");
                ui.selectable_value(mode, RedrawPolicy::Reactive, "Reactive");
            });
    }
    ui.small("Reactive redraws wait for the interval or input. Audio keeps playing.");
    ui.checkbox(&mut s.parallel_schedules, "Parallel frame scheduling");
}

#[cfg(test)]
pub fn show_settings(
    context: &egui::Context,
    panel: &mut SettingsPanel,
    settings: &mut VisualSettings,
) {
    show_settings_with_capabilities(
        context,
        panel,
        settings,
        &RenderingCapabilities::default(),
        None,
        &mut SettingsFile::default(),
    );
}

#[derive(Debug, PartialEq)]
enum TransportAction {
    TogglePause,
    Seek(f64),
}

pub(crate) fn transport(ui: &mut egui::Ui, player: &mut MusicPlayer) {
    match transport_controls(ui, player.progress()) {
        Some(TransportAction::TogglePause) => player.toggle_pause(),
        Some(TransportAction::Seek(seconds)) => player.seek_to(seconds),
        None => {}
    }
}

fn transport_controls(
    ui: &mut egui::Ui,
    progress: Option<PlaybackProgress>,
) -> Option<TransportAction> {
    let mut action = None;
    ui.add_enabled_ui(progress.is_some(), |ui| {
        let progress = progress.unwrap_or(PlaybackProgress {
            position: 0.0,
            duration: 0.0,
            playing: false,
        });
        let mut position = progress.position;
        ui.horizontal(|ui| {
            if ui
                .button(if progress.playing { "Pause" } else { "Play" })
                .clicked()
            {
                action = Some(TransportAction::TogglePause);
            }
            if ui
                .add(
                    egui::Slider::new(&mut position, 0.0..=progress.duration.max(f64::EPSILON))
                        .text("Position")
                        .show_value(false),
                )
                .on_hover_text("Seek within the song. Paused playback stays paused.")
                .changed()
            {
                action = Some(TransportAction::Seek(position));
            }
            let timestamp = |seconds: f64| {
                let seconds = seconds.max(0.0) as u64;
                format!("{}:{:02}", seconds / 60, seconds % 60)
            };
            ui.label(format!(
                "{} / {}",
                timestamp(position),
                timestamp(progress.duration)
            ));
        });
    });
    action
}
fn shape_stroke_controls(ui: &mut egui::Ui, s: &mut VisualSettings) {
    number(
        ui,
        "Triangle / diamond stroke",
        &mut s.triangle_stroke_width,
        0.5..=20.0,
        " px",
    );
    number(
        ui,
        "Bass / drum minimum stroke",
        &mut s.circle_stroke_width,
        0.5..=20.0,
        " px",
    );
    s.circle_max_stroke_width = s.circle_max_stroke_width.max(s.circle_stroke_width);
    number(
        ui,
        "Bass / drum maximum stroke",
        &mut s.circle_max_stroke_width,
        s.circle_stroke_width..=40.0,
        " px",
    );
    ui.add(
        egui::Slider::new(&mut s.circle_stroke_min_edge_fraction, 0.01..=1.0)
            .text("Minimum stroke reached by")
            .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
    )
    .on_hover_text(
        "Percentage of travel from the ring's starting size to half the shorter window dimension.",
    );
    ui.small("Rings start at the maximum width and thin linearly as they expand. Later notes do not change their width.");
    ui.add(
        egui::Slider::new(&mut s.circle_fade_start, 0.0..=s.circle_fade_end - 0.05)
            .text("Fade begins")
            .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
    );
    ui.add(
        egui::Slider::new(&mut s.circle_fade_end, s.circle_fade_start + 0.05..=1.0)
            .text("Fade gone by")
            .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
    );
    ui.small("Fade fractions follow the nearest window edge, accounting for stroke width. Minimum radius and edge contact can extend the fade.");
}

impl VisualSettings {
    pub fn playback_speed(&self) -> f64 {
        if self.playback_speed.is_finite() {
            self.playback_speed.clamp(0.25, 2.0)
        } else {
            1.0
        }
    }

    fn reset_category(&mut self, category: SettingsCategory) {
        let defaults = Self::default();
        match category {
            SettingsCategory::General => {
                self.start_songs_paused = defaults.start_songs_paused;
                self.playback_speed = defaults.playback_speed;
                self.clock_correction_seconds = defaults.clock_correction_seconds;
                self.smoothing_frame_limit = defaults.smoothing_frame_limit;
            }
            SettingsCategory::Background => self.background = defaults.background,
            SettingsCategory::Shapes => {
                self.shapes = defaults.shapes;
                self.triangle_stroke_width = defaults.triangle_stroke_width;
                self.circle_stroke_width = defaults.circle_stroke_width;
                self.circle_max_stroke_width = defaults.circle_max_stroke_width;
                self.circle_stroke_min_edge_fraction = defaults.circle_stroke_min_edge_fraction;
                self.circle_fade_start = defaults.circle_fade_start;
                self.circle_fade_end = defaults.circle_fade_end;
            }
            SettingsCategory::Dancer => {
                self.dancer = defaults.dancer;
                self.dancer_stroke_width = defaults.dancer_stroke_width;
            }
            SettingsCategory::Palettes => self.palettes = defaults.palettes,
            SettingsCategory::Transitions => self.transitions = defaults.transitions,
            SettingsCategory::Rendering => {
                self.rendering = defaults.rendering;
                self.bloom_amount = defaults.bloom_amount;
            }
        }
    }
}

#[cfg(test)]
fn show_settings_with_capabilities(
    context: &egui::Context,
    panel: &mut SettingsPanel,
    settings: &mut VisualSettings,
    capabilities: &RenderingCapabilities,
    progress: Option<PlaybackProgress>,
    file: &mut SettingsFile,
) -> Option<TransportAction> {
    let mut action = None;
    egui::Window::new("Settings")
        .open(&mut panel.open)
        .resizable(true)
        .default_width(660.0)
        .default_height(520.0)
        .min_size(egui::vec2(480.0, 300.0))
        .show(context, |ui| {
            if panel.category == SettingsCategory::General {
                action = transport_controls(ui, progress);
            }
            settings_contents(ui, &mut panel.category, settings, capabilities, file);
        });
    action
}

fn settings_contents(
    ui: &mut egui::Ui,
    category: &mut SettingsCategory,
    settings: &mut VisualSettings,
    capabilities: &RenderingCapabilities,
    file: &mut SettingsFile,
) {
    ui.horizontal_wrapped(|ui| {
        for option in SettingsCategory::ALL {
            ui.selectable_value(category, option, option.label());
        }
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt(*category)
        .max_height((ui.available_height() - 80.0).max(120.0))
        .show(ui, |ui| match *category {
            SettingsCategory::General => {
                ui.add(
                    egui::Slider::new(&mut settings.playback_speed, 0.25..=2.0)
                        .text("Playback speed")
                        .suffix("×")
                        .fixed_decimals(2)
                        .step_by(0.01),
                );
                ui.small("Applies live. Speed and pitch change together; 1.00× is normal.");
                ui.separator();
                ui.checkbox(&mut settings.start_songs_paused, "Start songs paused");
                ui.small("Applies to the next song loaded. Press Space to play or pause.");
                ui.separator();
                number(
                    ui,
                    "Shared clock correction scale",
                    &mut settings.clock_correction_seconds,
                    0.001..=10.0,
                    " s",
                );
                number(
                    ui,
                    "Direct catch-up frame threshold",
                    &mut settings.smoothing_frame_limit,
                    0.001..=10.0,
                    " s",
                );
            }
            SettingsCategory::Background => background_controls(ui, &mut settings.background),
            SettingsCategory::Shapes => {
                shape_stroke_controls(ui, settings);
                ui.separator();
                shapes_controls(ui, &mut settings.shapes);
            }
            SettingsCategory::Dancer => {
                number(
                    ui,
                    "Outline stroke width",
                    &mut settings.dancer_stroke_width,
                    0.5..=20.0,
                    " px",
                );
                dancer_controls(ui, &mut settings.dancer);
            }
            SettingsCategory::Palettes => palettes_controls(ui, &mut settings.palettes),
            SettingsCategory::Transitions => transitions_controls(ui, &mut settings.transitions),
            SettingsCategory::Rendering => {
                ui.add(
                    egui::Slider::new(&mut settings.bloom_amount, 0.0..=1.0)
                        .text("Bloom amount")
                        .custom_formatter(|n, _| format!("{:.0}%", n * 100.0)),
                );
                rendering_controls(ui, &mut settings.rendering, capabilities);
            }
        });
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if ui.button("Reset category").clicked() {
            settings.reset_category(*category);
        }
        if ui.button("Reset all settings").clicked() {
            *settings = VisualSettings::default();
        }
        if ui
            .add_enabled(!file.is_saving(), egui::Button::new("Save settings"))
            .on_hover_text(file.save_tooltip())
            .clicked()
        {
            file.save(settings.clone());
        }
    });
    file.show_status(ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        panel: &mut SettingsPanel,
        settings: &mut VisualSettings,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 1000.0),
            )),
            events,
            ..default()
        });
        show_settings(ctx, panel, settings);
        let mut output = ctx.end_pass();
        output.textures_delta.clear();
        output
    }
    fn text_position(shapes: &[egui::epaint::ClippedShape], text: &str) -> egui::Pos2 {
        fn find(shape: &egui::Shape, wanted: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == wanted => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, wanted)),
                _ => None,
            }
        }
        shapes
            .iter()
            .find_map(|shape| find(&shape.shape, text))
            .unwrap_or_else(|| panic!("missing visible control {text}"))
    }
    fn click(
        ctx: &egui::Context,
        panel: &mut SettingsPanel,
        settings: &mut VisualSettings,
        pos: egui::Pos2,
    ) {
        for pressed in [true, false] {
            frame(
                ctx,
                panel,
                settings,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn category_reset_restores_shape_controls_and_keeps_other_categories() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut panel = SettingsPanel {
            open: true,
            category: SettingsCategory::Shapes,
        };
        let mut settings = VisualSettings {
            triangle_stroke_width: 7.0,
            circle_stroke_width: 5.0,
            circle_max_stroke_width: 25.0,
            circle_stroke_min_edge_fraction: 0.6,
            ..default()
        };
        settings.background.duration_scale = 3.0;
        settings.shapes.bass_expansion_curve = MotionCurve::Linear;
        settings.shapes.min_despawn_radius = 440.0;
        settings.shapes.bass_end_factor = 0.8;
        settings.shapes.bass_spawn_fraction = 0.0;
        settings.shapes.bass_spawn_circle_enabled = true;
        settings.shapes.bass_spawn_circle_radius = 240.0;
        settings.shapes.show_bass_spawn_point = true;
        settings.shapes.fade_margin = 20.0;
        settings.shapes.outgoing_growth_curve = MotionCurve::QuadraticIn;
        settings.shapes.incoming_movement_curve = MotionCurve::QuadraticIn;
        settings.shapes.outgoing_movement_curve = MotionCurve::CubicOut;
        settings.shapes.outgoing_nose_past_base = true;
        settings.shapes.outgoing_nose_depth = 1.5;
        settings.shapes.outgoing_start_stroke_width = 16.0;
        settings.shapes.outgoing_end_stroke_width = 4.0;
        for _ in 0..3 {
            frame(&ctx, &mut panel, &mut settings, vec![]);
        }
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Enable triangles"),
        );
        assert!(!settings.shapes.triangles_enabled);
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Enable outgoing triangles"),
        );
        assert!(!settings.shapes.outgoing_enabled);
        assert!(!settings.shapes.diamonds_enabled);
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Enable diamonds"),
        );
        assert!(settings.shapes.diamonds_enabled);
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Reset category"),
        );
        assert!(settings.shapes.triangles_enabled);
        assert!(settings.shapes.outgoing_enabled);
        assert!(!settings.shapes.diamonds_enabled);
        assert_eq!(
            settings.shapes.bass_expansion_curve,
            MotionCurve::CircularOut
        );
        assert_eq!(
            settings.shapes.outgoing_movement_curve,
            MotionCurve::CircularOut
        );
        assert_eq!(
            settings.triangle_stroke_width,
            VisualSettings::default().triangle_stroke_width
        );
        assert_eq!(settings.shapes, ShapeSettings::default());
        assert_eq!(
            settings.circle_stroke_width,
            VisualSettings::default().circle_stroke_width
        );
        assert_eq!(
            settings.circle_max_stroke_width,
            VisualSettings::default().circle_max_stroke_width
        );
        assert_eq!(settings.circle_stroke_min_edge_fraction, 1.0);
        assert_eq!(settings.circle_fade_end, 0.95);
        assert_eq!(settings.background.duration_scale, 3.0);
    }

    #[test]
    fn drawing_every_settings_category_keeps_the_values_unchanged() {
        let ctx = egui::Context::default();
        let mut panel = SettingsPanel {
            open: true,
            ..default()
        };
        let mut settings = VisualSettings::default();
        let original = settings.clone();
        for category in SettingsCategory::ALL {
            panel.category = category;
            for _ in 0..3 {
                frame(&ctx, &mut panel, &mut settings, vec![]);
            }
            assert!(
                settings == original,
                "drawing {} changed a value",
                category.label()
            );
        }
    }

    #[test]
    fn transport_controls_seek_and_toggle_next_to_the_position_above_speed() {
        fn run(
            ctx: &egui::Context,
            progress: Option<PlaybackProgress>,
            events: Vec<egui::Event>,
        ) -> (egui::FullOutput, Option<TransportAction>) {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 1000.0),
                )),
                events,
                ..default()
            });
            let action = show_settings_with_capabilities(
                ctx,
                &mut SettingsPanel {
                    open: true,
                    category: SettingsCategory::General,
                },
                &mut VisualSettings::default(),
                &RenderingCapabilities::default(),
                progress,
                &mut SettingsFile::default(),
            );
            let mut output = ctx.end_pass();
            output.textures_delta.clear();
            (output, action)
        }
        fn rail(shape: &egui::Shape, y: f32) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Rect(rect)
                    if rect.rect.width() >= 80.0
                        && rect.rect.height() <= 10.0
                        && (rect.rect.center().y - y).abs() < 4.0 =>
                {
                    Some(rect.rect)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| rail(s, y)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let progress = PlaybackProgress {
            position: 25.0,
            duration: 100.0,
            playing: true,
        };
        let playing = Some(progress);
        for _ in 0..3 {
            run(&ctx, playing, vec![]);
        }
        let (output, action) = run(&ctx, playing, vec![]);
        assert!(action.is_none());
        let position = text_position(&output.shapes, "Position");
        let button = text_position(&output.shapes, "Pause");
        assert!((button.y - position.y).abs() < 2.0);
        assert!(position.y < text_position(&output.shapes, "Playback speed").y);
        text_position(&output.shapes, "0:25 / 1:40");
        let track = output
            .shapes
            .iter()
            .find_map(|s| rail(&s.shape, position.y))
            .unwrap();
        let click = |pos, progress| {
            let mut actions = Vec::new();
            for pressed in [true, false] {
                let (_, action) = run(
                    &ctx,
                    progress,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
                if let Some(action) = action {
                    actions.push(action);
                }
            }
            actions
        };
        assert_eq!(click(button, playing), [TransportAction::TogglePause]);
        let actions = click(
            egui::pos2(track.left() + track.width() * 0.8, track.center().y),
            playing,
        );
        assert!(actions.iter().any(
            |a| matches!(a, TransportAction::Seek(seconds) if *seconds > 70.0 && *seconds < 90.0)
        ));
        let paused = Some(PlaybackProgress {
            playing: false,
            ..progress
        });
        let (output, _) = run(&ctx, paused, vec![]);
        let play = text_position(&output.shapes, "Play");
        assert_eq!(click(play, paused), [TransportAction::TogglePause]);
        run(&ctx, None, vec![]);
        assert!(click(play, None).is_empty());
        assert!(click(track.center(), None).is_empty());
    }

    #[test]
    fn playback_slider_changes_speed_and_category_reset_preserves_other_settings() {
        fn track(shape: &egui::Shape, y: f32) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Rect(rect)
                    if rect.rect.width() >= 80.0
                        && rect.rect.height() <= 10.0
                        && (rect.rect.center().y - y).abs() < 4.0 =>
                {
                    Some(rect.rect)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| track(s, y)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut panel = SettingsPanel {
            open: true,
            category: SettingsCategory::General,
        };
        let mut settings = VisualSettings::default();
        settings.background.duration_scale = 3.0;
        settings.start_songs_paused = true;
        for _ in 0..3 {
            frame(&ctx, &mut panel, &mut settings, vec![]);
        }
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        let label = text_position(&output.shapes, "Playback speed");
        let rail = output
            .shapes
            .iter()
            .find_map(|s| track(&s.shape, label.y))
            .expect("visible speed slider");
        click(
            &ctx,
            &mut panel,
            &mut settings,
            egui::pos2(rail.left() + rail.width() * 0.9, rail.center().y),
        );
        assert!(settings.playback_speed > 1.0 && settings.playback_speed <= 2.0);
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Reset category"),
        );
        assert_eq!(settings.playback_speed, 1.0);
        assert!(!settings.start_songs_paused);
        assert_eq!(settings.background.duration_scale, 3.0);
    }

    #[test]
    fn playback_speed_sanitizes_nonfinite_and_out_of_range_values() {
        for (input, expected) in [
            (f64::NAN, 1.0),
            (f64::INFINITY, 1.0),
            (-1.0, 0.25),
            (0.0, 0.25),
            (0.5, 0.5),
            (1.0, 1.0),
            (4.0, 2.0),
        ] {
            let settings = VisualSettings {
                playback_speed: input,
                ..default()
            };
            assert_eq!(settings.playback_speed(), expected);
        }
    }

    #[test]
    fn the_bloom_threshold_control_displays_its_actual_precision() {
        fn shows_threshold(shape: &egui::Shape) -> bool {
            match shape {
                egui::Shape::Text(text) => text
                    .galley
                    .text()
                    .parse::<f64>()
                    .is_ok_and(|n| (n - 0.0001).abs() < 1e-10),
                egui::Shape::Vec(shapes) => shapes.iter().any(shows_threshold),
                _ => false,
            }
        }
        let ctx = egui::Context::default();
        let mut panel = SettingsPanel {
            open: true,
            category: SettingsCategory::Rendering,
        };
        let mut settings = VisualSettings::default();
        for _ in 0..3 {
            frame(&ctx, &mut panel, &mut settings, vec![]);
        }
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        assert!(output.shapes.iter().any(|s| shows_threshold(&s.shape)));
    }

    #[test]
    fn palette_hex_input_accepts_pasted_colors_with_a_hash_prefix() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut panel = SettingsPanel {
            open: true,
            category: SettingsCategory::Palettes,
        };
        let mut settings = VisualSettings::default();
        for _ in 0..3 {
            frame(&ctx, &mut panel, &mut settings, vec![]);
        }
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Aurora"),
        );
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "5CFFD1"),
        );
        let modifiers = egui::Modifiers {
            ctrl: true,
            command: true,
            ..egui::Modifiers::NONE
        };
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut panel,
                &mut settings,
                vec![egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }],
            );
        }
        frame(
            &ctx,
            &mut panel,
            &mut settings,
            vec![egui::Event::Text("#112233".into())],
        );
        assert_eq!(settings.palettes.colors[1][0], [17, 34, 51]);
    }

    #[test]
    fn background_control_drags_change_settings_and_global_reset_restores_all_groups() {
        fn input_position(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + egui::vec2(-16.0, text.galley.size().y * 0.5))
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| input_position(s, label)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| style.animation_time = 0.0);
        let mut panel = SettingsPanel {
            open: true,
            category: SettingsCategory::Background,
        };
        let mut settings = VisualSettings::default();
        for _ in 0..3 {
            frame(&ctx, &mut panel, &mut settings, vec![]);
        }
        for label in [
            "Minimum note duration",
            "Travel duration multiplier",
            "Fade-out duration",
            "Overlap brightness boost",
            "Edge brightness boost",
            "Edge brightness coverage",
        ] {
            let before = settings.background.clone();
            let output = frame(&ctx, &mut panel, &mut settings, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|s| input_position(&s.shape, label))
                .unwrap();
            frame(
                &ctx,
                &mut panel,
                &mut settings,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            let end = pos + egui::vec2(100.0, 0.0);
            frame(
                &ctx,
                &mut panel,
                &mut settings,
                vec![egui::Event::PointerMoved(end)],
            );
            frame(
                &ctx,
                &mut panel,
                &mut settings,
                vec![egui::Event::PointerButton {
                    pos: end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            match label {
                "Minimum note duration" => {
                    assert!(settings.background.min_note_seconds > before.min_note_seconds)
                }
                "Travel duration multiplier" => {
                    assert!(settings.background.duration_scale > before.duration_scale)
                }
                "Fade-out duration" => assert!(settings.background.fade_beats > before.fade_beats),
                "Overlap brightness boost" => {
                    assert!(settings.background.overlap_lightness > before.overlap_lightness)
                }
                "Edge brightness boost" => {
                    assert!(settings.background.edge_lightness > before.edge_lightness)
                }
                _ => assert!(settings.background.edge_coverage > before.edge_coverage),
            }
        }
        settings.background.movement_curve = MotionCurve::Linear;
        settings.shapes.diamonds_enabled = true;
        settings.dancer.full_outline = true;
        settings.palettes.colors[0][0] = [255, 0, 0];
        settings.rendering.msaa = Msaa::Off;
        let output = frame(&ctx, &mut panel, &mut settings, vec![]);
        click(
            &ctx,
            &mut panel,
            &mut settings,
            text_position(&output.shapes, "Reset all settings"),
        );
        assert!(settings == VisualSettings::default());
    }
}
