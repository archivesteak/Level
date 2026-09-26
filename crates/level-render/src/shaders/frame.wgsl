// What every layer shader of a map frame shares (see `map.rs`): the frame's globals, its tile table and palette, and
// placing positions. The renderer builds each layer shader module as `tile_index` (picked per device), this file, then
// the layers' own file (`tile.wgsl`, `circles.wgsl`).
//
// Colours are in gamma space (the target view is non-sRGB, so blending happens on stored values, matching design
// tools) and premultiplied by alpha.

struct Globals {
    // World px relative to the camera centre → clip space.
    world: mat4x4<f32>,
    // Physical px per logical px.
    pixel_ratio: f32,
    // Physical px on the target → clip space: 2 / the target's size in physical px (for shapes that keep their size on
    // screen, such as circles).
    px_to_clip: vec2<f32>,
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
