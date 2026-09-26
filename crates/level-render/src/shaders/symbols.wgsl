// Symbols: text background boxes, then glyphs and icons, over the map (see `symbols.rs` for the order and the maths).
//
// Everything is in screen space: positions are logical px from the target's top-left, y down, and every quad or box
// is one instance of a four-vertex triangle strip. Colours are in gamma space with straight alpha in the instances,
// premultiplied here.

struct Globals {
    // 2 / the viewport's logical size (logical px → clip space), physical px per logical px, unused.
    to_clip: vec4<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;

// The quad pipelines' atlas page: its texels, and 1 / its size in texels (xy).
@group(1) @binding(0) var page: texture_2d<f32>;
@group(1) @binding(1) var page_sampler: sampler;
@group(1) @binding(2) var<uniform> page_size: vec4<f32>;

const PI: f32 = 3.14159265358979;
// The signed distance field's outline and range: a texel value v is `(SDF_EDGE − v) · SDF_RADIUS` texels from the
// outline. `level_text` encodes the outline as 0.75 (1 − `SDF_CUTOFF`) and truncates to bytes, which leaves every
// byte on average half a step low, so the edge is taken half a step lower to put outlines back where they are.
// `SDF_REACH` is how far outside the outline the field goes before it saturates at 0 (6 texels): it can't tell anything
// beyond that apart.
const SDF_EDGE: f32 = 0.75 - 0.5 / 255.0;
const SDF_RADIUS: f32 = 8.0;
const SDF_REACH: f32 = SDF_EDGE * SDF_RADIUS;
// The Gaussian σ of the pixel filter shadows are drawn with, 1 / √(2π) physical px: its edge has the slope of the
// one-px linear ramp every other edge uses.
const PIXEL_SIGMA: f32 = 0.3989423;
// A vertex that draws nothing: every corner of a hidden quad goes here, so its triangles have no area.
const HIDDEN: vec4<f32> = vec4<f32>(-2.0, -2.0, 0.0, 1.0);

// A screen position (logical px) in clip space.
fn to_clip(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p.x * globals.to_clip.x - 1.0, 1.0 - p.y * globals.to_clip.y, 0.0, 1.0);
}

// Corner `v` of the strip: (0, 0), (1, 0), (0, 1), (1, 1).
fn strip_corner(v: u32) -> vec2<f32> {
    return vec2<f32>(f32(v & 1u), f32(v >> 1u));
}

// `p` rotated clockwise on screen (y down) by `angle` radians.
fn rotate(p: vec2<f32>, angle: f32) -> vec2<f32> {
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * p.x - s * p.y, s * p.x + c * p.y);
}

// Text background boxes (`BoxInstance`).

struct BoxIn {
    @location(0) center: vec2<f32>,
    @location(1) half_size: vec2<f32>,
    // The angle (radians, clockwise) and the corner radius.
    @location(2) angle_radius: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) shadow_color: vec4<f32>,
    @location(5) shadow_offset: vec2<f32>,
    // The shadow's blur, and padding.
    @location(6) blur: vec2<f32>,
}

struct BoxOut {
    @builtin(position) position: vec4<f32>,
    // Where the fragment is from the box's centre in the box's own (unrotated) frame, in logical px.
    @location(0) local: vec2<f32>,
    // Premultiplied.
    @location(1) color: vec4<f32>,
    // The half size and corner radius (logical px), and the shadow's σ (physical px; unused by the box).
    @location(2) shape: vec4<f32>,
}

// A box's quad around `center`, `margin` logical px larger than the box on every side.
fn box_vertex(v: u32, b: BoxIn, center: vec2<f32>, color: vec4<f32>, margin: f32, sigma: f32) -> BoxOut {
    var out: BoxOut;
    if color.a <= 0.0 {
        out.position = HIDDEN;
        return out;
    }
    let half = max(b.half_size, vec2<f32>(0.0));
    let local = (strip_corner(v) * 2.0 - 1.0) * (half + margin);
    out.position = to_clip(center + rotate(local, b.angle_radius.x));
    out.local = local;
    out.color = vec4<f32>(color.rgb * color.a, color.a);
    // A radius past half the shorter side would bend the SDF inside out: at most a pill.
    out.shape = vec4<f32>(half, clamp(b.angle_radius.y, 0.0, min(half.x, half.y)), sigma);
    return out;
}

// The box: its antialiasing ramp reaches half a physical px past the edge; the quad a whole px.
@vertex
fn vs_box(@builtin(vertex_index) v: u32, b: BoxIn) -> BoxOut {
    return box_vertex(v, b, b.center, b.color, 1.0 / globals.to_clip.z, 0.0);
}

// The shadow: the same box moved by the offset (on screen, not rotated with the box) and blurred by a Gaussian of
// σ = blur / 2 (as CSS box shadows), combined with the pixel filter. The quad reaches 4σ + 1 px past the box, where
// the shadow is below 1/10000.
@vertex
fn vs_box_shadow(@builtin(vertex_index) v: u32, b: BoxIn) -> BoxOut {
    let ratio = globals.to_clip.z;
    let blur = 0.5 * max(b.blur.x, 0.0) * ratio;
    let sigma = sqrt(blur * blur + PIXEL_SIGMA * PIXEL_SIGMA);
    return box_vertex(v, b, b.center + b.shadow_offset, b.shadow_color, (4.0 * sigma + 1.0) / ratio, sigma);
}

// Signed distance from `p` to a box of half size `half` with corners rounded by `radius`, centred on the origin.
fn sd_box(p: vec2<f32>, half: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

// The error function, to 5e-4 (Abramowitz and Stegun 7.1.27).
fn erf(x: f32) -> f32 {
    let a = abs(x);
    let p = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    let p2 = p * p;
    return sign(x) * (1.0 - 1.0 / (p2 * p2));
}

@fragment
fn fs_box(in: BoxOut) -> @location(0) vec4<f32> {
    let d = sd_box(in.local, in.shape.xy, in.shape.z) * globals.to_clip.z;
    return in.color * clamp(0.5 - d, 0.0, 1.0);
}

// The box convolved with the Gaussian, taken across its nearest edge: exact along straight edges, a little fuller
// than the true convolution around corners.
@fragment
fn fs_box_shadow(in: BoxOut) -> @location(0) vec4<f32> {
    let d = sd_box(in.local, in.shape.xy, in.shape.z) * globals.to_clip.z;
    return in.color * (0.5 - 0.5 * erf(d / (in.shape.w * 1.4142135)));
}

// Glyphs and icons (`QuadInstance`).

struct QuadIn {
    @location(0) center: vec2<f32>,
    // The texels: x, y, width, height.
    @location(1) rect: vec4<u32>,
    // The angle (the bits of an i16, in π / 32768) and the scale (logical px per texel, in 1/4096).
    @location(2) angle_scale: vec2<u32>,
    @location(3) color: vec4<f32>,
    @location(4) halo: vec4<f32>,
    // Halo width and blur (logical px × 8), slant (the bits of an i8, in degrees), flags.
    @location(5) extra: vec4<u32>,
}

struct QuadOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // Premultiplied: the fill (or, for the halo pass, the halo) colour.
    @location(1) color: vec4<f32>,
    // Physical px per texel, and the halo's width and blur in physical px.
    @location(2) shape: vec3<f32>,
    // How texels map to the screen, besides the scale: the rotation's cosine and sine, and tan(slant).
    @location(3) frame: vec3<f32>,
}

// The signed integer in the low `width` bits of `bits`.
fn sign_extend(bits: u32, width: u32) -> i32 {
    let shift = 32u - width;
    return bitcast<i32>(bits << shift) >> shift;
}

// A quad's corner: its rect scaled, slanted around its centre, rotated, and placed at its centre.
fn quad_vertex(v: u32, q: QuadIn, color: vec4<f32>, visible: bool) -> QuadOut {
    var out: QuadOut;
    if !visible {
        out.position = HIDDEN;
        return out;
    }
    let corner = strip_corner(v);
    let size = vec2<f32>(q.rect.zw);
    let ratio = globals.to_clip.z;
    let slant_bits = sign_extend(q.extra.z, 8u);
    let angle_bits = sign_extend(q.angle_scale.x, 16u);
    let snap = (q.extra.w & 1u) != 0u && angle_bits == 0 && slant_bits == 0;
    var px_per_texel = f32(q.angle_scale.y) / 4096.0;
    // `QuadInstance::SNAP` at a texel per physical px (to the scale's precision, 1/4096): exactly that, so texels stay
    // on pixels across the whole quad.
    if snap && abs(px_per_texel * ratio - 1.0) < 0.002 {
        px_per_texel = 1.0 / ratio;
    }
    var p = (corner - 0.5) * size * px_per_texel;
    // Synthetic italic: rows above the centre (y < 0) move right.
    let slant = tan(radians(f32(slant_bits)));
    p.x -= p.y * slant;
    let angle = f32(angle_bits) * (PI / 32768.0);
    var center = q.center;
    // `QuadInstance::SNAP`: the top-left corner to the nearest physical pixel corner (every vertex moves alike).
    if snap {
        let top_left = (q.center - 0.5 * size * px_per_texel) * ratio;
        center += (floor(top_left + 0.5) - top_left) / ratio;
    }
    out.position = to_clip(center + rotate(p, angle));
    out.uv = (vec2<f32>(q.rect.xy) + corner * size) * page_size.xy;
    out.color = vec4<f32>(color.rgb * color.a, color.a);
    out.shape = vec3<f32>(px_per_texel * ratio, f32(q.extra.x) / 8.0 * ratio, f32(q.extra.y) / 8.0 * ratio);
    out.frame = vec3<f32>(cos(angle), sin(angle), slant);
    return out;
}

// Fills: glyphs and SDF icons in their colour, colour icons times it.
@vertex
fn vs_quad(@builtin(vertex_index) v: u32, q: QuadIn) -> QuadOut {
    return quad_vertex(v, q, q.color, q.color.a > 0.0);
}

// Halos, of glyphs and SDF icons with a visible halo of some width.
@vertex
fn vs_halo(@builtin(vertex_index) v: u32, q: QuadIn) -> QuadOut {
    return quad_vertex(v, q, q.halo, q.halo.a > 0.0 && q.extra.x > 0u);
}

// The signed distance from the outline at a fragment, positive outside: in texels `(SDF_EDGE − v) · SDF_RADIUS`, here
// times the quad's physical px per texel.
fn sdf_distance(uv: vec2<f32>, px_per_texel: f32) -> f32 {
    return (SDF_EDGE - textureSample(page, page_sampler, uv).r) * SDF_RADIUS * px_per_texel;
}

// How much the distance changes per physical px across the outline: 2w for the antialiasing width w, which PLAN §4.6
// measures as 0.5 · |(dpdx(d), dpdy(d))|. (`fwidth` would sum |dx| + |dy|: 41% too much across edges at 45°.)
//
// Here the quad's map from texels to the screen is known: the scale (already in d), the slant and the rotation. The
// field's gradient is a unit vector in texels, so the rate only depends on its direction: exactly 1 on an upright or
// rotated quad, and between the shear's singular values (√(t² + 4) ∓ |t|) / 2 on a slanted one. The derivatives give
// that direction, mapped back to texels; the length follows from the map. Measuring the length itself goes wrong where
// a 2 × 2 pixel block reaches where the field saturates (2 texels inside the outline, 6 outside), which flattens the
// field along its gradient without turning it: at small sizes (under about 0.75 physical px per texel, 16 px text at
// pixel ratio 1) edges would harden, in places by 0.15 of coverage, and halos cut back to the field's reach would end
// early.
fn sdf_rate(d: f32, frame: vec3<f32>) -> f32 {
    let g = vec2<f32>(dpdx(d), dpdy(d));
    // Unrotated, then unslanted (x' = x − t·y maps gradients by (gx, gy) → (gx, gy − t·gx)): the gradient in texels.
    let local = vec2<f32>(frame.x * g.x + frame.y * g.y, frame.x * g.y - frame.y * g.x);
    let texel = vec2<f32>(local.x, local.y - frame.z * local.x);
    let length_texel = length(texel);
    // (Where the field is flat, any direction does: it is saturated, far from any edge.)
    let n = select(vec2<f32>(0.0, 1.0), texel / length_texel, length_texel > 1e-9);
    // The unit gradient in texels, slanted back: how fast d changes per px on screen.
    return length(vec2<f32>(n.x, n.y + frame.z * n.x));
}

// Coverage ramps from 1 to 0 over one physical px, centred on the outline.
@fragment
fn fs_sdf(in: QuadOut) -> @location(0) vec4<f32> {
    let d = sdf_distance(in.uv, in.shape.x);
    return in.color * clamp(0.5 - d / sdf_rate(d, in.frame), 0.0, 1.0);
}

// The outline moved outwards by the halo width: coverage ramps from 1 to 0 over 1 + blur physical px, centred on the
// moved outline. The ramp ends no further out than the field reaches, so a halo too wide for the glyph's size is cut
// back (moved inwards) rather than filling the quad; the fill drawn later covers its inside.
@fragment
fn fs_halo(in: QuadOut) -> @location(0) vec4<f32> {
    let d = sdf_distance(in.uv, in.shape.x);
    let rate = sdf_rate(d, in.frame);
    let ramp = 1.0 + in.shape.z;
    let end = min((in.shape.y + 0.5 * ramp) * rate, SDF_REACH * in.shape.x);
    return in.color * clamp((end - d) / (ramp * rate), 0.0, 1.0);
}

// Colour icons: premultiplied texels, so filtering towards transparent texels never darkens the edge.
@fragment
fn fs_icon(in: QuadOut) -> @location(0) vec4<f32> {
    return textureSample(page, page_sampler, in.uv) * in.color;
}
