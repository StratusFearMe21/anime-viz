// Shared by build.rs and the runtime. Keep field and enum definitions here;
// each caller supplies derives appropriate to its compilation context.

use serde::{Deserialize, Serialize};

// The runtime uses serde remote derives for Bevy's native enums. The build
// uses local equivalents that bake to those native enum paths.
rendering_enum!(
    "BloomCompositeMode", bevy::post_process::bloom,
    enum BloomCompositeMode as BloomCompositeModeDef {
        EnergyConserving,
        Additive,
    }
);
rendering_enum!(
    "Msaa", bevy::prelude,
    enum Msaa as MsaaDef {
        Off,
        Sample2,
        Sample4,
        Sample8,
    }
);
rendering_enum!(
    "Tonemapping", bevy::render::view,
    enum Tonemapping as TonemappingDef {
        None,
        Linear,
        Reinhard,
        ReinhardLuminance,
        AcesFitted,
        AgX,
        SomewhatBoringDisplayTransform,
        TonyMcMapface,
        BlenderFilmic,
        KhronosPbrNeutral,
    }
);

settings_type! {
    resource
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    pub struct VisualSettings {
        pub start_songs_paused: bool,
        pub playback_speed: f64,
        pub clock_correction_seconds: f64,
        pub smoothing_frame_limit: f64,
        pub bloom_amount: f32,
        pub rendering: RenderingSettings,
        pub transitions: TransitionSettings,
        pub palettes: PaletteSettings,
        pub dancer: DancerVisualSettings,
        pub shapes: ShapeSettings,
        pub background: BackgroundSettings,
        pub triangle_stroke_width: f32,
        /// Minimum logical-pixel width of expanding bass/drum outlines.
        pub circle_stroke_width: f32,
        pub circle_max_stroke_width: f32,
        /// Fraction of travel from the initial ring radius to the nearest screen edge.
        pub circle_stroke_min_edge_fraction: f32,
        pub dancer_stroke_width: f32,
        /// Fractions of the nearest window-edge distance, with a stroke margin.
        pub circle_fade_start: f32,
        pub circle_fade_end: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum LayoutMode {
        Automatic,
        Landscape,
        Portrait,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum SceneStyle {
        Standard,
        MuTwin,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum RiffMotion { Steps, HorizontalSteps, FollowPhrase, PitchSteps, Spiral, FlyThrough, SpiralJet, PatternStream }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum ChordDisplay { Hidden, ChangePulse, BackgroundTint, SingleLight, IndividualNotes }
}

// Older saved settings used a boolean switch for the two foreground treatments.
fn read_chord_display<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<ChordDisplay, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Setting {
        Display(ChordDisplay),
        GroupChords(bool),
    }
    Ok(match Setting::deserialize(input)? {
        Setting::Display(mode) => mode,
        Setting::GroupChords(true) => ChordDisplay::SingleLight,
        Setting::GroupChords(false) => ChordDisplay::IndividualNotes,
    })
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum DrumSurface { Liquid, Graphic, EchoContours, StrikeMarks }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum MixStrategy { Balanced, Adaptive, RiffFocus, Agreement, PitchChanges, VocalContour, HarmonicRescue, AllEvents, Deduplicate }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SmartMixSettings {
        pub sources: [bool; 5],
        pub strategy: MixStrategy,
        pub match_instruments: bool,
    }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum HeldLight { Classic, Halos, Satellites }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum MuPercussionLayout {
        EdgePulse,
        Corners,
        OrbitNotes,
        Off,
        FollowLights,
        Orbit,
        Bands,
        Lantern,
        Sparks,
        Compass,
    }
}

settings_type! {
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub enum DrumTarget {
        #[default] Kick, Snare, Clap, ClosedHat, OpenHat, Tom, Crash, Ride, Stick, Shaker, Hand, Other, Midi(u8),
    }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct DrumRule {
        pub target: DrumTarget,
        pub placement: Option<MuPercussionLayout>,
        pub surface: Option<DrumSurface>,
        pub level: f32,
    }
}
impl Default for DrumRule {
    fn default() -> Self {
        Self {
            target: DrumTarget::Kick,
            placement: None,
            surface: None,
            level: 1.,
        }
    }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum MuTransition { LiquidBloom, Silk, Star, ColorsOnly }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum MuPaletteMix { ClearAccents, InstrumentColors, FullPalette }
}
settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct MuOptics {
        pub transition: MuTransition,
        pub palette_mix: MuPaletteMix,
        pub backdrop: f32,
        pub accents: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct MuPercussionSettings {
        pub surface: DrumSurface,
        pub layout: MuPercussionLayout,
        pub instruments: std::borrow::Cow<'static, [DrumRule]>,
        pub brightness: f32,
        pub size: f32,
        pub section_response: f32,
        pub kick: f32,
        pub snare: f32,
        pub hats: f32,
        pub other: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct BackgroundSettings {
        pub scene: SceneStyle,
        pub riff_motion: RiffMotion,
        #[serde(alias = "group_chords", deserialize_with = "read_chord_display")]
        pub chord_display: ChordDisplay,
        pub anticipate_drops: bool,
        pub smart_mix: SmartMixSettings,
        pub section_themes: bool,
        pub mu_optics: MuOptics,
        pub held_light: HeldLight,
        pub mu_percussion: MuPercussionSettings,
        pub enabled: bool,
        pub lightness: f32,
        /// Oklab lightness percentage points added per additional overlapping note.
        pub overlap_lightness: f32,
        /// Extra Oklab lightness percentage points at the moving note edges.
        pub edge_lightness: f32,
        /// Percentage of the note covered in total, split between the two short ends.
        pub edge_coverage: f32,
        pub layout: LayoutMode,
        pub portrait_ratio: f32,
        pub min_note_seconds: f64,
        pub duration_scale: f64,
        pub fade_beats: f64,
        pub movement_curve: MotionCurve,
        pub direction_split: u8,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct ShapeSettings {
        pub triangles_enabled: bool,
        pub outgoing_enabled: bool,
        pub diamonds_enabled: bool,
        pub bass_rings_enabled: bool,
        pub bass_spawn_fraction: f32,
        pub bass_spawn_circle_enabled: bool,
        pub bass_spawn_circle_radius: f32,
        pub show_bass_spawn_point: bool,
        pub bass_cutoff: u8,
        pub bass_expansion_beats: f64,
        pub bass_expansion_curve: MotionCurve,
        pub min_despawn_radius: f32,
        pub incoming_movement_curve: MotionCurve,
        pub diamond_expansion_beats: f64,
        pub diamond_expansion_curve: MotionCurve,
        pub diamond_start_radius: f32,
        pub diamond_end_factor: f32,
        pub diamond_margin: f32,
        pub outgoing_duration_beats: f64,
        pub outgoing_growth_curve: MotionCurve,
        pub outgoing_movement_curve: MotionCurve,
        pub outgoing_nose_past_base: bool,
        pub outgoing_nose_depth: f32,
        pub outgoing_start_stroke_width: f32,
        pub outgoing_end_stroke_width: f32,
        pub triangle_base_size: f32,
        pub triangle_velocity_size: f32,
        pub outgoing_end_factor: f32,
        pub outgoing_edge_margin: f32,
        pub bass_start_fraction: f32,
        pub bass_end_factor: f32,
        pub circle_resolution: usize,
        pub fade_margin: f32,
        pub fallback_track_blend: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct DancerVisualSettings {
        pub enabled: bool,
        pub full_outline: bool,
        pub min_height: f32,
        pub height_fraction: f32,
        pub width_fraction: f32,
        pub flash_decay_seconds: f32,
        pub flash_floor: f32,
        pub flash_velocity_gain: f32,
        pub flash_headroom: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct PaletteSettings {
        pub colors: [[[u8; 3]; 3]; 10],
        pub minimum_distance: f32,
        pub distance_weights: [f32; 3],
        pub idle_palette: ScenePalette,
        pub note_brightness_gain: f32,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum RedrawPolicy {
        Continuous,
        Reactive,
    }
}

settings_type! {
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct RenderingSettings {
        pub bloom_threshold: f32,
        pub low_frequency_boost: f32,
        #[serde(with = "BloomCompositeModeDef")]
        pub bloom_mode: BloomCompositeMode,
        #[serde(with = "MsaaDef")]
        pub msaa: Msaa,
        #[serde(with = "TonemappingDef")]
        pub tonemapping: Tonemapping,
        pub background_color: [u8; 3],
        pub focused_updates: RedrawPolicy,
        pub unfocused_updates: RedrawPolicy,
        pub reactive_interval_ms: f64,
        pub parallel_schedules: bool,
    }
}

settings_type! {
    resource
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum ScenePalette {
        Neon,
        Aurora,
        Electric,
        Sunset,
        Arcade,
        Tropical,
        Jewel,
        Candy,
        Cosmic,
        FlameAndIce,
    }
}

pub(super) fn validate(settings: &VisualSettings) -> Result<(), String> {
    // TOML permits nan/inf, and f32 deserialization can also overflow. Reject
    // these before they reach animation math or Duration::from_secs_f64.
    fn finite(value: &toml::Value) -> bool {
        match value {
            toml::Value::Float(value) => value.is_finite(),
            toml::Value::Array(values) => values.iter().all(finite),
            toml::Value::Table(values) => values.values().all(finite),
            _ => true,
        }
    }
    let value = toml::Value::try_from(settings).map_err(|error| error.to_string())?;
    if !finite(&value) {
        return Err("Settings must contain finite numbers".into());
    }
    if !(1.0..=1000.0).contains(&settings.rendering.reactive_interval_ms)
        || !(3..=32).contains(&settings.transitions.points)
        || !(3..=2048).contains(&settings.shapes.circle_resolution)
    {
        return Err(
            "Redraw interval, star points or circle resolution is outside its settings range"
                .into(),
        );
    }
    let optics = settings.background.mu_optics;
    if !(0.0..=1.5).contains(&optics.backdrop) || !(0.25..=2.5).contains(&optics.accents) {
        return Err("Mu twin backdrop or accent brightness is outside its range".into());
    }
    let percussion = &settings.background.mu_percussion;
    let mut targets = std::collections::HashSet::new();
    for rule in percussion.instruments.iter() {
        if !targets.insert(rule.target)
            || matches!(rule.target, DrumTarget::Midi(128..))
            || !(0.0..=2.5).contains(&rule.level)
        {
            return Err("Invalid or duplicate Mu twin percussion instrument setting".into());
        }
    }
    if ![
        percussion.brightness,
        percussion.kick,
        percussion.snare,
        percussion.hats,
        percussion.other,
    ]
    .into_iter()
    .all(|gain| (0.0..=2.5).contains(&gain))
        || !(0.25..=2.5).contains(&percussion.size)
        || !(0.0..=1.0).contains(&percussion.section_response)
    {
        return Err("Mu twin percussion settings are outside their ranges".into());
    }
    Ok(())
}
