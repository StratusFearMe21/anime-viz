//! Draw the whole scene into one HDR intermediate and bloom it before the UI.

use bevy::{
    camera::{
        CameraOutputMode, ClearColorConfig, CompositingSpace, Hdr, MsaaWriteback,
        visibility::RenderLayers,
    },
    core_pipeline::{Core2d, Core2dSystems},
    post_process::bloom::{Bloom, BloomPrefilter},
    prelude::*,
    render::{
        RenderApp,
        render_resource::{
            BlendState, LoadOp, Operations, RenderPassColorAttachment, RenderPassDescriptor,
            StoreOp,
        },
        renderer::{RenderContext, RenderGraph, RenderGraphSystems},
        view::{ExtractedWindow, Tonemapping},
    },
};
use bevy_egui::{EguiGlobalSettings, PrimaryEguiContext};

use crate::{
    mu_twin::MU_TWIN_LAYER,
    settings::{RenderingCapabilities, RenderingSettings, SceneStyle, VisualSettings},
};
use bevy::{
    core_pipeline::core_2d::CORE_2D_DEPTH_FORMAT, render::renderer::RenderAdapter,
    winit::WinitSettings,
};

pub struct SceneBloomPlugin;

impl Plugin for SceneBloomPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RenderingCapabilities>()
            .add_systems(Startup, (detect_capabilities, setup_camera).chain())
            .add_systems(Update, (apply_bloom_amount, apply_scene_layers));

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            // Without Bevy UI, egui only orders itself after the main pass.
            // Finish bloom and tone mapping before drawing the crisp toolbar.
            render_app.configure_sets(
                Core2d,
                Core2dSystems::PostProcess.before(bevy_egui::render::egui_pass),
            );
            render_app.add_systems(
                RenderGraph,
                clear_window_surfaces
                    .in_set(RenderGraphSystems::Begin)
                    .before(RenderGraphSystems::Render),
            );
        }
    }
}

fn clear_window_surfaces(
    windows: Query<&ExtractedWindow>,
    clear_color: Res<ClearColor>,
    mut context: RenderContext,
) {
    // Bevy's upscaling pass can mark the output for presentation before its
    // pipeline is ready, without submitting any work that uses the surface.
    // A shader-free clear consumes Vulkan's acquire semaphore and lets wgpu
    // transition the image to PRESENT, including the first Wayland buffer commit.
    // Run before the scene camera so this never erases the artwork or UI.
    for window in &windows {
        let Some(view) = &window.swap_chain_texture_view else {
            continue;
        };
        if window.swap_chain_texture.is_none() {
            continue;
        }
        context
            .command_encoder()
            .begin_render_pass(&RenderPassDescriptor {
                label: Some("Oscili window surface clear"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(clear_color.0.to_linear().into()),
                        store: StoreOp::Store,
                    },
                })],
                ..default()
            });
    }
}

fn detect_capabilities(
    adapter: Option<Res<RenderAdapter>>,
    mut capabilities: ResMut<RenderingCapabilities>,
) {
    if let Some(adapter) = adapter {
        let color = adapter
            .get_texture_format_features(bevy::render::render_resource::TextureFormat::Rgba16Float)
            .flags;
        let depth = adapter
            .get_texture_format_features(CORE_2D_DEPTH_FORMAT)
            .flags;
        capabilities.msaa = [Msaa::Off, Msaa::Sample2, Msaa::Sample4, Msaa::Sample8]
            .into_iter()
            .filter(|mode| {
                color.sample_count_supported(mode.samples())
                    && depth.sample_count_supported(mode.samples())
            })
            .collect();
    }
}

#[derive(Component)]
struct SceneCamera;

fn bloom(amount: f32, settings: &RenderingSettings) -> Bloom {
    Bloom {
        intensity: amount,
        // Add glow without dimming the original strokes. A near-zero threshold
        // includes dim note strokes as well as bright colors.
        composite_mode: settings.bloom_mode,
        low_frequency_boost: if amount > 0.0 {
            settings.low_frequency_boost
        } else {
            0.0
        },
        // Remove bloom's minimum sampling floor so empty pixels stay exactly dark.
        prefilter: BloomPrefilter {
            threshold: settings.bloom_threshold,
            ..default()
        },
        ..default()
    }
}

fn setup_camera(
    mut commands: Commands,
    settings: Res<VisualSettings>,
    mut egui_settings: ResMut<EguiGlobalSettings>,
) {
    egui_settings.auto_create_primary_context = false;
    // One view sees every artwork layer. Z ordering draws pitch regions (-2),
    // dancer (-1), notes (0), guides (8..10), then the star (100).
    // Clear the HDR scene once, bloom it once, then draw the crisp UI.
    // Premultiplied output preserves glow, including with transparent clears.
    commands.spawn((
        Name::new("Bloomed scene and toolbar camera"),
        Camera2d,
        SceneCamera,
        Hdr,
        CompositingSpace::Linear,
        settings.rendering.msaa,
        settings.rendering.tonemapping,
        Camera {
            msaa_writeback: MsaaWriteback::Off,
            output_mode: CameraOutputMode::Write {
                blend_state: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            ..default()
        },
        scene_layers(settings.background.scene),
        bloom(settings.bloom_amount, &settings.rendering),
        PrimaryEguiContext,
    ));
}

fn scene_layers(scene: SceneStyle) -> RenderLayers {
    match scene {
        SceneStyle::Standard => RenderLayers::from_layers(&[0, 1, 2, 3]),
        SceneStyle::MuTwin => RenderLayers::layer(MU_TWIN_LAYER),
    }
}

fn apply_scene_layers(
    settings: Res<VisualSettings>,
    mut cameras: Query<&mut RenderLayers, With<SceneCamera>>,
) {
    if settings.is_changed() {
        let layers = scene_layers(settings.background.scene);
        for mut camera_layers in &mut cameras {
            camera_layers.set_if_neq(layers.clone());
        }
    }
}

fn apply_bloom_amount(
    settings: Res<VisualSettings>,
    mut cameras: Query<(&mut Msaa, &mut Tonemapping, &mut Bloom), With<SceneCamera>>,
    mut clear_color: Option<ResMut<ClearColor>>,
    mut winit: Option<ResMut<WinitSettings>>,
    capabilities: Option<Res<RenderingCapabilities>>,
    mut previous: Local<Option<(RenderingSettings, f32, SceneStyle)>>,
) {
    let render = settings.rendering;
    let scene = settings.background.scene;
    let next = (render, settings.bloom_amount, scene);
    if *previous == Some(next) {
        return;
    }
    *previous = Some(next);
    let msaa = if capabilities
        .as_ref()
        .is_none_or(|caps| caps.msaa.contains(&render.msaa))
    {
        render.msaa
    } else {
        Msaa::Sample4
    };
    for (mut camera_msaa, mut tone, mut camera_bloom) in &mut cameras {
        camera_msaa.set_if_neq(msaa);
        tone.set_if_neq(render.tonemapping);
        *camera_bloom = bloom(settings.bloom_amount, &render);
    }
    if let Some(clear_color) = &mut clear_color {
        let [r, g, b] = render.background_color;
        clear_color.0 = match scene {
            SceneStyle::Standard => Color::srgb_u8(r, g, b),
            SceneStyle::MuTwin => Color::BLACK,
        };
    }
    if let Some(winit) = &mut winit {
        winit.focused_mode = render.focused_updates.mode(render.reactive_interval_ms);
        winit.unfocused_mode = render.unfocused_updates.mode(render.reactive_interval_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use bevy::post_process::bloom::BloomCompositeMode;

    #[test]
    fn mu_twin_switches_the_existing_scene_camera_live() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>()
            .add_systems(Update, apply_scene_layers);
        app.world_mut().run_system_once(setup_camera).unwrap();
        let world = app.world_mut();
        let mut camera = world.query_filtered::<Entity, With<SceneCamera>>();
        let entity = camera.single(world).unwrap();

        for style in [SceneStyle::MuTwin, SceneStyle::Standard] {
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .background
                .scene = style;
            app.update();
            let world = app.world();
            assert_eq!(camera.single(world).unwrap(), entity);
            assert_eq!(
                world.get::<RenderLayers>(entity).unwrap(),
                &scene_layers(style)
            );
        }
    }

    #[test]
    fn rendering_settings_update_the_scene_camera_and_keep_bloom_zero_dark() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>()
            .init_resource::<ClearColor>();
        app.world_mut().run_system_once(setup_camera).unwrap();
        {
            let mut s = app.world_mut().resource_mut::<VisualSettings>();
            s.rendering.msaa = Msaa::Off;
            s.rendering.tonemapping = Tonemapping::Reinhard;
            s.rendering.bloom_threshold = 0.25;
            s.rendering.low_frequency_boost = 0.5;
            s.rendering.background_color = [12, 34, 56];
            s.bloom_amount = 0.0;
        }
        app.world_mut().run_system_once(apply_bloom_amount).unwrap();
        let world = app.world_mut();
        let (msaa, tone, bloom) = world
            .query::<(&Msaa, &Tonemapping, &Bloom)>()
            .single(world)
            .unwrap();
        assert_eq!(*msaa, Msaa::Off);
        assert_eq!(*tone, Tonemapping::Reinhard);
        assert_eq!(bloom.intensity, 0.0);
        assert_eq!(bloom.low_frequency_boost, 0.0);
        assert_eq!(bloom.prefilter.threshold, 0.25);
        assert_eq!(
            app.world().resource::<ClearColor>().0,
            Color::srgb_u8(12, 34, 56)
        );
    }

    #[test]
    fn one_hdr_camera_draws_every_artwork_layer_and_blooms_once_before_the_ui() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>();
        app.world_mut().run_system_once(setup_camera).unwrap();
        let artwork = {
            let world = app.world_mut();
            let mut cameras = world.query::<(
                Entity,
                &Camera,
                &RenderLayers,
                Option<&Hdr>,
                Option<&Bloom>,
                &Msaa,
                &CompositingSpace,
                &Tonemapping,
            )>();
            assert_eq!(cameras.iter(world).count(), 1);
            let (entity, camera, layers, hdr, bloom, msaa, compositing, tonemapping) =
                cameras.single(world).unwrap();
            assert!(hdr.is_some());
            assert_eq!(*msaa, Msaa::Sample4);
            assert!(matches!(compositing, CompositingSpace::Linear));
            assert!(matches!(tonemapping, Tonemapping::None));
            assert_eq!(camera.order, 0);
            assert_eq!(camera.msaa_writeback, MsaaWriteback::Off);
            assert_eq!(*layers, RenderLayers::from_layers(&[0, 1, 2, 3]));
            let bloom = bloom.unwrap();
            assert_eq!(bloom.prefilter.threshold, 0.0001);
            assert_eq!(bloom.low_frequency_boost, 0.0);
            assert_eq!(bloom.composite_mode, BloomCompositeMode::Additive);
            assert!(matches!(camera.clear_color, ClearColorConfig::Default));
            let CameraOutputMode::Write {
                blend_state,
                clear_color,
            } = camera.output_mode
            else {
                panic!("artwork must composite to the window")
            };
            assert_eq!(blend_state, Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING));
            assert!(matches!(clear_color, ClearColorConfig::None));
            assert!(world.get::<PrimaryEguiContext>(entity).is_some());
            assert!(
                !world
                    .resource::<EguiGlobalSettings>()
                    .auto_create_primary_context
            );
            entity
        };
        for amount in [0.0, 1.0, VisualSettings::default().bloom_amount] {
            app.world_mut()
                .resource_mut::<VisualSettings>()
                .bloom_amount = amount;
            app.world_mut().run_system_once(apply_bloom_amount).unwrap();
            assert_eq!(app.world().get::<Bloom>(artwork).unwrap().intensity, amount);
        }
    }
}
