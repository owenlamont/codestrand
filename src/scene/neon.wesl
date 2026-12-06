import bevy_pbr::render::{
    forward_io::{Vertex, decompress_vertex},
    mesh_functions::{get_world_from_local, mesh_position_local_to_clip},
    mesh_view_bindings::view,
};

struct Ribbon {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) @interpolate(flat) half_length: f32,
    @location(2) coverage: f32,
}

@group(3) @binding(0) var<uniform> tint: vec4<f32>;

@vertex
fn vertex(input: Vertex) -> Ribbon {
    let v = decompress_vertex(input, input.instance_index);
    let model = get_world_from_local(input.instance_index);
    let aspect = max(length(model[2].xyz) / max(length(model[0].xyz), 0.000001), 0.000001);
    let clip = mesh_position_local_to_clip(model, vec4(v.position.x, 0.5, v.position.z, 1.0));
    // Project one core width along each axis to find the pixel footprint on the plane.
    let w = max(abs(clip.w), 0.0001);
    let px = 0.5 * view.viewport.zw / w;
    let dx = view.clip_from_world * model[0];
    let dz = view.clip_from_world * model[2] / aspect;
    let x = (dx.xy - clip.xy / w * dx.w) * px;
    let z = (dz.xy - clip.xy / w * dz.w) * px;
    let area = max(abs(x.x * z.y - x.y * z.x), 0.000001);
    let footprint = vec2(dot(abs(z), vec2(1.0)), dot(abs(x), vec2(1.0))) / area;
    // Leave one pixel for the filter and MSAA samples. Bound overdraw at grazing angles.
    let pad = min(footprint, 4.0 / max(vec2(length(x), length(z)), vec2(0.0001)));
    let point = vec2(v.position.x, v.position.z * aspect) + sign(v.position.xz) * pad;
    var out: Ribbon;
    out.position = mesh_position_local_to_clip(model, vec4(point.x, 0.5, point.y / aspect, 1.0));
    // At grazing angles both plane axes project along the stroke. Give the proxy
    // a screen-normal pixel of support and preserve the true projected energy.
    let normal = vec2(z.y, -z.x) / max(length(z), 0.000001);
    let across = dot(x, normal);
    let width = 2.0 * (2.2 + pad.x) * abs(across);
    let shift = sign(v.position.x * across) * max(1.0 - width, 0.0);
    out.position = vec4(out.position.xy + normal * shift * out.position.w / view.viewport.zw, out.position.zw);
    out.coverage = min(width, 1.0);
    out.point = point;
    out.half_length = max(0.5 * aspect - 2.2, 0.0);
    return out;
}

// Integral of the unit core and `halo` times its quadratic halo, measured from the centre.
fn integrated_profile(x: f32, halo: f32) -> f32 {
    let r = abs(x);
    let t = clamp((2.2 - r) / 1.7, 0.0, 1.0);
    return sign(x) * (min(r, 0.5) + halo * (0.44 * 1.7 / 3.0) * (1.0 - t * t * t));
}

fn filtered_profile(distance: f32, pixel: f32, halo: f32) -> f32 {
    return (integrated_profile(distance + 0.5 * pixel, halo) - integrated_profile(distance - 0.5 * pixel, halo)) / pixel;
}

// Light the ribbon leaves in this pixel, with `halo` 1 for a glow and 0 for ink.
fn light(in: Ribbon, halo: f32) -> f32 {
    let offset = vec2(in.point.x, sign(in.point.y) * max(abs(in.point.y) - in.half_length, 0.0));
    let d = length(offset);
    // Differentiate the coordinates before taking their absolute distance at a cap.
    let normal = select(vec2(1.0, 0.0), offset / max(d, 0.0001), d > 0.0001);
    let pixel = max(abs(dot(normal, dpdx(in.point))) + abs(dot(normal, dpdy(in.point))), 0.0001);
    let extent = max(fwidth(in.point), vec2(0.0001));
    let body = filtered_profile(in.point.x, extent.x, halo);
    let resolved = min(body, filtered_profile(d, pixel, halo));
    // When a cap fits inside a pixel, spread its energy along the axis as well.
    // One semicircle's integrated light divided by the strip's light per unit length.
    let cap_length = 0.5 * 3.14159265 * (0.125 + halo * 0.44 * (0.5 * 1.7 / 3.0 + 1.7 * 1.7 / 12.0)) / (0.5 + halo * 0.44 * 1.7 / 3.0);
    let end = in.half_length + cap_length;
    let overlap = min(end, in.point.y + 0.5 * extent.y) - max(-end, in.point.y - 0.5 * extent.y);
    let unresolved = body * clamp(overlap / extent.y, 0.0, 1.0);
    let level = mix(resolved, unresolved, smoothstep(1.0, 3.0, extent.y));
    return in.coverage * clamp(level, 0.0, 1.0);
}

@fragment
fn glow(in: Ribbon) -> @location(0) vec4<f32> {
    return vec4(tint.rgb * tint.a * light(in, 1.0), 1.0);
}

@fragment
fn ink(in: Ribbon) -> @location(0) vec4<f32> {
    return vec4(tint.rgb, tint.a * light(in, 0.0));
}
