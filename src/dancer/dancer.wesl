import bevy_sprite_render::mesh2d::functions as mesh_functions;

struct DancerMaterial {
    color: vec4<f32>,
    // Transition fraction, logical-pixel width, point offset, reserved.
    animation: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> material: DancerMaterial;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var points: texture_2d<u32>;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) reference: vec3<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) opacity: f32,
};

fn point_texel(index: u32, column: u32) -> vec4<u32> {
    // Match POINTS_PER_ROW in render.rs. Each point occupies two adjacent texels.
    let x = 2u * (index % 512u) + column;
    let y = index / 512u;
    return textureLoad(points, vec2<i32>(i32(x), i32(y)), 0);
}

fn point_position(index: u32) -> vec2<f32> {
    let endpoints = bitcast<vec4<f32>>(point_texel(index, 0u));
    return mix(endpoints.xy, endpoints.zw, material.animation.x);
}

// DTW matching can give neighboring points identical positions at alpha 0 or 1.
// Walk only this stroke, retaining the correspondence as those points separate.
// Open endpoints point to themselves; entirely collapsed strokes return zero.
fn neighbor_direction(index: u32, position: vec2<f32>, topology: vec4<u32>, forward: bool) -> vec2<f32> {
    var current = index;
    var neighbors = topology.xy;
    for (var step = 0u; step < topology.z; step += 1u) {
        let next = select(neighbors.x, neighbors.y, forward);
        if next == current || next == index { break; }
        let delta = point_position(next) - position;
        let length_squared = dot(delta, delta);
        if length_squared > 0.000000000001 {
            return delta * inverseSqrt(length_squared);
        }
        current = next;
        neighbors = point_texel(current, 1u).xy;
    }
    return vec2(0.0);
}

@vertex
fn vertex(input: Vertex) -> VertexOutput {
    let index = u32(input.reference.x) + u32(material.animation.z);
    let position = point_position(index);
    // Previous/next point, maximum neighbor walk, interior fade kind.
    let topology = point_texel(index, 1u);
    var incoming = -neighbor_direction(index, position, topology, false);
    var outgoing = neighbor_direction(index, position, topology, true);
    if dot(incoming, incoming) < 0.5 { incoming = outgoing; }
    if dot(outgoing, outgoing) < 0.5 { outgoing = incoming; }
    let normal_in = vec2(-incoming.y, incoming.x);
    let normal_out = vec2(-outgoing.y, outgoing.x);
    let sum = normal_in + normal_out;
    var offset = normal_out;
    let sum_squared = dot(sum, sum);
    if sum_squared > 0.000001 {
        let miter = sum * inverseSqrt(sum_squared);
        // Bound acute corners and reversals: never emit NaNs or long spikes.
        offset = miter / max(dot(miter, normal_out), 0.25);
    }
    let model = mesh_functions::get_world_from_local(input.instance_index);
    let scale = vec2(length(model[0].xy), length(model[1].xy));
    let axis_x = model[0].xy / max(scale.x, 0.000001);
    let axis_y = model[1].xy / max(scale.y, 0.000001);
    var world = mesh_functions::mesh2d_position_local_to_world(model, vec4(position, 0.0, 1.0));
    let extrusion = offset * input.reference.y * material.animation.y * 0.5;
    // The centerline follows dancer fitting; stroke width stays in logical pixels.
    world = vec4(world.xy + axis_x * extrusion.x + axis_y * extrusion.y, world.zw);
    let kind = topology.w;
    var opacity = 1.0;
    if kind == 1u { opacity = 1.0 - material.animation.x; }
    if kind == 2u { opacity = material.animation.x; }
    return VertexOutput(mesh_functions::mesh2d_position_world_to_clip(world), opacity);
}

@fragment
fn fragment(input: VertexOutput) -> @location(0) vec4<f32> {
    if input.opacity <= 0.0 { discard; }
    return vec4(material.color.rgb, material.color.a * input.opacity);
}
