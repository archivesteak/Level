// Tile clipping and fill layers.
//
// Every draw of a tile passes the tile's index in the frame as its instance index; the shader reads the tile's
// placement and clip depth from the frame's tile table. So tiles need no per-draw state changes, and the same tile can
// be drawn at several places (world copies).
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

struct FillPaint {
    // Premultiplied, gamma-space colour, with the layer opacity applied.
    color: vec4<f32>,
}

@group(1) @binding(0) var<uniform> fill: FillPaint;

const EXTENT: f32 = 4096.0;

fn place(tile: vec4<f32>, pos: vec2<f32>) -> vec4<f32> {
    let p = globals.world * vec4<f32>(tile.xy + pos * tile.z, 0.0, 1.0);
    // The clip depth, as z·w so it comes out exact after the perspective divide when pitched.
    return vec4<f32>(p.xy, tile.w * p.w, p.w);
}

// The clip prepass: each tile's square, grown by half a physical pixel so that neighbouring squares overlap rather
// than leave hairline cracks (the overlap is inside both tiles' buffers, so either may draw it).
//
// Positions are `@invariant` wherever depth is compared `Equal`, so drivers compute them the same way in every
// pipeline (the quarter-step clip depths already absorb rounding; this rules out differently fused arithmetic).
@vertex
fn vs_clip(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> @builtin(position) @invariant vec4<f32> {
    let tile = tiles[i];
    let grow = 0.5 / max(tile.z * globals.pixel_ratio, 1e-6);
    let lo = -grow;
    let hi = EXTENT + grow;
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(lo, lo), vec2<f32>(hi, lo), vec2<f32>(lo, hi),
        vec2<f32>(lo, hi), vec2<f32>(hi, lo), vec2<f32>(hi, hi),
    );
    return place(tile, corners[v]);
}

// Resets depth to 1 over the whole target (a full-screen triangle), before another clip group's prepass.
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

@vertex
fn vs_fill(@location(0) pos: vec2<i32>, @builtin(instance_index) i: u32) -> @builtin(position) @invariant vec4<f32> {
    return place(tiles[i], vec2<f32>(pos));
}

@fragment
fn fs_fill() -> @location(0) vec4<f32> {
    return fill.color;
}
