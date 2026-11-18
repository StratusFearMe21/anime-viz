//! Draw the whole scene into one HDR intermediate and bloom it before the UI.

use bevy::{
    camera::{
        CameraOutputMode, ClearColorConfig, CompositingSpace, Hdr, MsaaWriteback,
        visibility::RenderLayers,
    },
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

use crate::settings::{RenderingCapabilities, RenderingSettings, VisualSettings};
use bevy::{
    core_pipeline::core_2d::CORE_2D_DEPTH_FORMAT, render::renderer::RenderAdapter,
    winit::WinitSettings,
};

pub struct SceneBloomPlugin;

impl Plugin for SceneBloomPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RenderingCapabilities>()
            .add_systems(Startup, (detect_capabilities, setup_cameras).chain())
            .add_systems(Update, apply_bloom_amount);

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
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
    // Run before all cameras so this never erases the composited artwork or UI.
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

#[derive(Component)]
struct SceneBloom;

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

fn setup_cameras(
    mut commands: Commands,
    settings: Res<VisualSettings>,
    mut egui_settings: ResMut<EguiGlobalSettings>,
) {
    egui_settings.auto_create_primary_context = false;
    // All three passes share the HDR intermediate. Draw the global background,
    // pitch regions and dancer first, deferring output and bloom until the end.
    commands.spawn((
        Name::new("Background and dancer camera"),
        Camera2d,
        SceneCamera,
        Hdr,
        CompositingSpace::Linear,
        settings.rendering.msaa,
        Camera {
            order: -2,
            output_mode: CameraOutputMode::Skip,
            ..default()
        },
        Tonemapping::None,
        RenderLayers::from_layers(&[1, 2]),
    ));
    // Keep the background/dancer and draw the notes above them.
    // All cameras use the same MSAA for Bevy's shared 2D depth attachment.
    commands.spawn((
        Name::new("Note artwork camera"),
        Camera2d,
        SceneCamera,
        Hdr,
        CompositingSpace::Linear,
        settings.rendering.msaa,
        Tonemapping::None,
        Camera {
            order: -1,
            // The cameras share their multisampled attachment, and no post
            // processing runs between them. Preserve its original samples;
            // resolving and copying them back would add a fullscreen GPU pass.
            msaa_writeback: MsaaWriteback::Off,
            clear_color: ClearColorConfig::None,
            output_mode: CameraOutputMode::Skip,
            ..default()
        },
        RenderLayers::layer(0),
    ));
    // Draw the wipe in a separate final pass: Bevy's 2D gizmos always render
    // above meshes within a pass, regardless of the mesh's z coordinate.
    // Bloom the complete scene once, then draw the crisp UI.
    // Premultiplied output preserves glow, including with transparent clears.
    commands.spawn((
        Name::new("Bloomed scene and toolbar camera"),
        Camera2d,
        SceneCamera,
        Hdr,
        CompositingSpace::Linear,
        settings.rendering.msaa,
        Tonemapping::None,
        Camera {
            msaa_writeback: MsaaWriteback::Off,
            clear_color: ClearColorConfig::None,
            output_mode: CameraOutputMode::Write {
                blend_state: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            ..default()
        },
        RenderLayers::layer(3),
        bloom(settings.bloom_amount, &settings.rendering),
        SceneBloom,
        PrimaryEguiContext,
        IsDefaultUiCamera,
    ));
}

fn apply_bloom_amount(
    settings: Res<VisualSettings>,
    mut cameras: Query<(&mut Msaa, &mut Tonemapping, Option<&mut Bloom>), With<SceneCamera>>,
    mut clear_color: Option<ResMut<ClearColor>>,
    mut windows: Query<&mut Window>,
    mut winit: Option<ResMut<WinitSettings>>,
    capabilities: Option<Res<RenderingCapabilities>>,
    mut previous: Local<Option<(RenderingSettings, f32)>>,
) {
    let render = settings.rendering;
    let next = (render, settings.bloom_amount);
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
    for (mut camera_msaa, mut tone, camera_bloom) in &mut cameras {
        camera_msaa.set_if_neq(msaa);
        tone.set_if_neq(if camera_bloom.is_some() {
            render.tonemapping
        } else {
            Tonemapping::None
        });
        if let Some(mut current) = camera_bloom {
            *current = bloom(settings.bloom_amount, &render);
        }
    }
    if let Some(clear_color) = &mut clear_color {
        clear_color.0 = Color::srgb_u8(
            render.background_color[0],
            render.background_color[1],
            render.background_color[2],
        );
    }
    for mut window in &mut windows {
        if window.present_mode != render.present_mode {
            window.present_mode = render.present_mode;
        }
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
    fn rendering_settings_update_all_cameras_together_and_keep_bloom_zero_dark() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>()
            .init_resource::<ClearColor>();
        app.world_mut().run_system_once(setup_cameras).unwrap();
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
        for (msaa, tone, bloom) in app
            .world_mut()
            .query::<(&Msaa, &Tonemapping, Option<&Bloom>)>()
            .iter(app.world())
        {
            assert_eq!(*msaa, Msaa::Off);
            assert_eq!(
                *tone,
                if bloom.is_some() {
                    Tonemapping::Reinhard
                } else {
                    Tonemapping::None
                }
            );
            if let Some(bloom) = bloom {
                assert_eq!(bloom.intensity, 0.0);
                assert_eq!(bloom.low_frequency_boost, 0.0);
                assert_eq!(bloom.prefilter.threshold, 0.25);
            }
        }
        assert_eq!(
            app.world().resource::<ClearColor>().0,
            Color::srgb_u8(12, 34, 56)
        );
    }

    #[test]
    fn whole_scene_shares_hdr_and_blooms_once_before_the_ui_with_live_control() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>();
        app.world_mut().run_system_once(setup_cameras).unwrap();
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
            assert_eq!(cameras.iter(world).count(), 3);
            let mut artwork = None;
            for (entity, camera, layers, hdr, bloom, msaa, compositing, tonemapping) in
                cameras.iter(world)
            {
                assert!(hdr.is_some());
                assert_eq!(*msaa, Msaa::Sample4);
                assert!(matches!(compositing, CompositingSpace::Linear));
                assert!(matches!(tonemapping, Tonemapping::None));
                match camera.order {
                    -2 => {
                        assert!(bloom.is_none());
                        assert_eq!(*layers, RenderLayers::from_layers(&[1, 2]));
                        assert!(matches!(camera.output_mode, CameraOutputMode::Skip));
                        assert!(matches!(camera.clear_color, ClearColorConfig::Default));
                    }
                    -1 => {
                        assert_eq!(camera.msaa_writeback, MsaaWriteback::Off);
                        assert!(hdr.is_some() && bloom.is_none());
                        assert_eq!(*layers, RenderLayers::layer(0));
                        assert_eq!(*msaa, Msaa::Sample4);
                        assert!(matches!(camera.output_mode, CameraOutputMode::Skip));
                        assert!(matches!(camera.clear_color, ClearColorConfig::None));
                    }
                    0 => {
                        assert_eq!(camera.msaa_writeback, MsaaWriteback::Off);
                        assert!(hdr.is_some());
                        assert_eq!(*layers, RenderLayers::layer(3));
                        assert_eq!(*msaa, Msaa::Sample4);
                        let bloom = bloom.unwrap();
                        assert_eq!(bloom.prefilter.threshold, 0.0001);
                        assert_eq!(bloom.low_frequency_boost, 0.0);
                        assert_eq!(bloom.composite_mode, BloomCompositeMode::Additive);
                        assert!(matches!(camera.clear_color, ClearColorConfig::None));
                        let CameraOutputMode::Write {
                            blend_state,
                            clear_color,
                        } = camera.output_mode
                        else {
                            panic!("artwork must composite to the window")
                        };
                        assert_eq!(blend_state, Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING));
                        assert!(matches!(clear_color, ClearColorConfig::None));
                        artwork = Some(entity);
                    }
                    _ => panic!("unexpected camera"),
                }
            }
            artwork.unwrap()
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
