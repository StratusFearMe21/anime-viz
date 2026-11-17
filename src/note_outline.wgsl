#import bevy_sprite::mesh2d_functions as mesh_functions

struct OutlineMaterial {
    color: vec4<f32>,
    stroke: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> material: OutlineMaterial;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    // Lyon's stroke extrusion, deliberately independent of the path position.
    @location(2) extrusion: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
};

@vertex
fn vertex(input: Vertex) -> VertexOutput {
    let world_from_local = mesh_functions::get_world_from_local(input.instance_index);
    var world = mesh_functions::mesh2d_position_local_to_world(world_from_local, vec4(input.position, 1.0));
    // Scale the centerline with the entity. Rotate its extrusion without scaling
    // it, keeping the stroke fixed in the scene's logical-pixel coordinates.
    // A zero starting radius is a supported live setting. Keep that degenerate
    // frame finite instead of normalizing a zero-length basis vector.
    let axis_x = world_from_local[0].xy / max(length(world_from_local[0].xy), 0.000001);
    let axis_y = world_from_local[1].xy / max(length(world_from_local[1].xy), 0.000001);
    world = vec4(world.xy + (axis_x * input.extrusion.x + axis_y * input.extrusion.y) * material.stroke.x * 0.5, world.zw);
    var output: VertexOutput;
    output.position = mesh_functions::mesh2d_position_world_to_clip(world);
    return output;
}

@fragment
fn fragment() -> @location(0) vec4<f32> {
    return material.color;
}
