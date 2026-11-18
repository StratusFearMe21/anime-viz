import bevy_sprite_render::mesh2d::view_bindings::view;

struct RegionUniforms {
    source: vec4<f32>,
    lab: vec4<f32>,
    viewport: vec4<f32>,
    boosts: vec4<f32>,
};

@group(1) @binding(0) var<uniform> region: RegionUniforms;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) cross: f32,
    @location(1) @interpolate(flat) lightness_boost: f32,
    @location(2) @interpolate(flat) opacity: f32,
    @location(3) @interpolate(flat) base_rgb: vec3<f32>,
};

fn boosted_rgb(boost: f32) -> vec3<f32> {
    if boost <= 0.0 {
        return region.source.rgb;
    }
    let lightness = region.lab.x + boost;
    if lightness >= 1.0 {
        return vec3(1.0);
    }
    // Oklab -> linear sRGB. Keep a/b fixed and match palette's RGB gamut clipping.
    let lms = vec3(lightness) + vec3(
        0.3963377774 * region.lab.y + 0.2158037573 * region.lab.z,
        -0.1055613458 * region.lab.y - 0.0638541728 * region.lab.z,
        -0.0894841775 * region.lab.y - 1.2914855480 * region.lab.z,
    );
    let cubed = lms * lms * lms;
    return clamp(vec3(
        dot(vec3(4.0767416621, -3.3077115913, 0.2309699292), cubed),
        dot(vec3(-1.2684380046, 2.6097574011, -0.3413193965), cubed),
        dot(vec3(-0.0041960863, -0.7034186147, 1.7076147010), cubed),
    ), vec3(0.0), vec3(1.0));
}

@vertex
fn vertex(@builtin(vertex_index) index: u32, @location(0) span: vec4<f32>) -> VertexOutput {
    // A four-vertex triangle strip; all instances share this procedural unit quad.
    let uv = vec2(f32(index & 1u), f32(index >> 1u));
    let along = mix(span.x, span.y, uv.x);
    let cross = (uv.y - 0.5) * region.viewport.x;
    let xy = select(vec2(along, cross), vec2(cross, along), region.viewport.y > 0.5);
    var output: VertexOutput;
    // Match the phase sort key: background -2, dancer -1, notes 0 and above.
    output.position = view.clip_from_world * vec4(xy, -2.0, 1.0);
    output.cross = cross;
    output.lightness_boost = max(span.z - 1.0, 0.0) * region.boosts.x;
    output.opacity = span.w;
    // The center/no-edge color is constant over the whole quad.
    output.base_rgb = boosted_rgb(output.lightness_boost);
    return output;
}

@fragment
fn fragment(input: VertexOutput) -> @location(0) vec4<f32> {
    var edge = 0.0;
    let half_size = region.viewport.x * 0.5;
    let width = half_size * region.viewport.z;
    let distance = max(half_size - abs(input.cross), 0.0);
    if region.boosts.y > 0.0 && width > 0.0
        && (distance < width || region.viewport.z >= 1.0) {
        // Retain the existing <=64 constant-color bands, without any band geometry.
        let steps = region.viewport.w;
        let band = min(floor(distance / width * steps), steps - 1.0);
        edge = 1.0 - band / steps;
    }
    var rgb = input.base_rgb;
    if edge > 0.0 {
        rgb = boosted_rgb(input.lightness_boost + edge * region.boosts.y);
    }
    return vec4(rgb, input.opacity);
}
