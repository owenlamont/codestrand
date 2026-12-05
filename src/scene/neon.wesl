import bevy_pbr::render::{
    forward_io::{Vertex, decompress_vertex},
    mesh_functions::{get_world_from_local, mesh_position_local_to_clip},
};

struct Ribbon {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) @interpolate(flat) half_length: f32,
}

@group(3) @binding(0) var<uniform> tint: vec4<f32>;

@vertex
fn vertex(input: Vertex) -> Ribbon {
    let v = decompress_vertex(input, input.instance_index);
    let model = get_world_from_local(input.instance_index);
    let aspect = max(length(model[2].xyz) / max(length(model[0].xyz), 0.000001), 0.000001);
    let z = v.position.z * aspect;
    var out: Ribbon;
    out.position = mesh_position_local_to_clip(model, vec4(v.position.x, 0.5, v.position.z, 1.0));
    out.point = vec2(v.position.x, z);
    out.half_length = max(0.5 * aspect - 2.2, 0.0);
    return out;
}

fn coverage(in: Ribbon) -> vec2<f32> {
    // Distance to the finite segment gives its body, joints and tips the same profile.
    let d = length(vec2(in.point.x, max(abs(in.point.y) - in.half_length, 0.0)));
    let aa = min(0.5 * fwidth(d), 0.5);
    let core = 1.0 - smoothstep(0.5 - aa, 0.5 + max(aa, 0.0001), d);
    let halo = 0.44 * pow(clamp((2.2 - d) / 1.7, 0.0, 1.0), 2.0);
    return vec2(core, halo);
}

@fragment
fn fragment(in: Ribbon) -> @location(0) vec4<f32> {
    let weight = coverage(in);
    return vec4(tint.rgb * tint.a * mix(weight.y, 1.0, weight.x), 1.0);
}

@fragment
fn ink(in: Ribbon) -> @location(0) vec4<f32> {
    return vec4(tint.rgb, tint.a * coverage(in).x);
}
