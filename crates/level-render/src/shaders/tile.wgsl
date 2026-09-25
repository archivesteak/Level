// Tile clipping, and background, fill and line layers (see `map.rs` for the frame they draw).
//
// Every draw of a tile finds the tile's placement and clip depth in the frame's tile table at `tile_index(instance)`.
// The renderer prepends that function, picked per device: the instance index itself where draws pass their tile as
// `first_instance`, otherwise a base set before each draw (an immediate or a uniform at a dynamic offset) plus the
// instance index. So tiles need no other per-draw state, and the same tile can be drawn at several places (world
// copies).
//
// Clipping uses the depth buffer: a prepass writes each tile's clip depth over its square (finer tiles are nearer, so
// they win), then layers draw with depth test `Equal`, so a tile's geometry only lands where that tile won.
//
// Colours are in gamma space (the target view is non-sRGB, so blending happens on stored values, matching design
// tools) and premultiplied by alpha.

struct Globals {
    // World px relative to the camera centre → clip space.
    world: mat4x4<f32>,
    // Physical px per logical px.
    pixel_ratio: f32,
}

@group(0) @binding(0) var<uniform> globals: Globals;
// Per frame tile: its origin in world px relative to the camera centre (xy), logical px per tile unit (z), and its
// clip depth (w).
@group(0) @binding(1) var<uniform> tiles: array<vec4<f32>, 1024>;
// The palette's token colours (gamma-space sRGB, straight alpha) that per-feature colours refer to by slot: slot 0 is
// white (no token), slot n is token n − 1. Per map and frame, so theme switches cross-fade them.
@group(0) @binding(2) var<uniform> palette: array<vec4<f32>, 256>;

// A per-feature colour at the two zoom stops, each times its palette token, blended by `t`.
fn feature_color(lower: vec4<f32>, upper: vec4<f32>, token: vec2<u32>, t: f32) -> vec4<f32> {
    return mix(lower * palette[min(token.x, 255u)], upper * palette[min(token.y, 255u)], t);
}

// One layer's paint, at a dynamic offset. Per-feature values in vertices combine with it as in
// `level_geometry::vertex`: colours and opacity multiply, widths multiply, offsets and blurs add.
struct Paint {
    // The uniform colour × opacity, premultiplied: what plain fills and backgrounds draw.
    premul: vec4<f32>,
    // The uniform colour, straight alpha (multiplies per-feature colours).
    color: vec4<f32>,
    // Blend factors between the lower and upper zoom stop of per-feature values: colour and opacity, line width,
    // line offset, line blur.
    t: vec4<f32>,
    // Line width, offset and blur in dp, then the opacity (fills use it too).
    line: vec4<f32>,
    // Dashes as (start, end) pairs within one period of the pattern, in line widths, two per vec4.
    dash: array<vec4<f32>, 4>,
    // The number of dashes (0: a solid line), the length of the pattern, the share of it that is dashes, and 1 when
    // dashes have round ends (half a width past each end, so zero-length dashes are dots).
    dash_info: vec4<f32>,
}

@group(1) @binding(0) var<uniform> paint: Paint;

const EXTENT: f32 = 4096.0;

// A world position (px relative to the camera centre) in clip space, at the tile's clip depth: z = depth · w, so it
// comes out exact after the perspective divide when pitched.
fn place_world(tile: vec4<f32>, world: vec2<f32>) -> vec4<f32> {
    let p = globals.world * vec4<f32>(world, 0.0, 1.0);
    return vec4<f32>(p.xy, tile.w * p.w, p.w);
}

// A position in tile units in clip space.
fn place(tile: vec4<f32>, pos: vec2<f32>) -> vec4<f32> {
    return place_world(tile, tile.xy + pos * tile.z);
}

// The clip prepass: each tile's square, grown by half a physical pixel so that neighbouring squares overlap rather
// than leave hairline cracks (the overlap is inside both tiles' buffers, so either may draw it).
//
// Positions are `@invariant` wherever depth is compared `Equal`, so drivers compute them the same way in every
// pipeline (the quarter-step clip depths already absorb rounding; this rules out differently fused arithmetic).
@vertex
fn vs_clip(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> @builtin(position) @invariant vec4<f32> {
    let tile = tiles[tile_index(i)];
    let grow = 0.5 / max(tile.z * globals.pixel_ratio, 1e-6);
    let lo = -grow;
    let hi = EXTENT + grow;
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(lo, lo), vec2<f32>(hi, lo), vec2<f32>(lo, hi),
        vec2<f32>(lo, hi), vec2<f32>(hi, lo), vec2<f32>(hi, hi),
    );
    return place(tile, corners[v]);
}

// A triangle over the whole target: resets depth to 1 before another clip group's prepass, and draws backgrounds.
@vertex
fn vs_clear(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((v << 1u) & 2u), f32(v & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 1.0, 1.0);
}

// For the passes that write no colour (their write mask is empty); they must still match the colour attachment.
@fragment
fn fs_none() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}

// Plain fills and backgrounds: the layer's colour.
@fragment
fn fs_paint() -> @location(0) vec4<f32> {
    return paint.premul;
}

@vertex
fn vs_fill(@location(0) pos: vec2<i32>, @builtin(instance_index) i: u32) -> @builtin(position) @invariant vec4<f32> {
    return place(tiles[tile_index(i)], vec2<f32>(pos));
}

struct ColorOut {
    @builtin(position) @invariant position: vec4<f32>,
    // Premultiplied.
    @location(0) color: vec4<f32>,
}

// Fills with per-feature colour (`level_geometry::vertex::FillPaintVertex`): the vertex colour at the two zoom stops
// with their palette tokens, blended, times the layer's colour and opacity.
@vertex
fn vs_fill_paint(
    @location(0) pos: vec2<i32>,
    @location(1) lower: vec4<f32>,
    @location(2) upper: vec4<f32>,
    @location(3) token: vec2<u32>,
    @builtin(instance_index) i: u32,
) -> ColorOut {
    let c = feature_color(lower, upper, token, paint.t.x) * paint.color;
    let a = c.a * paint.line.w;
    var out: ColorOut;
    out.position = place(tiles[tile_index(i)], vec2<f32>(pos));
    out.color = vec4<f32>(c.rgb * a, a);
    return out;
}

@fragment
fn fs_color(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
    return color;
}

// Lines (`level_geometry::LineVertex`; see the shader contract in `level_geometry`).
//
// Distances in the line shaders are in "centre px": physical px at the scale of the camera centre, which are screen
// px when unpitched. `g`, the vertex's clip w, is how many centre px one screen px covers (1 unpitched, more in the
// distance when pitched), so the antialiasing ramp and the thin-line threshold stay one screen px wide.

// `LineVertex::FLAG_CAP` and `LineVertex::FLAG_ROUND`.
const FLAG_CAP: u32 = 2u;
const FLAG_ROUND: u32 = 4u;

struct LineOut {
    @builtin(position) @invariant position: vec4<f32>,
    // Straight colour; alpha with the opacity and the thin-line fade applied.
    @location(0) color: vec4<f32>,
    // x: signed distance from the line's (offset) centre; y: where coverage reaches 0 (the edge of the ramp); z: the
    // width of the antialiasing ramp inside that; all in centre px. w: distance along the line in line widths, for
    // dashes.
    @location(1) shape: vec4<f32>,
    // The line's width in centre px (for round dash ends).
    @location(2) width: f32,
}

fn line_vertex(
    i: u32,
    pos: vec2<i32>,
    extrude_side_flags: vec4<i32>,
    dist: f32,
    color: vec4<f32>,
    width_dp: f32,
    offset_dp: f32,
    blur_dp: f32,
) -> LineOut {
    let tile = tiles[tile_index(i)];
    let ratio = globals.pixel_ratio;
    let anchor = tile.xy + vec2<f32>(pos) * tile.z;
    let m = globals.world;
    let g = max(m[0].w * anchor.x + m[1].w * anchor.y + m[3].w, 1e-6);

    let width = max(width_dp, 0.0) * ratio;
    // Lines thinner than a screen px are drawn one px wide, with alpha scaled by their width: they fade rather than
    // shimmer as they move across pixels.
    let fade = min(width / g, 1.0);
    let half = 0.5 * max(width, g);
    // The ramp ends half a screen px past the line's edge, so it is centred on it: alpha 0.5 at the edge.
    let edge = half + 0.5 * g;
    // The geometry reaches another half px further, so that multisampling never clips the ramp.
    let outset = half + g;
    // One screen px, widened (inwards) by the blur.
    let ramp = (1.0 + max(blur_dp, 0.0) * ratio) * g;
    let offset = offset_dp * ratio;

    let side = f32(extrude_side_flags.z);
    let flags = u32(extrude_side_flags.w);
    var e = vec2<f32>(extrude_side_flags.xy) / 63.0;
    // Segment vertices and fan rims hold unit vectors, rounded to 1/63: renormalised, widths are exact rather than up
    // to 1% off. (Miter tips and square-cap corners are longer on purpose; hubs are zero.)
    if (flags == 0u || (flags & FLAG_ROUND) != 0u) && side != 0.0 {
        e = normalize(e);
    }
    // How far to move from the anchor (centre px), and the signed distance from the offset centre there.
    var shift: vec2<f32>;
    var s: f32;
    if (flags & (FLAG_CAP | FLAG_ROUND)) == (FLAG_CAP | FLAG_ROUND) {
        // Round caps: their rim vertices don't know the line's normal, so they can't follow an offset. Instead the
        // cap shrinks to a half disc of radius (half width − |offset|) around the original endpoint (the hub, at
        // distance |offset| from the offset centre): it stays within the offset line's band and becomes a butt end
        // once the offset reaches half the width. Without an offset it is the exact round cap.
        shift = e * max(outset - abs(offset), 0.0);
        s = select(-offset, select(outset, -outset, offset > 0.0), side != 0.0);
    } else if (flags & FLAG_CAP) != 0u {
        // Square caps: the extrusion is side·n − t at the start of a line (which is at distance 0) and side·n + t at
        // its end, for the segment's normal n and direction t. Solve for n to move the cap along it.
        let c = select(1.0, -1.0, dist == 0.0);
        let t = 0.5 * vec2<f32>(c * e.x + side * e.y, c * e.y - side * e.x);
        shift = e * outset + offset * vec2<f32>(-t.y, t.x);
        s = side * outset;
    } else {
        // Segments and joins: each outline vertex moves by the offset along side · extrude, which is the segment's
        // normal on segments and the miter of the normals at miter tips, so the offset line keeps its joins. Round
        // join rims move radially, which makes their fan the exact join of the offset line when the offset points
        // outwards of the turn. Hubs (side 0, zero extrusion) stay on the joint, |offset| from the offset centre:
        // `s = -offset` there makes the fragment shader cut away the wedge between the joint and the offset line.
        shift = e * (outset + offset * side);
        s = select(-offset, side * outset, side != 0.0);
    }

    let c = color * paint.color;
    var out: LineOut;
    out.position = place_world(tile, anchor + shift / ratio);
    out.color = vec4<f32>(c.rgb, c.a * paint.line.w * fade);
    out.shape = vec4<f32>(s, edge, ramp, dist * tile.z * ratio / max(width, 1e-6));
    out.width = width;
    return out;
}

// Lines whose paint is the same for every feature.
@vertex
fn vs_line(
    @location(0) pos: vec2<i32>,
    @location(1) extrude_side_flags: vec4<i32>,
    @location(2) dist: f32,
    @builtin(instance_index) i: u32,
) -> LineOut {
    return line_vertex(i, pos, extrude_side_flags, dist, vec4<f32>(1.0), paint.line.x, paint.line.y, paint.line.z);
}

// Lines with per-feature paint (`level_geometry::vertex::LinePaintVertex`): colours with palette tokens, and widths,
// offsets and blurs in 1/16 dp, each blended between its zoom stops by its own factor.
@vertex
fn vs_line_paint(
    @location(0) pos: vec2<i32>,
    @location(1) extrude_side_flags: vec4<i32>,
    @location(2) dist: f32,
    @location(3) lower: vec4<f32>,
    @location(4) upper: vec4<f32>,
    @location(5) width: vec2<u32>,
    @location(6) offset: vec2<i32>,
    @location(7) blur: vec2<u32>,
    @location(8) token: vec2<u32>,
    @builtin(instance_index) i: u32,
) -> LineOut {
    let t = paint.t;
    let color = feature_color(lower, upper, token, t.x);
    let w = mix(f32(width.x), f32(width.y), t.y) / 16.0 * paint.line.x;
    let o = mix(f32(offset.x), f32(offset.y), t.z) / 16.0 + paint.line.y;
    let b = mix(f32(blur.x), f32(blur.y), t.w) / 16.0 + paint.line.z;
    return line_vertex(i, pos, extrude_side_flags, dist, color, w, o, b);
}

// Length of [lo, hi] inside [a, b].
fn overlap(lo: f32, hi: f32, a: f32, b: f32) -> f32 {
    return max(min(hi, b) - max(lo, a), 0.0);
}

// How much of a pixel the dashes cover: the pixel's footprint along the line (`footprint` line widths, from
// `fwidth`) box-filtered against the pattern, so dash ends are antialiased, dashes shorter than a pixel fade, and a
// pattern finer than a pixel averages out instead of flickering.
fn dash_coverage(pos: f32, footprint: f32) -> f32 {
    let count = u32(paint.dash_info.x);
    if count == 0u {
        return 1.0;
    }
    let period = paint.dash_info.y;
    if footprint >= period {
        return paint.dash_info.z;
    }
    let half = max(0.5 * footprint, 1e-6);
    let p = pos - floor(pos / period) * period;
    let lo = p - half;
    let hi = p + half;
    var covered = 0.0;
    for (var i = 0u; i < count; i++) {
        let pair = paint.dash[i / 2u];
        let dash = select(pair.xy, pair.zw, (i & 1u) == 1u);
        // The footprint is shorter than the pattern, so the copies one period either side catch any wrap.
        covered += overlap(lo, hi, dash.x, dash.y) + overlap(lo, hi, dash.x - period, dash.y - period) +
            overlap(lo, hi, dash.x + period, dash.y + period);
    }
    return min(covered / (2.0 * half), 1.0);
}

// Coverage of round dashes: each dash is a capsule around its stretch of the centre line, as wide as the line, so its
// ends reach half a width past the dash and a zero-length dash is a dot. The antialiasing ramp applies to the distance
// from the nearest capsule's axis, which rounds the ends exactly. A pattern finer than a pixel averages out.
fn round_dash_coverage(shape: vec4<f32>, footprint: f32, width: f32) -> f32 {
    let across = clamp((shape.y - abs(shape.x)) / shape.z, 0.0, 1.0);
    let count = u32(paint.dash_info.x);
    let period = paint.dash_info.y;
    if footprint >= period {
        return across * paint.dash_info.z;
    }
    let p = shape.w - floor(shape.w / period) * period;
    // Distance along the line to the nearest dash, in line widths (0 inside one). The copies one period either side
    // catch the ends of dashes that wrap.
    var along = period;
    for (var i = 0u; i < count; i++) {
        let pair = paint.dash[i / 2u];
        let dash = select(pair.xy, pair.zw, (i & 1u) == 1u);
        for (var k = -1; k <= 1; k++) {
            let shift = f32(k) * period;
            along = min(along, max(max(dash.x + shift - p, p - dash.y - shift), 0.0));
        }
    }
    let d = length(vec2<f32>(along * width, shape.x));
    return clamp((shape.y - d) / shape.z, 0.0, 1.0);
}

// Coverage of the line at a fragment: across it (the antialiasing ramp) times along it (dashes).
fn line_coverage(shape: vec4<f32>, footprint: f32, width: f32) -> f32 {
    if paint.dash_info.w > 0.5 && paint.dash_info.x > 0.5 {
        return round_dash_coverage(shape, footprint, width);
    }
    let across = clamp((shape.y - abs(shape.x)) / shape.z, 0.0, 1.0);
    return across * dash_coverage(shape.w, footprint);
}

// Opaque lines: one pass, premultiplied.
@fragment
fn fs_line(
    @location(0) color: vec4<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) width: f32,
) -> @location(0) vec4<f32> {
    let footprint = fwidth(shape.w);
    let a = color.a * line_coverage(shape, footprint, width);
    return vec4<f32>(color.rgb * a, a);
}

// Translucent lines blend once per pixel, in two passes over the same geometry. The map is opaque, so the target's
// alpha is 1 everywhere between layers and can hold a per-pixel note for the length of one layer.
//
// Pass 1 writes alpha only, with blend `min`: each pixel ends up holding 1 − the highest alpha any fragment of the
// layer had there (where the geometry overlaps itself, the most opaque one, not the sum).
@fragment
fn fs_line_mark(
    @location(0) color: vec4<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) width: f32,
) -> @location(0) vec4<f32> {
    let footprint = fwidth(shape.w);
    return vec4<f32>(0.0, 0.0, 0.0, 1.0 - color.a * line_coverage(shape, footprint, width));
}

// Pass 2 blends the colour by that note (source × (1 − destination alpha) + destination × destination alpha) and
// sets alpha back to 1, which turns every later fragment of the layer on the pixel into a no-op.
// (It takes the line's other outputs too, unused, so the vertex stage's interface is consumed in every pass.)
@fragment
fn fs_line_color(
    @location(0) color: vec4<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) width: f32,
) -> @location(0) vec4<f32> {
    return vec4<f32>(color.rgb, 1.0);
}
