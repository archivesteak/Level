// Circle layers (see `map.rs` for the frame they draw in). Follows `frame.wgsl`.
//
// A circle is a quad around its centre, whose corners the vertex shader moves out on screen: circles face the screen,
// so they stay round and keep their size in dp whatever the map's bearing and pitch. The quad covers the circle, its
// antialiasing and its shadow. The fragment shader shades, in physical px from the circle's centre (distance d):
//
// - The whole circle, fill and stroke, is a disc out to the outer radius R (radius + stroke width): its coverage ramps
//   from 1 to 0 over one px centred on R, widened inwards by the blur (blur × R px), so a blurred edge ends where a
//   sharp one does, and blur 1 leaves only the centre fully covered.
// - The fill covers the disc of the radius, with its own one-px ramp, and never more than the whole circle; the stroke
//   covers the rest, the ring from the radius out. The two coverages split each pixel between them, so their colours
//   add up (a translucent fill never shows the stroke through it, or the other way round).
// - The shadow is the whole circle's disc, moved by the offset on screen (y down, not turned with the map) and blurred
//   by a Gaussian of σ = shadow blur / 2 (as CSS box shadows), combined with the pixel filter as box shadows are
//   (`symbols.rs`). It is drawn under its circle, in the same fragment: circles drawn later cast their shadows over
//   earlier ones.
//
// Circles aren't clipped to their tile (one near a tile's edge reaches into the next tile). Instead each circle is
// drawn by one tile: tiles are built with the points inside their own extent only, and where tiles overlap (a
// coarser tile standing in for missing finer ones), a tile's circle is dropped when a tile drawn after it in the
// layer's clip group covers its centre, as that tile's clip wins over its square for fills and lines.

// One circle layer's paint, at a dynamic offset (in the buffer that holds every layer's). Per-feature values in
// vertices combine with it as in `level_geometry::vertex`: colours multiply, radius and stroke width multiply, blurs and
// the shadow offset add.
struct CirclePaint {
    // Fill colour × opacity, straight alpha.
    color: vec4<f32>,
    // Stroke colour × stroke opacity.
    stroke_color: vec4<f32>,
    // Shadow colour; alpha 0 draws no shadow.
    shadow_color: vec4<f32>,
    // Radius and stroke width in dp, blur (a fraction of the outer radius), shadow blur in dp.
    size: vec4<f32>,
    // Shadow offset in dp, y down (xy).
    shadow_offset: vec4<f32>,
    // Blend factors between per-feature values' zoom stops: fill colour, radius, stroke width, blur; stroke colour,
    // shadow colour, shadow blur, shadow offset.
    t: array<vec4<f32>, 2>,
    // x: the end of the layer's clip group in the tile table.
    group: vec4<u32>,
}

@group(1) @binding(0) var<uniform> circle: CirclePaint;

const SQRT_2: f32 = 1.4142135;
// The Gaussian σ of the pixel filter shadows are drawn with, 1 / √(2π) physical px: its edge has the slope of the
// one-px linear ramp every other edge uses.
const PIXEL_SIGMA: f32 = 0.3989423;
// A vertex that draws nothing: every corner of a hidden circle goes here, so its triangles have no area.
const HIDDEN: vec4<f32> = vec4<f32>(-2.0, -2.0, 0.0, 1.0);

struct CircleOut {
    @builtin(position) position: vec4<f32>,
    // Where the fragment is from the circle's centre (physical px on screen, y down); the radius and the outer radius
    // (with the stroke), in physical px.
    @location(0) shape: vec4<f32>,
    // Premultiplied fill, stroke and shadow colours.
    @location(1) fill: vec4<f32>,
    @location(2) stroke: vec4<f32>,
    @location(3) shadow: vec4<f32>,
    // The shadow's centre from the circle's (physical px, y down) and its σ (physical px); the width of the outer
    // edge's ramp (one px plus the blur).
    @location(4) extra: vec4<f32>,
}

// Whether a tile drawn after tile `index` in the layer's clip group covers `anchor` (world px), so that tile draws the
// circle there. Tested in that tile's units with half a unit to spare: a point's position in a tile covering it is a
// whole number of that tile's units, which rounding here can't move across its edges.
fn covered_later(index: u32, anchor: vec2<f32>) -> bool {
    for (var j = index + 1u; j < circle.group.x; j++) {
        let tile = tiles[j];
        let q = (anchor - tile.xy) / tile.z;
        if all(q >= vec2<f32>(-0.5)) && all(q < vec2<f32>(EXTENT - 0.5)) {
            return true;
        }
    }
    return false;
}

// A circle's corner. Colours are straight alpha; sizes in dp, the blur a fraction of the outer radius.
fn circle_vertex(
    i: u32,
    pos: vec2<i32>,
    corner: vec2<i32>,
    fill: vec4<f32>,
    stroke: vec4<f32>,
    shadow: vec4<f32>,
    radius_dp: f32,
    stroke_dp: f32,
    blur: f32,
    shadow_blur_dp: f32,
    shadow_offset_dp: vec2<f32>,
) -> CircleOut {
    var out: CircleOut;
    let index = tile_index(i);
    let tile = tiles[index];
    let anchor = tile.xy + vec2<f32>(pos) * tile.z;
    let p = globals.world * vec4<f32>(anchor, 0.0, 1.0);
    let ratio = globals.pixel_ratio;
    let radius = max(radius_dp, 0.0) * ratio;
    let outer = radius + max(stroke_dp, 0.0) * ratio;
    // (A point behind the camera is never in view.)
    if p.w <= 0.0 || outer <= 0.0 || max(max(fill.a, stroke.a), shadow.a) <= 0.0 || covered_later(index, anchor) {
        out.position = HIDDEN;
        return out;
    }
    let gaussian = 0.5 * max(shadow_blur_dp, 0.0) * ratio;
    let sigma = sqrt(gaussian * gaussian + PIXEL_SIGMA * PIXEL_SIGMA);
    let offset = shadow_offset_dp * ratio;
    // The circle's ramp ends half a px past its edge; the quad reaches a whole px, so multisampling never clips it.
    var lo = vec2<f32>(-outer - 1.0);
    var hi = vec2<f32>(outer + 1.0);
    if shadow.a > 0.0 {
        // The shadow is below 1/10000 4σ past its disc.
        let reach = outer + 4.0 * sigma + 1.0;
        lo = min(lo, offset - reach);
        hi = max(hi, offset + reach);
    }
    let local = select(lo, hi, corner > vec2<i32>(0));
    // Every corner has the centre's w: the quad is flat to the screen, and its size in px doesn't change with the
    // distance.
    let screen = vec2<f32>(local.x, -local.y) * globals.px_to_clip * p.w;
    out.position = vec4<f32>(p.xy + screen, 0.5 * p.w, p.w);
    out.shape = vec4<f32>(local, radius, outer);
    out.fill = vec4<f32>(fill.rgb * fill.a, fill.a);
    out.stroke = vec4<f32>(stroke.rgb * stroke.a, stroke.a);
    out.shadow = vec4<f32>(shadow.rgb * shadow.a, shadow.a);
    out.extra = vec4<f32>(offset, sigma, 1.0 + clamp(blur, 0.0, 1.0) * outer);
    return out;
}

// Circles whose paint is the same for every feature.
@vertex
fn vs_circle(@location(0) pos: vec2<i32>, @location(1) corner: vec4<i32>, @builtin(instance_index) i: u32) -> CircleOut {
    let s = circle.size;
    let offset = circle.shadow_offset.xy;
    return circle_vertex(i, pos, corner.xy, circle.color, circle.stroke_color, circle.shadow_color, s.x, s.y, s.z, s.w,
        offset);
}

// Circles with per-feature paint (`level_geometry::vertex::CirclePaintVertex`): colours with palette tokens, sizes in
// 1/16 dp and the blur in 1/65535, each blended between its zoom stops by its own factor.
@vertex
fn vs_circle_paint(
    @location(0) pos: vec2<i32>,
    @location(1) corner: vec4<i32>,
    @location(2) color_lower: vec4<f32>,
    @location(3) color_upper: vec4<f32>,
    @location(4) stroke_lower: vec4<f32>,
    @location(5) stroke_upper: vec4<f32>,
    @location(6) shadow_lower: vec4<f32>,
    @location(7) shadow_upper: vec4<f32>,
    // Fill and stroke colours' palette slots, at both stops.
    @location(8) tokens: vec4<u32>,
    @location(9) shadow_token: vec2<u32>,
    // Radius and stroke width, at both stops.
    @location(10) sizes: vec4<u32>,
    // Blur and shadow blur, at both stops.
    @location(11) blurs: vec4<u32>,
    // Shadow offset at the lower stop (xy) and the upper one (zw).
    @location(12) offsets: vec4<i32>,
    @builtin(instance_index) i: u32,
) -> CircleOut {
    let t = circle.t[0];
    let u = circle.t[1];
    let fill = feature_color(color_lower, color_upper, tokens.xy, t.x) * circle.color;
    let stroke = feature_color(stroke_lower, stroke_upper, tokens.zw, u.x) * circle.stroke_color;
    let shadow = feature_color(shadow_lower, shadow_upper, shadow_token, u.y) * circle.shadow_color;
    let radius = mix(f32(sizes.x), f32(sizes.y), t.y) / 16.0 * circle.size.x;
    let stroke_width = mix(f32(sizes.z), f32(sizes.w), t.z) / 16.0 * circle.size.y;
    let blur = mix(f32(blurs.x), f32(blurs.y), t.w) / 65535.0 + circle.size.z;
    let shadow_blur = mix(f32(blurs.z), f32(blurs.w), u.z) / 16.0 + circle.size.w;
    let offset = mix(vec2<f32>(offsets.xy), vec2<f32>(offsets.zw), u.w) / 16.0 + circle.shadow_offset.xy;
    return circle_vertex(i, pos, corner.xy, fill, stroke, shadow, radius, stroke_width, blur, shadow_blur, offset);
}

// The error function, to 5e-4 (Abramowitz and Stegun 7.1.27), as in `symbols.wgsl`.
fn erf(x: f32) -> f32 {
    let a = abs(x);
    let p = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    let p2 = p * p;
    return sign(x) * (1.0 - 1.0 / (p2 * p2));
}

// A disc of radius `r` blurred by a Gaussian of σ `sigma`, at distance `d` from its centre. With the point on the x
// axis, each chord of the disc at height y is blurred across in closed form (erf), and the heights are integrated over
// the Gaussian where it meets the disc (±3σ, or ±r when smaller), with four midpoints on one half (the two halves are
// the same) weighted by the Gaussian and normalised to its mass there. Integrating across the widest chords, where the
// disc's edge bends least, keeps it within 0.4% of the exact blur for every radius and σ: taking the blur across the
// nearest edge alone, as box shadows do, is up to 58% off for discs smaller than their blur.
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
fn fs_circle(in: CircleOut) -> @location(0) vec4<f32> {
    let d = length(in.shape.xy);
    let radius = in.shape.z;
    let outer = in.shape.w;
    // The whole circle: one px centred on its edge, widened inwards by the blur.
    let whole = clamp((outer + 0.5 - d) / in.extra.w, 0.0, 1.0);
    // The fill: one px centred on the radius, within the whole circle; the stroke has the rest.
    let fill = min(clamp(radius + 0.5 - d, 0.0, 1.0), whole);
    var color = in.fill * fill + in.stroke * (whole - fill);
    if in.shadow.a > 0.0 {
        // Under the circle.
        color += in.shadow * (blurred_disc(length(in.shape.xy - in.extra.xy), outer, in.extra.z) * (1.0 - color.a));
    }
    return color;
}
