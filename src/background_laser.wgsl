#import bevy_sprite::mesh2d_vertex_output::VertexOutput

struct LaserMaterial {
    color: vec4<f32>,
    // Bolt length, thickness, tail fade fraction and minimum edge softness.
    geometry: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> material: LaserMaterial;

@fragment
fn fragment(mesh: VertexOutput) -> @location(0) vec4<f32> {
    let point = (mesh.uv - vec2(0.5)) * material.geometry.xy;
    let half_size = material.geometry.xy * 0.5;
    // Elliptical caps retain the full thickness even in a tall, narrow viewport.
    let cap = max(min(half_size.x, half_size.y), 0.000001);
    let side = max(half_size.y, 0.000001);
    let distance = length(vec2(max(abs(point.x) - (half_size.x - cap), 0.0) / cap, point.y / side)) - 1.0;
    let antialias = max(fwidth(distance), material.geometry.w / side);
    let coverage = 1.0 - smoothstep(-antialias, antialias, distance);
    // Local +x is the head; the entity rotation mirrors leftward bolts.
    let tail = select(1.0, smoothstep(0.0, max(material.geometry.z, 0.000001), mesh.uv.x), material.geometry.z > 0.0);
    return vec4(material.color.rgb, material.color.a * coverage * tail);
}
