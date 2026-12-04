// The location puck's shapes (see `puck.rs`): discs with a stroke and a halo, and the heading cone.
//
// A shape lies in a plane of its own: the screen around the puck (units: physical px) or the ground around it (units:
// metres). A homography maps each pixel of the target into that plane, so a disc on the ground is exact at any pitch,
// and the fragment shader measures everything there, then turns distances back into physical px with the map's own
// derivative (analytic, not from screen derivatives): every edge is a linear ramp one physical px wide.

struct Globals {
    // 2 / the viewport's logical size (logical px → clip space), physical px per logical px, unused.
    to_clip: vec4<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;

const HALF_PI: f32 = 1.5707964;
const SQRT_2: f32 = 1.4142135;
// The Gaussian σ of the pixel filter halos are drawn with, 1 / √(2π) physical px, as box and circle shadows.
const PIXEL_SIGMA: f32 = 0.3989423;
// A vertex that draws nothing.
const HIDDEN: vec4<f32> = vec4<f32>(-2.0, -2.0, 0.0, 1.0);
const DISC: u32 = 0u;
const CONE: u32 = 1u;

struct PuckIn {
    // The homography from physical px to the shape's plane, by rows.
    @location(0) row0: vec4<f32>,
    @location(1) row1: vec4<f32>,
    @location(2) row2: vec4<f32>,
    // Left, top, right, bottom, physical px.
    @location(3) bounds: vec4<f32>,
    // Straight alpha.
    @location(4) fill: vec4<f32>,
    @location(5) stroke: vec4<f32>,
    @location(6) halo: vec4<f32>,
    @location(7) size: vec4<f32>,
    @location(8) kind: vec4<u32>,
}

struct PuckOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) row0: vec4<f32>,
    @location(1) @interpolate(flat) row1: vec4<f32>,
    @location(2) @interpolate(flat) row2: vec4<f32>,
    // Premultiplied.
    @location(3) @interpolate(flat) fill: vec4<f32>,
    @location(4) @interpolate(flat) stroke: vec4<f32>,
    @location(5) @interpolate(flat) halo: vec4<f32>,
    @location(6) @interpolate(flat) size: vec4<f32>,
    @location(7) @interpolate(flat) kind: u32,
}

@vertex
fn vs_puck(@builtin(vertex_index) v: u32, s: PuckIn) -> PuckOut {
    var out: PuckOut;
    let ratio = globals.to_clip.z;
    if s.bounds.z <= s.bounds.x || s.bounds.w <= s.bounds.y || ratio <= 0.0 {
        out.position = HIDDEN;
        return out;
    }
    // Corner `v` of the strip: (0, 0), (1, 0), (0, 1), (1, 1).
    let corner = vec2<f32>(f32(v & 1u), f32(v >> 1u));
    let p = mix(s.bounds.xy, s.bounds.zw, corner) / ratio;
    out.position = vec4<f32>(p.x * globals.to_clip.x - 1.0, 1.0 - p.y * globals.to_clip.y, 0.0, 1.0);
    out.row0 = s.row0;
    out.row1 = s.row1;
    out.row2 = s.row2;
    out.fill = vec4<f32>(s.fill.rgb * s.fill.a, s.fill.a);
    out.stroke = vec4<f32>(s.stroke.rgb * s.stroke.a, s.stroke.a);
    out.halo = vec4<f32>(s.halo.rgb * s.halo.a, s.halo.a);
    out.size = s.size;
    out.kind = s.kind.x;
    return out;
}

// The error function, to 5e-4 (Abramowitz and Stegun 7.1.27), as in `symbols.wgsl`.
fn erf(x: f32) -> f32 {
    let a = abs(x);
    let p = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    let p2 = p * p;
    return sign(x) * (1.0 - 1.0 / (p2 * p2));
}

// A disc of radius `r` blurred by a Gaussian of σ `sigma`, at distance `d` from its centre (px): as `circles.wgsl`
// computes circle shadows, within 0.4% of the exact blur.
fn blurred_disc(d: f32, r: f32, sigma: f32) -> f32 {
    let k = 1.0 / (sigma * SQRT_2);
    let half = min(r, 3.0 * sigma);
    var sum = 0.0;
    var weight = 0.0;
    for (var n = 0; n < 4; n++) {
        let y = (f32(n) + 0.5) * 0.25 * half;
        let w = exp(-0.5 * (y / sigma) * (y / sigma));
        let chord = sqrt(max(r * r - y * y, 0.0));
        sum += w * (erf((chord - d) * k) - erf((-chord - d) * k));
        weight += w;
    }
    return 0.5 * sum / weight * erf(half * k);
}

@fragment
fn fs_puck(in: PuckOut) -> @location(0) vec4<f32> {
    let p = vec3<f32>(in.position.xy, 1.0);
    let h = vec3<f32>(dot(in.row0.xyz, p), dot(in.row1.xyz, p), dot(in.row2.xyz, p));
    // Above the horizon, for a shape on the ground: the pixel sees no ground.
    if h.z <= 0.0 {
        return vec4<f32>(0.0);
    }
    let q = h.xy / h.z;
    let d = length(q);
    // How far the plane moves per physical px along the direction away from the centre: the homography's derivative,
    // applied to that direction.
    let dx = (in.row0.xy - q.x * in.row2.xy) / h.z;
    let dy = (in.row1.xy - q.y * in.row2.xy) / h.z;
    let n = select(vec2<f32>(1.0, 0.0), q / d, d > 0.0);
    let per_px = max(length(n.x * dx + n.y * dy), 1e-12);
    if in.kind == CONE {
        // The cone points along the plane's −y; `size` holds its length (plane units) and half its angle (radians).
        let off_axis = abs(atan2(q.x, -q.y)) - in.size.y;
        // From its nearer straight edge (negative inside), or from its tip beyond a right angle past the edge.
        let edge = select(d, d * sin(off_axis), off_axis < HALF_PI) / per_px;
        let fade = 1.0 - smoothstep(0.0, in.size.x, d);
        return in.fill * (clamp(0.5 - edge, 0.0, 1.0) * fade);
    }
    // A disc: `size` holds its radius (plane units), the stroke's width and how far it reaches past the radius (px),
    // and the halo's σ (px). Its distance from the pixel, to first order, is the radial one; but towards the plane's
    // horizon (a disc on the ground, seen far off) the plane runs off to infinity, and to first order the horizon looks
    // like an edge. The disc's equation in homogeneous terms, |h.xy|² − r²·h.z², over its gradient, doesn't see the
    // horizon: the larger of the two is the distance (for a disc on the screen, always the radial one).
    let r = in.size.x;
    let implicit = dot(h.xy, h.xy) - r * r * h.z * h.z;
    let gradient = 2.0 * (h.x * in.row0.xy + h.y * in.row1.xy - r * r * h.z * in.row2.xy);
    let s = max((d - r) / per_px, implicit / max(length(gradient), 1e-20));
    let width = max(in.size.y, 0.0);
    let outset = in.size.z;
    let whole = clamp(0.5 - (s - outset), 0.0, 1.0);
    let fill = min(clamp(0.5 - (s - outset + width), 0.0, 1.0), whole);
    var color = in.fill * fill + in.stroke * (whole - fill);
    if in.halo.a > 0.0 {
        // Under the disc: the whole disc, blurred.
        let sigma = sqrt(in.size.w * in.size.w + PIXEL_SIGMA * PIXEL_SIGMA);
        let radius = max(in.size.x / per_px + outset, 0.0);
        color += in.halo * (blurred_disc(d / per_px, radius, sigma) * (1.0 - color.a));
    }
    return color;
}
