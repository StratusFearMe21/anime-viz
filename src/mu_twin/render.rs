//! Compose all gradients in the phone's display-color space, then convert the
//! completed pixel to linear HDR for the scene camera. A tile lists only the
//! lights that can cover it, even when hundreds of tiny sparkles are alive.
use bevy::{
    asset::RenderAssetUsages,
    prelude::*,
    render::{
        render_resource::{AsBindGroup, ShaderType},
        storage::ShaderBuffer,
    },
    shader::ShaderRef,
    sprite_render::Material2d,
};

pub(super) const FIELD_CAPACITY: usize = 24;
#[derive(Clone, ShaderType, Default)]
pub(super) struct CurrentField {
    pub lobes: [Vec4; FIELD_CAPACITY],
    pub palette_a: Vec4, // RGB and body presence
    pub palette_b: Vec4, // RGB and source phase
    pub theme: [Vec4; 3],
    pub next_theme: [Vec4; 3],
    pub optics: Vec4, // backdrop, accent exposure, foreground tint mix, transition style
    pub star: Vec4,
    pub wipe_color: Vec4,
    pub grid: Vec4,   // viewport width, height, tile width, column count
    pub params: Vec4, // lobe count and inverse short edge
}
impl CurrentField {
    pub fn cloud(&mut self, point: Vec2, radius: f32, strength: f32) {
        let count = self.params.x as usize;
        if strength > 0.001 && count < FIELD_CAPACITY {
            self.lobes[count] = point.extend(radius).extend(strength);
            self.params.x += 1.0;
        }
    }
}
#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub(super) struct MuMaterial {
    #[uniform(0)]
    pub field: CurrentField,
    #[storage(1, read_only)]
    lights: Handle<ShaderBuffer>,
    #[storage(2, read_only)]
    tiles: Handle<ShaderBuffer>,
}
impl Material2d for MuMaterial {
    fn vertex_shader() -> ShaderRef {
        "embedded://oscili_bevy/mu_twin/mu_twin.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        Self::vertex_shader()
    }
}
impl MuMaterial {
    pub fn new(buffers: &mut Assets<ShaderBuffer>) -> Self {
        Self {
            field: default(),
            lights: buffers.add(ShaderBuffer::new(
                vec![[0_f32; 12]],
                RenderAssetUsages::default(),
            )),
            tiles: buffers.add(ShaderBuffer::new(
                vec![0_u32; 2],
                RenderAssetUsages::default(),
            )),
        }
    }
    pub fn upload(
        &mut self,
        mut field: CurrentField,
        batch: LightBatch,
        viewport: Vec2,
        buffers: &mut Assets<ShaderBuffer>,
    ) {
        let tile = (viewport.min_element() / 20.0)
            .max(viewport.max_element() / 128.0)
            .max(16.0)
            .ceil();
        let dims = (viewport / tile).ceil().as_uvec2().max(UVec2::ONE);
        let n = (dims.x * dims.y) as usize;
        let mut counts = vec![0u32; n + 1];
        let tile_range = |rect: Rect| {
            let lower = ((rect.min + viewport * 0.5) / tile)
                .floor()
                .max(Vec2::ZERO)
                .as_uvec2()
                .min(dims);
            let upper = ((rect.max + viewport * 0.5) / tile)
                .ceil()
                .max(Vec2::ZERO)
                .as_uvec2()
                .min(dims);
            (lower.y..upper.y)
                .flat_map(move |y| (lower.x..upper.x).map(move |x| (y * dims.x + x) as usize))
        };
        for &rect in &batch.bounds {
            for slot in tile_range(rect) {
                counts[slot + 1] += 1;
            }
        }
        counts[0] = counts.len() as u32;
        for slot in 1..counts.len() {
            counts[slot] += counts[slot - 1];
        }
        let mut table = counts.clone();
        table.resize(counts[n] as usize, 0);
        for (i, &rect) in batch.bounds.iter().enumerate() {
            for slot in tile_range(rect) {
                table[counts[slot] as usize] = i as u32;
                counts[slot] += 1;
            }
        }
        if let Some(mut buf) = buffers.get_mut(&self.tiles) {
            let reserved = buf.buffer_size();
            buf.clear();
            buf.extend_from_slice(&table);
            buf.resize_buffer(reserved.max((table.len() * 4).next_power_of_two() as u64));
        }
        if let Some(mut buf) = buffers.get_mut(&self.lights) {
            let reserved = buf.buffer_size();
            buf.clear();
            if batch.records.is_empty() {
                buf.extend_from_slice(&[[0.0_f32; 12]]);
            } else {
                buf.extend_from_slice(&batch.records);
            }
            buf.resize_buffer(
                reserved.max((batch.records.len().max(1) * 48).next_power_of_two() as u64),
            );
        }
        field.grid = Vec4::new(viewport.x, viewport.y, tile, dims.x as f32);
        field.params.y = 1.0 / viewport.min_element();
        self.field = field;
    }
}
#[derive(Clone, Copy)]
pub(super) enum Shape {
    Light,
    Sparkle,
    Stroke,
    Ring,
    Diamond,
    Rim,
    Wisp,
    Arc,
    Chevron,
}
#[derive(Default)]
pub(super) struct LightBatch {
    records: Vec<[f32; 12]>,
    bounds: Vec<Rect>,
}
impl LightBatch {
    #[cfg(test)]
    pub(super) fn records(&self) -> &[[f32; 12]] {
        &self.records
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
    pub fn twin(&mut self, p: Vec2, r: f32, color: Vec3, shape: Shape) {
        let c = color * std::f32::consts::FRAC_1_SQRT_2;
        self.dot(p, r, c, shape);
        self.dot(Vec2::new(-p.x, p.y), r, c, shape);
    }
    pub fn dot(&mut self, p: Vec2, r: f32, color: Vec3, shape: Shape) {
        self.quad(p, Vec2::X * r, Vec2::Y * r, color, shape)
    }
    pub fn stroke(&mut self, start: Vec2, end: Vec2, width: f32, color: Vec3) {
        let line = end - start;
        if let Some(axis) = line.try_normalize() {
            self.quad(
                (start + end) * 0.5,
                line * 0.61,
                axis.perp() * (width * 2.9).max(1.0),
                color,
                Shape::Stroke,
            );
        }
    }
    // A single analytic stroke spans the corner. Its arc-length interval and
    // endpoint caps share one coverage value, including where the rim wraps.
    pub fn rim(&mut self, ends: [Vec2; 2], arc: Vec3, bounds: Rect, c: Vec3) {
        self.records.push([
            ends[0].x,
            ends[0].y,
            ends[1].x,
            ends[1].y,
            arc.x,
            arc.y,
            Shape::Rim as u8 as f32,
            arc.z,
            c.x,
            c.y,
            c.z,
            0.0,
        ]);
        self.bounds.push(bounds);
    }

    pub fn quad(&mut self, p: Vec2, x: Vec2, y: Vec2, c: Vec3, shape: Shape) {
        let a = x.length();
        let b = y.length();
        if a <= 0.0 || b <= 0.0 || c.max_element() < 0.001 {
            return;
        }
        let axis = x / a;
        self.records.push([
            p.x,
            p.y,
            1.0 / a,
            1.0 / b,
            axis.x,
            axis.y,
            shape as u8 as f32,
            a / b,
            c.x,
            c.y,
            c.z,
            0.0,
        ]);
        let extent = x.abs() + y.abs();
        self.bounds.push(Rect::from_corners(p - extent, p + extent));
    }
}
