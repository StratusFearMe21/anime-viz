//! Draw the whole scene into one intermediate and apply bloom before the UI.

use bevy::{
    camera::{
        CameraOutputMode, ClearColorConfig, CompositingSpace, Hdr, MsaaWriteback,
        visibility::RenderLayers,
    },
    core_pipeline::{Core2d, Core2dSystems, core_2d::Transparent2d},
    post_process::bloom::{Bloom, BloomPrefilter},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        render_phase::{ViewSortedRenderPhases, sort_phase_system},
        render_resource::{
            BlendState, LoadOp, Operations, RenderPassColorAttachment, RenderPassDescriptor,
            StoreOp, TextureFormat,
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
            .add_systems(Startup, (detect_capabilities, setup_camera).chain())
            .add_systems(Update, apply_bloom_amount);

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            // Without Bevy UI, egui only orders itself after the main pass.
            // Finish bloom and tone mapping before drawing the crisp toolbar.
            render_app.configure_sets(
                Core2d,
                Core2dSystems::PostProcess.before(bevy_egui::render::egui_pass),
            );
            render_app.add_systems(
                Render,
                stabilize_transparent_order
                    .in_set(RenderSystems::PhaseSort)
                    .after(sort_phase_system::<Transparent2d>)
                    .before(RenderSystems::PrepareResourcesBatchPhases),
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

fn stabilize_transparent_order(mut phases: ResMut<ViewSortedRenderPhases<Transparent2d>>) {
    for phase in phases.values_mut() {
        // Bevy 0.20 removes/reinserts changed materials with swap_remove. Its
        // Z-only stable sort then preserves that changing queue order for our
        // coplanar notes. Break ties by persistent main-world entity before
        // batching, retaining Z as the primary key for all scene layers.
        phase
            .items
            .sort_by_key(|_, item| (item.sort_key, item.entity.1, item.entity.0));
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
    let Some(adapter) = adapter else {
        return;
    };
    #[cfg(target_arch = "wasm32")]
    {
        use bevy::render::render_resource::{TextureFormatFeatureFlags, TextureUsages};

        let supports_color_target = |format| {
            let features = adapter.get_texture_format_features(format);
            features
                .allowed_usages
                .contains(TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING)
                && features.flags.contains(
                    TextureFormatFeatureFlags::BLENDABLE | TextureFormatFeatureFlags::FILTERABLE,
                )
        };
        capabilities.hdr = supports_color_target(TextureFormat::Rgba16Float);
        capabilities.bloom =
            capabilities.hdr && supports_color_target(TextureFormat::Rg11b10Ufloat);
    }

    let color_format = if capabilities.hdr {
        TextureFormat::Rgba16Float
    } else {
        TextureFormat::Rgba8UnormSrgb
    };
    let color = adapter.get_texture_format_features(color_format).flags;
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

    #[cfg(target_arch = "wasm32")]
    {
        // The GLES adapter reports a general sample limit. WebGL2 exposes the
        // supported counts for each renderbuffer format on the actual canvas.
        let counts = webgl_sample_counts(capabilities.hdr).unwrap_or_default();
        capabilities
            .msaa
            .retain(|mode| mode.samples() == 1 || counts.contains(&(mode.samples() as i32)));
    }
}

#[cfg(target_arch = "wasm32")]
fn webgl_sample_counts(hdr: bool) -> Option<Vec<i32>> {
    use wasm_bindgen::JsCast;
    use web_sys::{HtmlCanvasElement, WebGl2RenderingContext as Gl};

    let canvas = web_sys::window()?
        .document()?
        .get_element_by_id("oscili")?
        .dyn_into::<HtmlCanvasElement>()
        .ok()?;
    let gl = canvas.get_context("webgl2").ok()??.dyn_into::<Gl>().ok()?;
    let samples = |format| {
        let counts = gl
            .get_internalformat_parameter(Gl::RENDERBUFFER, format, Gl::SAMPLES)
            .ok()?;
        Some(counts.dyn_into::<js_sys::Int32Array>().ok()?.to_vec())
    };
    let mut counts = samples(Gl::DEPTH_COMPONENT32F)?;
    let color_formats: &[u32] = if hdr {
        &[Gl::RGBA16F]
    } else {
        &[Gl::RGBA8, Gl::SRGB8_ALPHA8]
    };
    for &format in color_formats {
        let color = samples(format)?;
        counts.retain(|count| color.contains(count));
    }
    Some(counts)
}

#[derive(Component)]
struct SceneCamera;

type SceneEffects = (
    &'static mut Msaa,
    &'static mut Tonemapping,
    Option<&'static mut Bloom>,
    Has<Hdr>,
);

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
    capabilities: Option<Res<RenderingCapabilities>>,
    mut egui_settings: ResMut<EguiGlobalSettings>,
) {
    egui_settings.auto_create_primary_context = false;
    let capabilities = capabilities.as_deref();
    let hdr = capabilities.is_none_or(|caps| caps.hdr);
    let msaa = capabilities.map_or(settings.rendering.msaa, |caps| {
        caps.supported_msaa(settings.rendering.msaa)
    });
    // One view sees every artwork layer. Z ordering draws pitch regions (-2),
    // dancer (-1), notes (0), guides (8..10), then the star (100).
    // Clear the scene once, apply any bloom, then draw the crisp UI.
    // Premultiplied output preserves glow, including with transparent clears.
    let mut camera = commands.spawn((
        Name::new("Scene and toolbar camera"),
        Camera2d,
        SceneCamera,
        CompositingSpace::Linear,
        msaa,
        if hdr {
            settings.rendering.tonemapping
        } else {
            Tonemapping::None
        },
        Camera {
            msaa_writeback: MsaaWriteback::Off,
            output_mode: CameraOutputMode::Write {
                blend_state: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                clear_color: ClearColorConfig::None,
            },
            ..default()
        },
        RenderLayers::from_layers(&[0, 1, 2, 3]),
        PrimaryEguiContext,
    ));
    if hdr {
        camera.insert(Hdr);
        if capabilities.is_none_or(|caps| caps.bloom) {
            camera.insert(bloom(settings.bloom_amount, &settings.rendering));
        }
    }
}

fn apply_bloom_amount(
    settings: Res<VisualSettings>,
    mut cameras: Query<SceneEffects, With<SceneCamera>>,
    mut clear_color: Option<ResMut<ClearColor>>,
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
    let msaa = capabilities
        .as_ref()
        .map_or(render.msaa, |caps| caps.supported_msaa(render.msaa));
    for (mut camera_msaa, mut tone, camera_bloom, hdr) in &mut cameras {
        camera_msaa.set_if_neq(msaa);
        if hdr {
            tone.set_if_neq(render.tonemapping);
        }
        if let Some(mut camera_bloom) = camera_bloom {
            *camera_bloom = bloom(settings.bloom_amount, &render);
        }
    }
    if let Some(clear_color) = &mut clear_color {
        clear_color.0 = Color::srgb_u8(
            render.background_color[0],
            render.background_color[1],
            render.background_color[2],
        );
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
    use bevy::{
        math::FloatOrd,
        render::{
            render_phase::{DrawFunctionId, PhaseItemExtraIndex},
            render_resource::CachedRenderPipelineId,
            sync_world::MainEntity,
            view::RetainedViewEntity,
        },
    };

    #[test]
    fn equal_depth_shapes_keep_their_order_when_requeued() {
        let mut app = App::new();
        app.init_resource::<ViewSortedRenderPhases<Transparent2d>>()
            .add_systems(Update, stabilize_transparent_order);
        let entities: Vec<_> = (0..10)
            .map(|_| app.world_mut().spawn_empty().id())
            .collect();
        let views = [
            RetainedViewEntity::new(entities[8].into(), None, 0),
            RetainedViewEntity::new(entities[9].into(), None, 0),
        ];
        let mut notes = entities[2..6].to_vec();
        notes.sort();
        let expected: Vec<_> = [entities[0], entities[1]]
            .into_iter()
            .chain(notes)
            .chain([entities[6], entities[7]])
            .map(MainEntity::from)
            .collect();
        let item = |index: usize, revision| Transparent2d {
            sort_key: FloatOrd(match index {
                0 => -2.0,  // background
                1 => -1.0,  // dancer
                6 => 8.0,   // guide
                7 => 100.0, // wipe
                _ => 0.0,   // overlapping notes
            }),
            entity: (Entity::PLACEHOLDER, entities[index].into()),
            pipeline: CachedRenderPipelineId::new(revision),
            draw_function: DrawFunctionId(0),
            batch_range: 0..1,
            extracted_index: usize::MAX,
            extra_index: PhaseItemExtraIndex::None,
            indexed: true,
        };
        {
            let mut phases = app
                .world_mut()
                .resource_mut::<ViewSortedRenderPhases<Transparent2d>>();
            for view in views {
                phases.prepare_for_new_frame(view);
                for index in (0..8).rev() {
                    phases.get_mut(&view).unwrap().add_retained(item(index, 0));
                }
            }
        }
        for revision in 0..16 {
            {
                let mut phases = app
                    .world_mut()
                    .resource_mut::<ViewSortedRenderPhases<Transparent2d>>();
                for phase in phases.values_mut() {
                    // Match material requeueing: swap-remove a different subset
                    // each frame before Bevy's ordinary Z-only sort.
                    for index in [2 + revision % 4, 2 + (revision + 1) % 4] {
                        phase.remove(Entity::PLACEHOLDER, entities[index].into());
                        phase.add_retained(item(index, revision));
                    }
                    phase.sort();
                }
            }
            app.update();
            let phases = app
                .world()
                .resource::<ViewSortedRenderPhases<Transparent2d>>();
            for phase in phases.values() {
                assert_eq!(
                    phase.items.values().map(|i| i.entity.1).collect::<Vec<_>>(),
                    expected,
                    "material revision {revision} changed overlap order"
                );
            }
        }
        // Despawning a shape must also leave the relative order of survivors intact.
        let removed = MainEntity::from(entities[3]);
        for phase in app
            .world_mut()
            .resource_mut::<ViewSortedRenderPhases<Transparent2d>>()
            .values_mut()
        {
            phase.remove(Entity::PLACEHOLDER, removed);
            phase.sort();
        }
        app.update();
        let expected: Vec<_> = expected.into_iter().filter(|e| *e != removed).collect();
        for phase in app
            .world()
            .resource::<ViewSortedRenderPhases<Transparent2d>>()
            .values()
        {
            assert_eq!(
                phase.items.values().map(|i| i.entity.1).collect::<Vec<_>>(),
                expected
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
    fn sdr_camera_keeps_supported_msaa_and_skips_hdr_effects_when_settings_change() {
        let mut app = App::new();
        app.init_resource::<VisualSettings>()
            .init_resource::<EguiGlobalSettings>()
            .insert_resource(RenderingCapabilities {
                msaa: vec![Msaa::Off, Msaa::Sample2],
                hdr: false,
                bloom: false,
            });
        app.world_mut().run_system_once(setup_camera).unwrap();
        let world = app.world_mut();
        let camera = world
            .query_filtered::<Entity, With<SceneCamera>>()
            .single(world)
            .unwrap();
        assert_eq!(world.get::<Msaa>(camera), Some(&Msaa::Sample2));
        {
            let mut settings = world.resource_mut::<VisualSettings>();
            settings.rendering.msaa = Msaa::Off;
            settings.rendering.tonemapping = Tonemapping::Reinhard;
            settings.bloom_amount = 1.0;
        }
        world.run_system_once(apply_bloom_amount).unwrap();
        assert_eq!(world.get::<Msaa>(camera), Some(&Msaa::Off));
        assert_eq!(world.get::<Tonemapping>(camera), Some(&Tonemapping::None));
        assert!(world.get::<Hdr>(camera).is_none());
        assert!(world.get::<Bloom>(camera).is_none());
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
