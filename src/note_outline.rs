//! Cached note strokes. Scaling changes the path, never the stroke width.

use std::collections::HashMap;

use bevy::{
    asset::{RenderAssetUsages, embedded_asset},
    camera::visibility::NoFrustumCulling,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
    sprite_render::{AlphaMode2d, Material2d, Material2dPlugin},
};
use lyon_tessellation::{
    BuffersBuilder, LineJoin, StrokeOptions, StrokeTessellator, StrokeVertex, VertexBuffers,
    math::point, path::Path,
};

use crate::visualizer::BassShape;

pub struct NoteOutlinePlugin;

impl Plugin for NoteOutlinePlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "note_outline.wesl");
        app.add_plugins(Material2dPlugin::<OutlineMaterial>::default())
            .init_resource::<OutlineCache>();
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum OutlineShape {
    ApproachTriangle,
    OutgoingTriangle,
    NoteDiamond,
    Bass(BassShape),
    /// Fixed-width guide geometry has its own cache entry, independent of live
    /// note-circle resolution and maximum-width edits.
    SpawnCircle,
}

impl OutlineShape {
    fn vertices(self, resolution: usize) -> Vec<Vec2> {
        match self {
            Self::ApproachTriangle | Self::OutgoingTriangle => vec![
                Vec2::X,
                Vec2::new(-0.5, 0.866_025_4),
                Vec2::new(-0.5, -0.866_025_4),
            ],
            Self::NoteDiamond => vec![Vec2::Y, Vec2::X, Vec2::NEG_Y, Vec2::NEG_X],
            Self::Bass(shape) => {
                let mut vertices = shape.vertices(resolution);
                // Lyon closes the path itself, including the join at the first vertex.
                vertices.pop();
                vertices
            }
            Self::SpawnCircle => Self::Bass(BassShape::Circle).vertices(resolution),
        }
    }

    fn resolution(self, requested: usize) -> usize {
        match self {
            Self::SpawnCircle => requested,
            Self::Bass(shape) if shape.is_curved() => requested,
            _ => 0,
        }
    }
}

#[derive(Component, Clone, Debug, PartialEq)]
#[require(Mesh2d, MeshMaterial2d<OutlineMaterial>, NoFrustumCulling)]
pub(crate) struct NoteOutline {
    pub shape: OutlineShape,
    pub resolution: usize,
    pub width: f32,
    /// A fixed reference width lets animated strokes share one tessellation.
    /// None follows rendered width edits, as for melodic triangles.
    pub tessellation_width: Option<f32>,
    pub color: LinearRgba,
}

impl Default for NoteOutline {
    fn default() -> Self {
        Self {
            shape: OutlineShape::Bass(BassShape::Circle),
            resolution: 256,
            width: 12.0,
            tessellation_width: None,
            color: LinearRgba::WHITE,
        }
    }
}

#[derive(Asset, TypePath, AsBindGroup, Clone, Debug, PartialEq)]
pub(crate) struct OutlineMaterial {
    #[uniform(0)]
    color: LinearRgba,
    /// Stroke width in logical pixels; y selects the analytic outgoing triangle.
    #[uniform(0)]
    stroke: Vec4,
}

impl Material2d for OutlineMaterial {
    fn vertex_shader() -> ShaderRef {
        "embedded://oscili_bevy/note_outline.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        "embedded://oscili_bevy/note_outline.wesl".into()
    }
    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

struct CachedOutline {
    resolution: usize,
    width: f32,
    mesh: Handle<Mesh>,
}

/// One current tessellation per shape. Reference width/resolution edits replace entries,
/// so dragging a setting never retains a history of obsolete meshes.
#[derive(Resource, Default)]
pub(crate) struct OutlineCache {
    meshes: HashMap<OutlineShape, CachedOutline>,
    #[cfg(test)]
    tessellations: usize,
}

impl OutlineCache {
    fn mesh(&mut self, outline: &NoteOutline, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        let resolution = outline.shape.resolution(outline.resolution);
        let width = if outline.shape == OutlineShape::OutgoingTriangle {
            0.0 // Its analytic stroke uses one fixed quad at every width/shape.
        } else {
            outline.tessellation_width.unwrap_or(outline.width)
        };
        if let Some(entry) = self.meshes.get(&outline.shape)
            && entry.resolution == resolution
            && entry.width == width
        {
            return entry.mesh.clone();
        }
        let mesh = meshes.add(tessellate(outline.shape, resolution, width));
        self.meshes.insert(
            outline.shape,
            CachedOutline {
                resolution,
                width,
                mesh: mesh.clone(),
            },
        );
        #[cfg(test)]
        {
            self.tessellations += 1;
        }
        mesh
    }
}

fn tessellate(shape: OutlineShape, resolution: usize, width: f32) -> Mesh {
    if shape == OutlineShape::OutgoingTriangle {
        return Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [1.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0],
            ],
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; 4])
        .with_inserted_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    }
    // Tessellate at a generous reference radius to keep densely sampled curved
    // paths away from Lyon's tiny-segment/thick-stroke degeneracy. Store the
    // centerline and extrusion separately for arbitrary runtime expansion.
    const REFERENCE_RADIUS: f32 = 4096.0;
    let vertices = shape.vertices(resolution);
    let mut builder = Path::builder();
    builder.begin(point(
        vertices[0].x * REFERENCE_RADIUS,
        vertices[0].y * REFERENCE_RADIUS,
    ));
    for vertex in &vertices[1..] {
        builder.line_to(point(
            vertex.x * REFERENCE_RADIUS,
            vertex.y * REFERENCE_RADIUS,
        ));
    }
    builder.close();
    let path = builder.build();
    let mut buffers: VertexBuffers<([f32; 3], [f32; 2]), u32> = VertexBuffers::new();
    StrokeTessellator::new()
        .tessellate_path(
            &path,
            &StrokeOptions::default()
                .with_line_width(width)
                .with_line_join(LineJoin::MiterClip)
                .with_miter_limit(4.0),
            &mut BuffersBuilder::new(&mut buffers, |vertex: StrokeVertex| {
                let p = vertex.position_on_path();
                let n = vertex.normal();
                (
                    [p.x / REFERENCE_RADIUS, p.y / REFERENCE_RADIUS, 0.0],
                    [n.x, n.y],
                )
            }),
        )
        .expect("built-in note outlines must tessellate");
    let (positions, extrusion): (Vec<_>, Vec<_>) = buffers.vertices.into_iter().unzip();
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, extrusion)
    .with_inserted_indices(Indices::U32(buffers.indices))
}

pub(crate) fn sync_meshes(
    mut cache: ResMut<OutlineCache>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<OutlineMaterial>>,
    mut outlines: Query<
        (
            &NoteOutline,
            &mut Mesh2d,
            &mut MeshMaterial2d<OutlineMaterial>,
        ),
        Changed<NoteOutline>,
    >,
) {
    for (outline, mut mesh, mut material) in &mut outlines {
        let cached = cache.mesh(outline, &mut meshes);
        if mesh.0 != cached {
            mesh.0 = cached;
        }
        let next = OutlineMaterial {
            color: outline.color,
            stroke: Vec4::new(
                outline.width,
                if outline.shape == OutlineShape::OutgoingTriangle {
                    1.0
                } else {
                    0.0
                },
                0.0,
                0.0,
            ),
        };
        if let Some(current) = materials.get(&material.0) {
            if *current != next {
                *materials.get_mut(&material.0).unwrap() = next;
            }
        } else {
            material.0 = materials.add(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::mesh::VertexAttributeValues;

    fn points(mesh: &Mesh, radius: f32, width: f32) -> Vec<Vec2> {
        let Some(VertexAttributeValues::Float32x3(positions)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("path positions");
        };
        let Some(VertexAttributeValues::Float32x2(offsets)) = mesh.attribute(Mesh::ATTRIBUTE_UV_0)
        else {
            panic!("stroke offsets");
        };
        positions
            .iter()
            .zip(offsets)
            .map(|(p, n)| Vec2::new(p[0], p[1]) * radius + Vec2::from_array(*n) * width * 0.5)
            .collect()
    }

    #[test]
    fn closed_miter_meshes_have_complete_corners_hollow_centers_and_no_duplicate_coverage() {
        for shape in [
            OutlineShape::ApproachTriangle,
            OutlineShape::NoteDiamond,
            OutlineShape::Bass(BassShape::Polygon(4)),
            OutlineShape::Bass(BassShape::Polygon(3)),
            OutlineShape::Bass(BassShape::Polygon(5)),
            OutlineShape::Bass(BassShape::Polygon(6)),
            OutlineShape::Bass(BassShape::Polygon(7)),
            OutlineShape::Bass(BassShape::Polygon(8)),
            OutlineShape::Bass(BassShape::Polygon(9)),
        ] {
            let width = 12.0;
            let radius = 128.0;
            let mesh = tessellate(shape, 0, width);
            let vertices = points(&mesh, radius, width);
            let indices: Vec<_> = mesh.indices().unwrap().iter().collect();
            assert!(!indices.is_empty() && indices.len().is_multiple_of(3));
            let mut area = 0.0;
            for triangle in indices.as_chunks::<3>().0 {
                let [a, b, c] = [
                    vertices[triangle[0]],
                    vertices[triangle[1]],
                    vertices[triangle[2]],
                ];
                assert!(a.is_finite() && b.is_finite() && c.is_finite());
                area += (b - a).perp_dot(c - a).abs() * 0.5;
            }
            let path = shape.vertices(0);
            let perimeter = path
                .iter()
                .zip(path.iter().cycle().skip(1))
                .take(path.len())
                .map(|(a, b)| a.distance(*b) * radius)
                .sum::<f32>();
            assert!(
                (area - perimeter * width).abs() < perimeter * width * 0.00002,
                "{shape:?}: {area} vs {}",
                perimeter * width
            );
            // Sample inside faces, avoiding shared triangle edges. Overdraw here
            // would make translucent corners brighter than the straight strokes.
            for y in -25..=25 {
                for x in -25..=25 {
                    let p = Vec2::new(x as f32 * 5.17 + 0.731, y as f32 * 5.19 + 0.319);
                    let coverage = indices
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .filter(|t| {
                            let [a, b, c] = [vertices[t[0]], vertices[t[1]], vertices[t[2]]];
                            let sides = [
                                (b - a).perp_dot(p - a),
                                (c - b).perp_dot(p - b),
                                (a - c).perp_dot(p - c),
                            ];
                            sides.iter().all(|s| *s > 0.001) || sides.iter().all(|s| *s < -0.001)
                        })
                        .count();
                    assert!(coverage <= 1, "{shape:?}: overlapping faces at {p}");
                    if p.length() < 30.0 {
                        assert_eq!(coverage, 0, "{shape:?}: center must stay hollow");
                    }
                }
            }
        }
    }

    #[test]
    fn stroke_extrusion_stays_fixed_as_the_path_expands_and_curved_meshes_stay_finite() {
        for shape in [
            OutlineShape::Bass(BassShape::Circle),
            OutlineShape::SpawnCircle,
            OutlineShape::Bass(BassShape::Heart),
            OutlineShape::Bass(BassShape::Polygon(4)),
        ] {
            for resolution in [3, 32, 256, 1024] {
                for width in [0.5, 12.0, 20.0] {
                    let mesh = tessellate(shape, resolution, width);
                    let small = points(&mesh, 40.0, width);
                    let large = points(&mesh, 400.0, width);
                    let Some(VertexAttributeValues::Float32x3(path)) =
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
                    else {
                        unreachable!();
                    };
                    for ((a, b), p) in small.iter().zip(large).zip(path) {
                        let base = Vec2::new(p[0], p[1]);
                        assert!(a.is_finite() && b.is_finite());
                        assert!((*a - base * 40.0).distance(b - base * 400.0) < 0.0001);
                    }
                }
            }
        }
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .init_asset::<OutlineMaterial>()
            .init_resource::<OutlineCache>()
            .add_systems(Update, sync_meshes);
        app
    }

    #[test]
    fn repeated_notes_share_tessellation_and_width_edits_rebuild_once_without_growing_the_cache() {
        let mut app = app();
        let mut bass = Vec::new();
        for _ in 0..20 {
            bass.push(
                app.world_mut()
                    .spawn(NoteOutline {
                        shape: OutlineShape::Bass(BassShape::Polygon(4)),
                        ..default()
                    })
                    .id(),
            );
        }
        let melody = app
            .world_mut()
            .spawn(NoteOutline {
                shape: OutlineShape::OutgoingTriangle,
                width: 2.0,
                ..default()
            })
            .id();
        app.update();
        let initial = app.world().get::<Mesh2d>(bass[0]).unwrap().0.clone();
        let melody_mesh = app.world().get::<Mesh2d>(melody).unwrap().0.clone();
        assert!(
            bass.iter()
                .all(|&e| app.world().get::<Mesh2d>(e).unwrap().0 == initial)
        );
        assert_eq!(app.world().resource::<OutlineCache>().tessellations, 2);
        // Motion, fading, palette changes and irrelevant polygon resolution edits reuse geometry.
        for &entity in &bass {
            let mut outline = app.world_mut().get_mut::<NoteOutline>(entity).unwrap();
            outline.color = LinearRgba::new(0.2, 0.8, 0.5, 0.35);
            outline.resolution = 64;
        }
        app.update();
        assert_eq!(app.world().resource::<OutlineCache>().tessellations, 2);
        for width in [4.0, 8.0, 16.0, 12.0] {
            for &entity in &bass {
                app.world_mut()
                    .get_mut::<NoteOutline>(entity)
                    .unwrap()
                    .width = width;
            }
            app.update();
            let mesh = &app.world().get::<Mesh2d>(bass[0]).unwrap().0;
            assert!(
                bass.iter()
                    .all(|&e| &app.world().get::<Mesh2d>(e).unwrap().0 == mesh)
            );
            assert_eq!(app.world().get::<Mesh2d>(melody).unwrap().0, melody_mesh);
            assert_eq!(app.world().resource::<OutlineCache>().meshes.len(), 2);
        }
        assert_eq!(app.world().resource::<OutlineCache>().tessellations, 6);
        let circle = app.world_mut().spawn(NoteOutline::default()).id();
        app.update();
        app.world_mut()
            .get_mut::<NoteOutline>(circle)
            .unwrap()
            .resolution = 32;
        app.update();
        assert_eq!(app.world().resource::<OutlineCache>().tessellations, 8);
        assert_eq!(app.world().resource::<OutlineCache>().meshes.len(), 3);
    }

    #[test]
    fn tapering_strokes_share_tessellation_without_rebuilding_per_frame() {
        use bevy::asset::AssetEvent;
        for shape in [
            OutlineShape::Bass(BassShape::Circle),
            OutlineShape::SpawnCircle,
            OutlineShape::Bass(BassShape::Polygon(4)),
            OutlineShape::OutgoingTriangle,
        ] {
            let mut app = app();
            let notes: Vec<_> = (0..3)
                .map(|_| {
                    app.world_mut()
                        .spawn(NoteOutline {
                            shape,
                            width: 14.0,
                            tessellation_width: Some(14.0),
                            ..default()
                        })
                        .id()
                })
                .collect();
            app.update();
            let shared = app.world().get::<Mesh2d>(notes[0]).unwrap().0.clone();
            app.world_mut()
                .resource_mut::<Messages<AssetEvent<Mesh>>>()
                .clear();
            for frame in 0..20 {
                for (index, &entity) in notes.iter().enumerate() {
                    app.world_mut()
                        .get_mut::<NoteOutline>(entity)
                        .unwrap()
                        .width = 14.0 - ((frame + index) as f32).min(11.5);
                }
                app.update();
                for &entity in &notes {
                    assert_eq!(app.world().get::<Mesh2d>(entity).unwrap().0, shared);
                    let handle = app
                        .world()
                        .get::<MeshMaterial2d<OutlineMaterial>>(entity)
                        .unwrap();
                    let material = app
                        .world()
                        .resource::<Assets<OutlineMaterial>>()
                        .get(&handle.0)
                        .unwrap();
                    assert_eq!(
                        material.stroke.x,
                        app.world().get::<NoteOutline>(entity).unwrap().width
                    );
                }
                assert_eq!(app.world().resource::<OutlineCache>().tessellations, 1);
                assert!(
                    !app.world_mut()
                        .resource_mut::<Messages<AssetEvent<Mesh>>>()
                        .drain()
                        .any(|event| event.is_modified(shared.id()))
                );
            }
            // Editing the configured maximum refreshes the shared mesh exactly once.
            for &entity in &notes {
                app.world_mut()
                    .get_mut::<NoteOutline>(entity)
                    .unwrap()
                    .tessellation_width = Some(20.0);
            }
            app.update();
            assert_eq!(
                app.world().resource::<OutlineCache>().tessellations,
                if shape == OutlineShape::OutgoingTriangle {
                    1
                } else {
                    2
                }
            );
            assert_eq!(app.world().resource::<OutlineCache>().meshes.len(), 1);
        }
    }

    #[test]
    fn expansion_and_fading_update_uniforms_without_uploading_mesh_buffers() {
        use bevy::asset::AssetEvent;
        let mut app = app();
        let note = app.world_mut().spawn(NoteOutline::default()).id();
        app.update();
        let mesh = app.world().get::<Mesh2d>(note).unwrap().0.clone();
        let material = app
            .world()
            .get::<MeshMaterial2d<OutlineMaterial>>(note)
            .unwrap()
            .0
            .clone();
        app.world_mut()
            .resource_mut::<Messages<AssetEvent<Mesh>>>()
            .clear();
        app.world_mut()
            .resource_mut::<Messages<AssetEvent<OutlineMaterial>>>()
            .clear();
        for (scale, alpha) in [(40.0, 1.0), (400.0, 0.5), (800.0, 0.5)] {
            app.world_mut().get_mut::<Transform>(note).unwrap().scale = Vec3::splat(scale);
            app.world_mut()
                .get_mut::<NoteOutline>(note)
                .unwrap()
                .color
                .alpha = alpha;
            app.update();
            assert_eq!(app.world().get::<Mesh2d>(note).unwrap().0, mesh);
            assert_eq!(
                app.world()
                    .resource::<Assets<OutlineMaterial>>()
                    .get(&material)
                    .unwrap()
                    .color
                    .alpha,
                alpha
            );
            assert!(
                !app.world_mut()
                    .resource_mut::<Messages<AssetEvent<Mesh>>>()
                    .drain()
                    .any(|e| e.is_modified(mesh.id()))
            );
        }
        app.world_mut()
            .resource_mut::<Messages<AssetEvent<OutlineMaterial>>>()
            .clear();
        app.update();
        assert!(
            !app.world_mut()
                .resource_mut::<Messages<AssetEvent<OutlineMaterial>>>()
                .drain()
                .any(|e| e.is_modified(material.id()))
        );
        assert_eq!(app.world().resource::<OutlineCache>().tessellations, 1);
    }

    #[test]
    #[ignore = "opens a native window and requires a working display/GPU"]
    fn native_closed_meshes_keep_sharp_uniform_corners_and_fixed_strokes_through_expansion() {
        use bevy::{
            render::view::screenshot::{Screenshot, ScreenshotCaptured},
            winit::{WinitPlugin, WinitSettings},
        };
        use std::{
            sync::{Arc, Mutex},
            time::{Duration, Instant},
        };
        type Sample = (usize, f32, f32, f32, usize);
        #[derive(Resource)]
        struct Smoke {
            phase: usize,
            frames: usize,
            pending: bool,
            changed: Instant,
            started: Instant,
            samples: Arc<Mutex<Vec<Sample>>>,
            directory: std::path::PathBuf,
        }
        fn center(index: usize, portrait: bool) -> Vec2 {
            if portrait {
                Vec2::new(
                    -240.0 + (index % 3) as f32 * 240.0,
                    360.0 - (index / 3) as f32 * 240.0,
                )
            } else {
                Vec2::new(
                    -360.0 + (index % 4) as f32 * 240.0,
                    190.0 - (index / 4) as f32 * 190.0,
                )
            }
        }
        fn radius(phase: usize) -> f32 {
            if phase == 0 || phase == 5 { 60.0 } else { 85.0 }
        }
        fn capture(
            event: On<ScreenshotCaptured>,
            mut smoke: ResMut<Smoke>,
            cache: Res<OutlineCache>,
            windows: Query<&Window>,
        ) {
            let image = &event.image;
            image
                .clone()
                .try_into_dynamic()
                .unwrap()
                .to_rgb8()
                .save(
                    smoke
                        .directory
                        .join(format!("note-mesh-{}.png", smoke.phase)),
                )
                .unwrap();
            let size = image.size();
            let window = windows.single().unwrap();
            let portrait = window.height() > window.width();
            // Screenshots use physical surface pixels. The compositor can retain
            // its old surface size while the app requests a new logical viewport.
            let pixel_scale = size.as_vec2() / Vec2::new(window.width(), window.height());
            let origin = center(3, portrait);
            let half_side = radius(smoke.phase) * std::f32::consts::FRAC_1_SQRT_2;
            let inset = if smoke.phase < 2 { 3.0 } else { 0.0 };
            let pixel = |world: Vec2| {
                image
                    .get_color_at(
                        (size.x as f32 * 0.5 + world.x * pixel_scale.x) as u32,
                        (size.y as f32 * 0.5 - world.y * pixel_scale.y) as u32,
                    )
                    .unwrap()
                    .to_srgba()
            };
            let edge = pixel(origin + Vec2::new(half_side + inset, 10.0)).green;
            let corner = pixel(origin + Vec2::splat(half_side + inset)).green;
            let closure = pixel(origin - Vec2::splat(half_side + inset)).green;
            let hole = pixel(origin);
            if smoke.phase < 3 {
                assert!(hole.red < 0.01 && hole.green < 0.01 && hole.blue < 0.01);
                let diamond = center(11, portrait);
                assert!(pixel(diamond).green < 0.01, "diamond must remain hollow");
                for tip in [Vec2::X, Vec2::Y, Vec2::NEG_X, Vec2::NEG_Y] {
                    assert!(
                        pixel(diamond + tip * radius(smoke.phase)).green > 0.5,
                        "diamond must retain all four joined tips"
                    );
                }
            }
            let thickness = (-15..=15)
                .filter(|dx| pixel(origin + Vec2::new(half_side + *dx as f32, 10.0)).green > 0.2)
                .count();
            if smoke.phase < 3 || smoke.phase == 5 {
                let cell = center(1, portrait);
                let radius = radius(smoke.phase);
                let progress = [0.0, 0.25, 0.5, 0.75, 0.9, 1.0][smoke.phase];
                let settings = crate::settings::ShapeSettings {
                    outgoing_nose_past_base: smoke.phase >= 4,
                    ..default()
                };
                let (scale, offset) = crate::visualizer::outgoing_triangle_geometry(
                    progress,
                    radius * 3.0_f32.sqrt(),
                    Vec2::new(200.0, 0.0),
                    &settings,
                );
                let base = cell + Vec2::new(-radius * 0.5, 0.0);
                let nose = cell + Vec2::new(scale.x + offset, 0.0);
                assert!(
                    pixel(base).green > 0.5,
                    "outgoing triangle must retain its base"
                );
                assert!(pixel(nose).green > 0.5, "retracted nose must render");
                if base.distance(nose) > 20.0 {
                    assert!(
                        pixel((base + nose) * 0.5).green < 0.01,
                        "triangle must remain hollow"
                    );
                }
                let stroke = if smoke.phase < 2 { 12.0 } else { 4.0 };
                let probe = if stroke > 4.0 { 15 } else { 8 };
                let width = (-probe..=probe)
                    .filter(|dx| pixel(base + Vec2::X * *dx as f32).green > 0.2)
                    .count();
                let expected = if stroke > 4.0 { 11..=13 } else { 3..=5 };
                assert!(
                    expected.contains(&width),
                    "incorrect deformed triangle stroke: {width}"
                );
            }
            smoke.samples.lock().unwrap().push((
                thickness,
                edge,
                corner,
                closure,
                cache.tessellations,
            ));
            smoke.phase += 1;
            smoke.frames = 0;
            smoke.pending = false;
            smoke.changed = Instant::now();
        }
        fn setup(mut commands: Commands) {
            let shapes = [
                OutlineShape::ApproachTriangle,
                OutlineShape::OutgoingTriangle,
                OutlineShape::Bass(BassShape::Circle),
                OutlineShape::Bass(BassShape::Polygon(4)),
                OutlineShape::Bass(BassShape::Polygon(3)),
                OutlineShape::Bass(BassShape::Polygon(5)),
                OutlineShape::Bass(BassShape::Polygon(6)),
                OutlineShape::Bass(BassShape::Polygon(7)),
                OutlineShape::Bass(BassShape::Polygon(8)),
                OutlineShape::Bass(BassShape::Polygon(9)),
                OutlineShape::Bass(BassShape::Heart),
                OutlineShape::NoteDiamond,
            ];
            for shape in shapes {
                commands.spawn(NoteOutline {
                    shape,
                    tessellation_width: match shape {
                        OutlineShape::Bass(_) | OutlineShape::OutgoingTriangle => Some(14.0),
                        _ => None,
                    },
                    color: LinearRgba::new(0.2, 0.8, 0.5, 0.5),
                    ..default()
                });
            }
        }
        fn drive(
            mut commands: Commands,
            mut smoke: ResMut<Smoke>,
            mut notes: Query<(&mut NoteOutline, &mut Transform)>,
            mut window: Single<&mut Window>,
            mut settings: ResMut<crate::settings::VisualSettings>,
            mut exit: MessageWriter<AppExit>,
        ) {
            assert!(
                smoke.started.elapsed() < Duration::from_secs(60),
                "mesh GPU capture timed out"
            );
            if smoke.phase == 6 {
                exit.write(AppExit::Success);
                return;
            }
            if smoke.phase == 5 {
                window.resize_constraints = constraints(720.0, 1000.0);
                window.resolution.set(720.0, 1000.0);
            }
            settings.bloom_amount = match smoke.phase {
                3 => 0.5,
                4 => 1.0,
                _ => 0.0,
            };
            for (i, (mut outline, mut transform)) in notes.iter_mut().enumerate() {
                outline.width = if smoke.phase < 2 { 12.0 } else { 4.0 };
                transform.translation = center(i, smoke.phase == 5).extend(0.0);
                // Align the quadrilateral and its closing corner with the pixel probes.
                transform.rotation = if outline.shape == OutlineShape::Bass(BassShape::Polygon(4)) {
                    Quat::from_rotation_z(3.0 * std::f32::consts::FRAC_PI_4)
                } else {
                    Quat::IDENTITY
                };
                transform.scale = Vec3::splat(radius(smoke.phase));
                if outline.shape == OutlineShape::OutgoingTriangle {
                    let settings = crate::settings::ShapeSettings {
                        outgoing_nose_past_base: smoke.phase >= 4,
                        ..default()
                    };
                    let progress = [0.0, 0.25, 0.5, 0.75, 0.9, 1.0][smoke.phase];
                    let (scale, offset) = crate::visualizer::outgoing_triangle_geometry(
                        progress,
                        radius(smoke.phase) * 3.0_f32.sqrt(),
                        Vec2::new(200.0, 0.0),
                        &settings,
                    );
                    transform.scale = scale;
                    transform.translation.x += offset;
                }
            }
            smoke.frames += 1;
            let delay = if smoke.phase == 0 { 3.0 } else { 0.6 };
            if !smoke.pending && smoke.frames >= 32 && smoke.changed.elapsed().as_secs_f32() > delay
            {
                smoke.pending = true;
                commands
                    .spawn(Screenshot::primary_window())
                    .observe(capture);
            }
        }
        let samples = Arc::new(Mutex::new(Vec::new()));
        let directory =
            std::env::temp_dir().join(format!("oscili-note-meshes-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let now = Instant::now();
        fn constraints(width: f32, height: f32) -> bevy::window::WindowResizeConstraints {
            bevy::window::WindowResizeConstraints {
                min_width: width,
                max_width: width,
                min_height: height,
                max_height: height,
            }
        }
        let mut app = App::new();
        app.insert_resource(ClearColor(Color::BLACK))
            .insert_resource(WinitSettings::continuous())
            .init_resource::<crate::settings::VisualSettings>()
            .init_resource::<crate::player::MusicPlayer>()
            .insert_resource(Smoke {
                phase: 0,
                frames: 0,
                pending: false,
                changed: now,
                started: now,
                samples: samples.clone(),
                directory: directory.clone(),
            })
            .add_plugins((
                DefaultPlugins
                    .set(WindowPlugin {
                        primary_window: Some(Window {
                            title: "Oscili closed note meshes".into(),
                            resolution: (1000, 640).into(),
                            resize_constraints: constraints(1000.0, 640.0),
                            ..default()
                        }),
                        ..default()
                    })
                    .set(WinitPlugin {
                        run_on_any_thread: true,
                    }),
                bevy_egui::EguiPlugin::default(),
                crate::settings::VisualSettingsPlugin,
                crate::bloom::SceneBloomPlugin,
                NoteOutlinePlugin,
            ))
            .add_systems(Startup, setup)
            .init_resource::<crate::studio_ui::Sidebar>()
            .init_resource::<crate::mu_twin::comparison::Studio>()
            .add_systems(
                bevy_egui::EguiPrimaryContextPass,
                crate::toolbar.run_if(crate::toolbars_visible),
            )
            .add_systems(Update, (drive, sync_meshes).chain());
        crate::configure_frame_schedules(&mut app);
        assert!(app.run().is_success());
        let samples = samples.lock().unwrap();
        assert_eq!(samples.len(), 6);
        for &(width, edge, corner, closure, _) in &samples[..2] {
            assert!((11..=13).contains(&width), "12px stroke measured {width}");
            assert!(edge > 0.5, "shader must draw the stroke");
            assert!(
                (edge - corner).abs() < 0.02 && (edge - closure).abs() < 0.02,
                "uneven corners: {edge}, {corner}, {closure}"
            );
        }
        assert!((3..=5).contains(&samples[2].0));
        assert!((3..=5).contains(&samples[5].0));
        assert_eq!(samples[0].4, 12);
        assert_eq!(samples[1].4, 12);
        // Bass/drum and line widths animate without rebuilding their geometry.
        assert_eq!(samples[2].4, 14);
        assert_eq!(samples[5].4, 14);
        println!(
            "Closed note meshes verified through expansion, width edits, bloom and portrait resize; screenshots: {}",
            directory.display()
        );
    }
}
