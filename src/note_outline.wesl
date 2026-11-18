import bevy_sprite_render::mesh2d::functions as mesh_functions;

struct OutlineMaterial {
    color: vec4<f32>,
    // Logical-pixel width; y selects the analytic outgoing triangle.
    stroke: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> material: OutlineMaterial;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(2) extrusion: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) @interpolate(flat) shape_scale: vec2<f32>,
};

@vertex
fn vertex(input: Vertex) -> VertexOutput {
    let model = mesh_functions::get_world_from_local(input.instance_index);
    let scale = vec2(length(model[0].xy), length(model[1].xy));
    let axis_x = model[0].xy / max(scale.x, 0.000001);
    let axis_y = model[1].xy / max(scale.y, 0.000001);
    var world = mesh_functions::mesh2d_position_local_to_world(model, vec4(input.position, 1.0));
    var output: VertexOutput;
    output.local = vec2(0.0);
    output.shape_scale = max(scale, vec2(0.000001));
    if material.stroke.y > 0.5 {
        // One quad encloses the triangle plus its bounded miter joins. Reflected
        // model axes support a nose that crosses the base without flipping UVs.
        let half_width = material.stroke.x * 0.5;
        let extent = vec2(scale.x * 0.75, scale.y * 0.8660254) + vec2(4.0 * half_width + 2.0);
        output.local = vec2(scale.x * 0.25, 0.0) + input.position.xy * extent;
        let origin = mesh_functions::mesh2d_position_local_to_world(model, vec4(0.0, 0.0, 0.0, 1.0));
        world = vec4(origin.xy + axis_x * output.local.x + axis_y * output.local.y, origin.zw);
    } else {
        // Lyon centerlines scale with the entity; extrusion only rotates.
        world = vec4(world.xy + (axis_x * input.extrusion.x + axis_y * input.extrusion.y) * material.stroke.x * 0.5, world.zw);
    }
    output.position = mesh_functions::mesh2d_position_world_to_clip(world);
    return output;
}

fn inward_normal(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> {
    let edge = b - a;
    return vec2(-edge.y, edge.x) / max(length(edge), 0.00000000000000000001);
}

fn clipped_corner(p: vec2<f32>, corner: vec2<f32>, a: vec2<f32>, b: vec2<f32>, limit: f32) -> f32 {
    let sum = a + b;
    let outward = -sum / max(length(sum), 0.00000000000000000001);
    return dot(p - corner, outward) - limit;
}

@fragment
fn fragment(input: VertexOutput) -> @location(0) vec4<f32> {
    if material.stroke.y < 0.5 {
        return material.color;
    }
    let tip = vec2(input.shape_scale.x, 0.0);
    let top = vec2(-0.5 * input.shape_scale.x, 0.8660254 * input.shape_scale.y);
    let bottom = vec2(top.x, -top.y);
    let a = inward_normal(tip, top);
    let b = inward_normal(top, bottom);
    let c = inward_normal(bottom, tip);
    let distance = min(dot(input.local - tip, a), min(dot(input.local - top, b), dot(input.local - bottom, c)));
    let half_width = material.stroke.x * 0.5;
    let clip = max(clipped_corner(input.local, tip, c, a, 4.0 * half_width),
        max(clipped_corner(input.local, top, a, b, 4.0 * half_width),
            clipped_corner(input.local, bottom, b, c, 4.0 * half_width)));
    let band = max(abs(distance) - half_width, clip);
    let antialias = max(fwidth(band), 0.5);
    let coverage = 1.0 - smoothstep(-antialias * 0.5, antialias * 0.5, band);
    if coverage <= 0.0 {
        discard;
    }
    return vec4(material.color.rgb, material.color.a * coverage);
}
