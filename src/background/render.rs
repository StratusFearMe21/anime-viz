//! One procedural quad per overlap span, submitted as a single 2D draw.

use bevy::{
    asset::{embedded_asset, load_embedded_asset},
    camera::visibility::RenderLayers,
    core_pipeline::core_2d::{CORE_2D_DEPTH_FORMAT, Transparent2d},
    ecs::system::{SystemParamItem, lifetimeless::SRes},
    math::FloatOrd,
    mesh::VertexBufferLayout,
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderApp, RenderStartup, RenderSystems,
        render_phase::{
            AddRenderCommand, DrawFunctions, PhaseItem, PhaseItemExtraIndex, RenderCommand,
            RenderCommandResult, SetItemPipeline, TrackedRenderPass, ViewSortedRenderPhases,
        },
        render_resource::{binding_types::uniform_buffer, *},
        renderer::{RenderDevice, RenderQueue},
        view::ExtractedView,
    },
    sprite_render::{Mesh2dPipeline, SetMesh2dViewBindGroup, init_mesh_2d_pipeline},
};
#[cfg(test)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

/// Shared linear color and layout; each instance is just start/end/layers/alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType)]
pub(super) struct RegionUniforms {
    pub source: Vec4,
    pub lab: Vec4,
    /// Cross-axis size, portrait flag, total edge coverage, bands per end.
    pub layout: Vec4,
    /// Oklab lightness increments for overlaps and edges, already divided by 100.
    pub boosts: Vec4,
}

#[derive(Resource, Default)]
pub(super) struct BackgroundFrame {
    pub instances: Vec<Vec4>,
    pub uniforms: RegionUniforms,
    pub(super) revision: u64,
}

impl BackgroundFrame {
    pub fn update(&mut self, uniforms: RegionUniforms, instances: impl Iterator<Item = Vec4>) {
        self.uniforms = uniforms;
        self.instances.clear();
        self.instances.extend(instances);
        self.revision = self.revision.wrapping_add(1);
    }
}

pub(super) struct BackgroundRenderPlugin;

impl Plugin for BackgroundRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BackgroundFrame>();
        // CPU-only tests do not construct a renderer or asset server.
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_resource::<GpuRegions>()
            .init_resource::<SpecializedRenderPipelines<RegionPipeline>>()
            .add_render_command::<Transparent2d, DrawRegions>()
            .add_systems(RenderStartup, init_pipeline.after(init_mesh_2d_pipeline))
            .add_systems(ExtractSchedule, extract_frame)
            .add_systems(
                Render,
                (
                    prepare_regions.in_set(RenderSystems::PrepareResources),
                    queue_regions.in_set(RenderSystems::Queue),
                ),
            );
        embedded_asset!(app, "background.wesl");
    }
}

#[derive(Resource)]
struct GpuRegions {
    instances: RawBufferVec<Vec4>,
    uniforms: UniformBuffer<RegionUniforms>,
    bind_group: Option<BindGroup>,
    revision: Option<u64>,
    instances_dirty: bool,
    uniforms_dirty: bool,
    #[cfg(test)]
    uploads: u64,
    #[cfg(test)]
    uniform_uploads: u64,
    #[cfg(test)]
    draws: AtomicUsize,
}

impl Default for GpuRegions {
    fn default() -> Self {
        let mut instances = RawBufferVec::new(BufferUsages::VERTEX);
        instances.set_label(Some("Oscili background spans"));
        Self {
            instances,
            uniforms: default(),
            bind_group: None,
            revision: None,
            instances_dirty: false,
            uniforms_dirty: false,
            #[cfg(test)]
            uploads: 0,
            #[cfg(test)]
            uniform_uploads: 0,
            #[cfg(test)]
            draws: AtomicUsize::new(0),
        }
    }
}

fn extract_frame(frame: Extract<Res<BackgroundFrame>>, mut gpu: ResMut<GpuRegions>) {
    if gpu.revision == Some(frame.revision) {
        return;
    }
    gpu.revision = Some(frame.revision);
    if *gpu.uniforms.get() != frame.uniforms || gpu.bind_group.is_none() {
        gpu.uniforms.set(frame.uniforms);
        gpu.uniforms_dirty = true;
    }
    if gpu.instances.len() != frame.instances.len()
        || frame
            .instances
            .iter()
            .enumerate()
            .any(|(index, value)| gpu.instances.get(index as u32) != Some(value))
    {
        gpu.instances.clear();
        for &instance in &frame.instances {
            gpu.instances.push(instance);
        }
        gpu.instances_dirty = true;
    }
}

#[derive(Resource)]
struct RegionPipeline {
    shader: Handle<Shader>,
    view_layout: BindGroupLayoutDescriptor,
    region_layout: BindGroupLayoutDescriptor,
    entity: Entity,
}

fn init_pipeline(
    mut commands: Commands,
    mesh_pipeline: Res<Mesh2dPipeline>,
    assets: Res<AssetServer>,
) {
    let entity = commands.spawn(Name::new("Instanced background spans")).id();
    commands.insert_resource(RegionPipeline {
        shader: load_embedded_asset!(assets.as_ref(), "background.wesl"),
        view_layout: mesh_pipeline.view_layout.clone(),
        region_layout: BindGroupLayoutDescriptor::new(
            "Oscili background uniforms",
            &BindGroupLayoutEntries::single(
                ShaderStages::VERTEX_FRAGMENT,
                uniform_buffer::<RegionUniforms>(false),
            ),
        ),
        entity,
    });
}

impl SpecializedRenderPipeline for RegionPipeline {
    type Key = (TextureFormat, u32);

    fn specialize(&self, (format, samples): Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("Oscili instanced background".into()),
            layout: vec![self.view_layout.clone(), self.region_layout.clone()],
            vertex: VertexState {
                shader: self.shader.clone(),
                buffers: vec![VertexBufferLayout {
                    array_stride: size_of::<Vec4>() as u64,
                    step_mode: VertexStepMode::Instance,
                    attributes: vec![VertexAttribute {
                        format: VertexFormat::Float32x4,
                        offset: 0,
                        shader_location: 0,
                    }],
                }],
                ..default()
            },
            fragment: Some(FragmentState {
                shader: self.shader.clone(),
                targets: vec![Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleStrip,
                ..default()
            },
            depth_stencil: Some(DepthStencilState {
                format: CORE_2D_DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(CompareFunction::GreaterEqual),
                stencil: default(),
                bias: default(),
            }),
            multisample: MultisampleState {
                count: samples,
                ..default()
            },
            ..default()
        }
    }
}

fn prepare_regions(
    mut gpu: ResMut<GpuRegions>,
    pipeline: Res<RegionPipeline>,
    cache: Res<PipelineCache>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
) {
    if gpu.instances_dirty {
        gpu.instances_dirty = false;
        if !gpu.instances.is_empty() {
            let capacity = gpu.instances.len().next_power_of_two();
            gpu.instances.reserve(capacity, &device);
            gpu.instances.write_buffer(&device, &queue);
            #[cfg(test)]
            {
                gpu.uploads += 1;
            }
        }
    }
    if gpu.uniforms_dirty {
        gpu.uniforms_dirty = false;
        gpu.uniforms.write_buffer(&device, &queue);
        #[cfg(test)]
        {
            gpu.uniform_uploads += 1;
        }
        if gpu.bind_group.is_none() {
            gpu.bind_group = Some(device.create_bind_group(
                "Oscili background uniforms",
                &cache.get_bind_group_layout(&pipeline.region_layout),
                &BindGroupEntries::single(gpu.uniforms.binding().unwrap()),
            ));
        }
    }
}

fn queue_regions(
    gpu: Res<GpuRegions>,
    functions: Res<DrawFunctions<Transparent2d>>,
    pipeline: Res<RegionPipeline>,
    mut pipelines: ResMut<SpecializedRenderPipelines<RegionPipeline>>,
    cache: Res<PipelineCache>,
    mut phases: ResMut<ViewSortedRenderPhases<Transparent2d>>,
    views: Query<(&ExtractedView, &Msaa, Option<&RenderLayers>)>,
) {
    #[cfg(test)]
    {
        gpu.draws.store(0, Ordering::Relaxed);
    }
    let draw = functions.read().id::<DrawRegions>();
    for (view, msaa, layers) in &views {
        if !layers.is_some_and(|layers| layers.intersects(&RenderLayers::layer(2))) {
            continue;
        }
        let Some(phase) = phases.get_mut(&view.retained_view_entity) else {
            continue;
        };
        let specialized =
            pipelines.specialize(&cache, &pipeline, (view.target_format, msaa.samples()));
        // Compile while idle too, so the first note does not wait for a new shader.
        if gpu.instances.is_empty() {
            continue;
        }
        phase.add_transient(Transparent2d {
            entity: (pipeline.entity, Entity::PLACEHOLDER.into()),
            pipeline: specialized,
            draw_function: draw,
            // Match the shader's world Z, behind the dancer and all note meshes.
            sort_key: FloatOrd(-2.0),
            batch_range: 0..1,
            extra_index: PhaseItemExtraIndex::None,
            extracted_index: usize::MAX,
            indexed: false,
        });
        #[cfg(test)]
        {
            gpu.draws.fetch_add(1, Ordering::Relaxed);
        }
    }
}

type DrawRegions = (
    SetItemPipeline,
    SetMesh2dViewBindGroup<0>,
    DrawRegionInstances,
);

struct DrawRegionInstances;

impl<P: PhaseItem> RenderCommand<P> for DrawRegionInstances {
    type Param = SRes<GpuRegions>;
    type ViewQuery = ();
    type ItemQuery = ();

    fn render<'w>(
        _item: &P,
        _view: (),
        _entity: Option<()>,
        gpu: SystemParamItem<'w, '_, Self::Param>,
        pass: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        let gpu = gpu.into_inner();
        let (Some(buffer), Some(bind_group)) = (gpu.instances.buffer(), &gpu.bind_group) else {
            return RenderCommandResult::Skip;
        };
        pass.set_bind_group(1, bind_group, &[]);
        pass.set_vertex_buffer(0, buffer.slice(..));
        pass.draw(0..4, 0..gpu.instances.len() as u32);
        RenderCommandResult::Success
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RenderStats {
    pub instances: usize,
    pub capacity: usize,
    pub uploads: u64,
    pub uniform_uploads: u64,
    pub draws: usize,
}

#[cfg(test)]
pub(super) fn observe_statistics(app: &mut App) -> Arc<Mutex<RenderStats>> {
    let result = Arc::new(Mutex::new(RenderStats::default()));
    let observer = result.clone();
    app.sub_app_mut(RenderApp).add_systems(
        Render,
        (move |gpu: Res<GpuRegions>| {
            *observer.lock().unwrap() = RenderStats {
                instances: gpu.instances.len(),
                capacity: gpu.instances.capacity(),
                uploads: gpu.uploads,
                uniform_uploads: gpu.uniform_uploads,
                draws: gpu.draws.load(Ordering::Relaxed),
            };
        })
        .in_set(RenderSystems::Cleanup),
    );
    result
}
