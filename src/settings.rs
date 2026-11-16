use crate::scene_theme::ScenePalette;
use bevy::{
    core_pipeline::tonemapping::Tonemapping, post_process::bloom::BloomCompositeMode,
    window::PresentMode, winit::UpdateMode,
};
use bevy::{ecs::system::SystemParam, prelude::*};
use bevy_egui::egui;

pub struct VisualSettingsPlugin;

impl Plugin for VisualSettingsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VisualSettings>()
            .init_resource::<SettingsPanel>()
            .init_resource::<RenderingCapabilities>();
    }
}

#[derive(Resource, Clone, PartialEq)]
pub struct VisualSettings {
    pub start_songs_paused: bool,
    pub bloom_amount: f32,
    pub lasers: LaserSettings,
    pub rendering: RenderingSettings,
    pub transitions: TransitionSettings,
    pub palettes: PaletteSettings,
    pub dancer: DancerVisualSettings,
    pub shapes: ShapeSettings,
    pub background: BackgroundSettings,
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
            lasers: LaserSettings::default(),
            rendering: RenderingSettings::default(),
            transitions: TransitionSettings::default(),
            palettes: PaletteSettings::default(),
            dancer: DancerVisualSettings::default(),
            shapes: ShapeSettings::default(),
            background: BackgroundSettings::default(),
            triangle_stroke_width: 2.5,
            circle_stroke_width: 2.5,
            dancer_stroke_width: 2.5,
            circle_max_stroke_width: 14.0,
            circle_fade_start: 0.75,
            circle_fade_end: 0.95,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionCurve {
    Linear,
    SmoothStep,
    QuadraticIn,
    QuadraticOut,
    QuadraticInOut,
    CubicIn,
    CubicOut,
    CubicInOut,
    QuarticIn,
    QuarticOut,
    QuarticInOut,
    QuinticIn,
    QuinticOut,
    QuinticInOut,
    SineIn,
    SineOut,
    SineInOut,
    CircularIn,
    CircularOut,
    CircularInOut,
    ExponentialIn,
    ExponentialOut,
    ExponentialInOut,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Automatic,
    Landscape,
    Portrait,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundSettings {
    pub attack_seconds: f64,
    pub attack_fraction: f64,
    pub lifetime_beats: f64,
    pub lightness_baseline: f32,
    pub reference_octave: f32,
    pub layout: LayoutMode,
    pub portrait_ratio: f32,
}
impl Default for BackgroundSettings {
    fn default() -> Self {
        Self {
            attack_seconds: 0.02,
            attack_fraction: 0.1,
            lifetime_beats: 1.0,
            lightness_baseline: 0.4,
            reference_octave: 6.0,
            layout: LayoutMode::Automatic,
            portrait_ratio: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeSettings {
    pub bass_cutoff: u8,
    pub bass_expansion_beats: f64,
    pub min_despawn_radius: f32,
    pub stroke_reaction_beats: f64,
    pub diamond_expansion_beats: f64,
    pub stroke_decay_beats: f64,
    pub expansion_curve: MotionCurve,
    pub triangle_base_size: f32,
    pub triangle_velocity_size: f32,
    pub diamond_start_radius: f32,
    pub diamond_end_factor: f32,
    pub diamond_margin: f32,
    pub bass_start_fraction: f32,
    pub bass_end_factor: f32,
    pub circle_resolution: usize,
    pub drum_base_sides: usize,
    pub stroke_floor: f32,
    pub stroke_velocity_gain: f32,
    pub stroke_energy_cap: f32,
    pub fade_margin: f32,
    pub fallback_pitch_blend: f32,
}
impl Default for ShapeSettings {
    fn default() -> Self {
        Self {
            bass_cutoff: 48,
            bass_expansion_beats: 6.3,
            min_despawn_radius: 300.0,
            stroke_reaction_beats: 2.2,
            diamond_expansion_beats: 3.4,
            stroke_decay_beats: 0.5,
            expansion_curve: MotionCurve::CircularOut,
            triangle_base_size: 18.0,
            triangle_velocity_size: 16.0,
            diamond_start_radius: 16.0,
            diamond_end_factor: 0.5,
            diamond_margin: 24.0,
            bass_start_fraction: 0.095,
            bass_end_factor: 0.5,
            circle_resolution: 256,
            drum_base_sides: 3,
            stroke_floor: 0.3,
            stroke_velocity_gain: 0.7,
            stroke_energy_cap: 1.0,
            fade_margin: 2.0,
            fallback_pitch_blend: 0.5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DancerVisualSettings {
    pub full_outline: bool,
    pub min_height: f32,
    pub height_fraction: f32,
    pub width_fraction: f32,
    pub flash_decay_seconds: f32,
    pub flash_floor: f32,
    pub flash_velocity_gain: f32,
    pub flash_headroom: f32,
    pub clock_correction_seconds: f64,
    pub smoothing_frame_limit: f64,
}
impl Default for DancerVisualSettings {
    fn default() -> Self {
        Self {
            full_outline: false,
            min_height: 400.0,
            height_fraction: 0.72,
            width_fraction: 0.86,
            flash_decay_seconds: 0.23,
            flash_floor: 0.3,
            flash_velocity_gain: 0.7,
            flash_headroom: 0.8,
            clock_correction_seconds: 0.08,
            smoothing_frame_limit: 0.1,
        }
    }
}

const DEFAULT_PALETTE_COLORS: [[[u8; 3]; 3]; 10] = [
    [[0, 229, 255], [255, 79, 163], [255, 209, 102]],
    [[92, 255, 209], [179, 136, 255], [255, 125, 125]],
    [[197, 255, 61], [170, 119, 255], [77, 202, 255]],
    [[255, 150, 61], [255, 92, 147], [153, 149, 255]],
    [[255, 77, 94], [86, 245, 140], [92, 157, 255]],
    [[50, 230, 196], [255, 155, 84], [225, 140, 255]],
    [[64, 232, 160], [102, 159, 255], [255, 204, 102]],
    [[255, 142, 212], [118, 228, 255], [255, 240, 128]],
    [[189, 155, 255], [140, 242, 255], [255, 179, 138]],
    [[255, 90, 79], [71, 222, 255], [255, 241, 206]],
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteSettings {
    pub colors: [[[u8; 3]; 3]; 10],
    pub minimum_distance: f32,
    pub distance_weights: [f32; 3],
    pub idle_palette: ScenePalette,
    pub note_brightness_gain: f32,
}
impl Default for PaletteSettings {
    fn default() -> Self {
        Self {
            colors: DEFAULT_PALETTE_COLORS,
            minimum_distance: 0.22,
            distance_weights: [0.5, 0.25, 0.25],
            idle_palette: ScenePalette::Neon,
            note_brightness_gain: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSettings {
    pub wipe_beats: f64,
    pub cover_fraction: f64,
    pub inner_radius: f32,
    pub fade_brightness: f32,
    pub peak_brightness: f32,
    pub hdr_boost_start: f32,
    pub points: u32,
    pub rotation_degrees: f32,
    pub coverage_margin: f32,
    pub growth_curve: MotionCurve,
    pub fade_curve: MotionCurve,
    pub brightness_curve: MotionCurve,
}
impl Default for TransitionSettings {
    fn default() -> Self {
        Self {
            wipe_beats: 2.0,
            cover_fraction: 0.55,
            inner_radius: 0.45,
            fade_brightness: 0.5,
            peak_brightness: 4.0,
            hdr_boost_start: 0.9,
            points: 5,
            rotation_degrees: 90.0,
            coverage_margin: 64.0,
            growth_curve: MotionCurve::CubicInOut,
            fade_curve: MotionCurve::SmoothStep,
            brightness_curve: MotionCurve::SmoothStep,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedrawPolicy {
    Continuous,
    Reactive,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderingSettings {
    pub bloom_threshold: f32,
    pub low_frequency_boost: f32,
    pub bloom_mode: BloomCompositeMode,
    pub msaa: Msaa,
    pub tonemapping: Tonemapping,
    pub background_color: [u8; 3],
    pub present_mode: PresentMode,
    pub focused_updates: RedrawPolicy,
    pub unfocused_updates: RedrawPolicy,
    pub reactive_interval_ms: f64,
    pub parallel_schedules: bool,
}
impl Default for RenderingSettings {
    fn default() -> Self {
        Self {
            bloom_threshold: 0.0001,
            low_frequency_boost: 0.0,
            bloom_mode: BloomCompositeMode::Additive,
            msaa: Msaa::Sample4,
            tonemapping: Tonemapping::None,
            background_color: [0, 0, 0],
            present_mode: PresentMode::AutoNoVsync,
            focused_updates: RedrawPolicy::Continuous,
            unfocused_updates: RedrawPolicy::Continuous,
            reactive_interval_ms: 1000.0 / 60.0,
            parallel_schedules: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaserSettings {
    pub lightness_boost: f32,
    pub min_note_seconds: f64,
    pub duration_scale: f64,
    pub length: f32,
    pub width: f32,
    pub direction_split: u8,
    pub tail_fraction: f32,
    pub edge_softness: f32,
}

impl Default for LaserSettings {
    fn default() -> Self {
        Self {
            lightness_boost: 0.2,
            min_note_seconds: 0.1,
            duration_scale: 1.0,
            length: 75.0,
            width: 10.0,
            direction_split: 6,
            tail_fraction: 0.35,
            edge_softness: 0.5,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SettingsCategory {
    #[default]
    General,
    Rendering,
    Transitions,
    Palettes,
    Dancer,
    Shapes,
    Background,
    Lasers,
}

impl SettingsCategory {
    const ALL: [Self; 8] = [
        Self::General,
        Self::Rendering,
        Self::Transitions,
        Self::Palettes,
        Self::Dancer,
        Self::Shapes,
        Self::Background,
        Self::Lasers,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::General => "Playback and strokes",
            Self::Rendering => "Rendering",
            Self::Transitions => "Transitions",
            Self::Palettes => "Palettes",
            Self::Dancer => "Dancer",
            Self::Shapes => "Note shapes",
            Self::Background => "Background",
            Self::Lasers => "Lasers",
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
}

impl SettingsUi<'_> {
    pub fn show(&mut self, context: &egui::Context) {
        let mut values = self.values.clone();
        show_settings_with_capabilities(context, &mut self.panel, &mut values, &self.capabilities);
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
                    .speed(if N::INTEGRAL { 1.0 } else { 0.1 })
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
    ui.small("Appearance updates live. Envelope timing applies to new flashes.");
    number(
        ui,
        "Peak lightness at reference octave",
        &mut s.lightness_baseline,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Reference octave (one-based)",
        &mut s.reference_octave,
        1.0..=11.0,
        "",
    );
    number(
        ui,
        "Attack duration",
        &mut s.attack_seconds,
        0.0..=60.0,
        " s",
    );
    number(
        ui,
        "Maximum attack fraction of a beat",
        &mut s.attack_fraction,
        0.0..=0.99,
        "",
    );
    number(
        ui,
        "Flash lifetime",
        &mut s.lifetime_beats,
        0.001..=64.0,
        " beats",
    );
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

fn shapes_controls(ui: &mut egui::Ui, s: &mut ShapeSettings) {
    number(ui, "Bass pitch cutoff", &mut s.bass_cutoff, 0..=128, "");
    number(
        ui,
        "Bass expansion duration",
        &mut s.bass_expansion_beats,
        0.001..=64.0,
        " beats",
    );
    number(
        ui,
        "Minimum bass retirement radius",
        &mut s.min_despawn_radius,
        0.0..=8192.0,
        " px",
    );
    number(
        ui,
        "Stroke reaction lifetime",
        &mut s.stroke_reaction_beats,
        0.001..=64.0,
        " beats",
    );
    number(
        ui,
        "Diamond expansion duration",
        &mut s.diamond_expansion_beats,
        0.001..=64.0,
        " beats",
    );
    number(
        ui,
        "Stroke decay scale",
        &mut s.stroke_decay_beats,
        0.001..=64.0,
        " beats",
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
        "Circle segments",
        &mut s.circle_resolution,
        3..=2048,
        "",
    );
    number(
        ui,
        "Lowest drum pitch sides",
        &mut s.drum_base_sides,
        3..=32,
        "",
    );
    number(
        ui,
        "Stroke impulse minimum strength",
        &mut s.stroke_floor,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Stroke impulse velocity gain",
        &mut s.stroke_velocity_gain,
        0.0..=4.0,
        "",
    );
    number(
        ui,
        "Combined stroke impulse cap",
        &mut s.stroke_energy_cap,
        0.0..=1.0,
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
        "Empty or single-pitch region color blend",
        &mut s.fallback_pitch_blend,
        0.0..=1.0,
        "",
    );
    curve_control(ui, "Expansion easing", &mut s.expansion_curve);
    ui.small("Sizes and easing update live. Durations and bass classification apply to new animation phases.");
}

fn dancer_controls(ui: &mut egui::Ui, s: &mut DancerVisualSettings) {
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
    number(
        ui,
        "Audio clock smoothing scale",
        &mut s.clock_correction_seconds,
        0.001..=10.0,
        " s",
    );
    number(
        ui,
        "Direct catch-up frame threshold",
        &mut s.smoothing_frame_limit,
        0.001..=10.0,
        " s",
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
                    .char_limit(6),
            );
            if response.changed()
                && hex.len() == 6
                && let Ok(rgb) = u32::from_str_radix(&hex, 16)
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
        "Low-note distance weight",
        "High-note distance weight",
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
                for (role, color) in ["Background / dancer", "Low note", "High note"]
                    .into_iter()
                    .zip(&mut s.colors[i])
                {
                    color_editor(ui, role, color);
                }
                if ui.button("Restore palette colors").clicked() {
                    s.colors[i] = DEFAULT_PALETTE_COLORS[i];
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
    egui::ComboBox::from_label("Presentation")
        .selected_text(if s.present_mode == PresentMode::AutoNoVsync {
            "Uncapped"
        } else {
            "VSync"
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.present_mode, PresentMode::AutoNoVsync, "Uncapped");
            ui.selectable_value(&mut s.present_mode, PresentMode::AutoVsync, "VSync");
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

fn laser_controls(ui: &mut egui::Ui, settings: &mut LaserSettings) {
    ui.small(
        "Appearance updates live. Travel duration and the note threshold apply to new lasers.",
    );
    number(
        ui,
        "Laser length",
        &mut settings.length,
        0.001..=8192.0,
        " px",
    );
    number(
        ui,
        "Laser thickness",
        &mut settings.width,
        0.001..=256.0,
        " px",
    );
    number(
        ui,
        "Lightness boost",
        &mut settings.lightness_boost,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Minimum note duration",
        &mut settings.min_note_seconds,
        0.0..=60.0,
        " s",
    );
    number(
        ui,
        "Travel duration multiplier",
        &mut settings.duration_scale,
        0.001..=64.0,
        " ×",
    );
    number(
        ui,
        "Increasing-direction pitch classes",
        &mut settings.direction_split,
        0..=12,
        "",
    );
    number(
        ui,
        "Tail fade fraction",
        &mut settings.tail_fraction,
        0.0..=1.0,
        "",
    );
    number(
        ui,
        "Edge softness",
        &mut settings.edge_softness,
        0.0..=8.0,
        " px",
    );
}

#[cfg(test)]
pub fn show_settings(
    context: &egui::Context,
    panel: &mut SettingsPanel,
    settings: &mut VisualSettings,
) {
    show_settings_with_capabilities(context, panel, settings, &RenderingCapabilities::default());
}
fn show_settings_with_capabilities(
    context: &egui::Context,
    panel: &mut SettingsPanel,
    settings: &mut VisualSettings,
    capabilities: &RenderingCapabilities,
) {
    egui::Window::new("Settings")
        .open(&mut panel.open)
        .resizable(true)
        .default_width(660.0)
        .default_height(520.0)
        .show(context, |ui| {
            ui.horizontal_wrapped(|ui| {
                for category in SettingsCategory::ALL {
                    ui.selectable_value(&mut panel.category, category, category.label());
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height((ui.available_height() - 45.0).max(120.0)).show(ui, |ui| {
                match panel.category {
                    SettingsCategory::Lasers => laser_controls(ui, &mut settings.lasers),
                    SettingsCategory::Rendering => rendering_controls(ui, &mut settings.rendering, capabilities),
                    SettingsCategory::Transitions => transitions_controls(ui, &mut settings.transitions),
                    SettingsCategory::Palettes => palettes_controls(ui, &mut settings.palettes),
                    SettingsCategory::Dancer => dancer_controls(ui, &mut settings.dancer),
                    SettingsCategory::Shapes => shapes_controls(ui, &mut settings.shapes),
                    SettingsCategory::Background => background_controls(ui, &mut settings.background),
                    SettingsCategory::General => {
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
                    }
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Reset category").clicked() {
                    let defaults = VisualSettings::default();
                    match panel.category {
                        SettingsCategory::Lasers => settings.lasers = defaults.lasers,
                        SettingsCategory::Rendering => settings.rendering = defaults.rendering,
                        SettingsCategory::Transitions => settings.transitions = defaults.transitions,
                        SettingsCategory::Palettes => settings.palettes = defaults.palettes,
                        SettingsCategory::Dancer => settings.dancer = defaults.dancer,
                        SettingsCategory::Shapes => settings.shapes = defaults.shapes,
                        SettingsCategory::Background => settings.background = defaults.background,
                        SettingsCategory::General => {
                            settings.start_songs_paused = defaults.start_songs_paused;
                            settings.bloom_amount = defaults.bloom_amount;
                            settings.triangle_stroke_width = defaults.triangle_stroke_width;
                            settings.circle_stroke_width = defaults.circle_stroke_width;
                            settings.dancer_stroke_width = defaults.dancer_stroke_width;
                            settings.circle_max_stroke_width = defaults.circle_max_stroke_width;
                            settings.circle_fade_start = defaults.circle_fade_start;
                            settings.circle_fade_end = defaults.circle_fade_end;
                        }
                    }
                }
                if ui.button("Reset all settings").clicked() { *settings = VisualSettings::default(); }
                ui.small("Session only");
            });
        });
}
