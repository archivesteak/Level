//! Drawing symbols: text, icons and text background boxes (docs/PLAN.md §4.6, §4.9).
//!
//! Symbols come to the renderer finished: the CPU has shaped, placed and projected every glyph, icon and box, walked
//! line labels along their paths and folded fade opacity into the colours. What's left is screen-space quads, which
//! [`MapRenderer`](crate::MapRenderer) draws in the frame's render pass after the layers below them (all of them, unless
//! the frame has [cuts](SymbolFrame::cuts)): no depth test and no tile clipping. A frame's symbols ([`SymbolFrame`])
//! are
//!
//! - [`BoxInstance`]s: text backgrounds (pill labels), rounded rectangles with an optional drop shadow;
//! - [`QuadInstance`]s: one per glyph or icon (32 bytes), in runs of one atlas page each ([`QuadBatch`]).
//!
//! **Order.** The labels (the boxes, and the batches below the puck) come in sections: one before each of the frame's
//! [cuts](SymbolFrame::cuts), drawn just before the cut's layer, and the rest, drawn after every layer. Each section:
//!
//! 1. Box shadows, all of the section's, then its boxes, so a box covers its own shadow and its neighbours'.
//! 2. Halos of its batches on an SDF page (glyphs and SDF icons), in batch order.
//! 3. Fills of its batches in batch order: SDF glyphs and icons in their colour, colour icons sampled and multiplied
//!    by theirs.
//!
//! After the last section:
//!
//! 4. The location puck, its parts bottom first ([`puck`](crate::puck)).
//! 5. Halos, then fills, of the batches above the puck (the app's markers).
//!
//! Drawing a section's halos before any of its fills (PLAN §4.6) keeps a halo from covering a neighbouring glyph's
//! fill, however the quads overlap. Each batch is one instanced draw per pass (so two per SDF page, one per colour
//! page), and batches next to each other on the same page, in the instance buffer, in the same section and on the same
//! side of the puck merge into one.
//!
//! **SDF shading.** Glyph and SDF-icon pages hold `level_text`'s encoding: a texel value `v` (0‥1) is the signed
//! distance `(0.75 − v) · 8` texels from the outline, positive outside, which reaches 0 at 6 texels outside and 1 at 2
//! texels inside. `level_text` truncates to bytes, which leaves every value half a step low on average, so the shader
//! takes the edge at `0.75 − 0.5 / 255` (else outlines sit 1/64 texel too far in: thinner text, by 0.06 px at 2 px per
//! texel). It scales the distance to physical px, `d = (edge − v) · 8 · px_per_texel` with
//! `px_per_texel = scale / 4096 · pixel_ratio`, and divides by how fast it changes per physical px, `2w`: coverage is
//! `clamp(0.5 − d / 2w, 0, 1)`, 0.5 on the outline and a linear ramp one physical px wide across it, the ramp lines use.
//!
//! PLAN §4.6 measures the antialiasing width from the screen derivatives, `w = 0.5 · |(dpdx(d), dpdy(d))|` (not
//! `fwidth`, `|dx| + |dy|`, which is √2 too much across an edge at 45°: text blurred by 41% at a 45° bearing). Here the
//! map from texels to the screen is known (scale, slant, rotation) and the field's gradient is a unit vector in texels,
//! so `2w` only depends on the gradient's direction: exactly 1 on upright and rotated quads, and between
//! `(√(t² + 4) ∓ |t|) / 2` on quads slanted by `t = tan(slant)`. So the derivatives give the direction, mapped back to
//! texels, and the map gives the length. Measuring the length too goes wrong wherever a 2 × 2 pixel block reaches where
//! the field saturates (2 texels inside the outline, 6 outside), which flattens the field along its gradient without
//! turning it: below about 0.75 physical px per texel (16 px text at pixel ratio 1) edges hardened by up to 0.15 of
//! coverage in the tests, and halos cut back to the field's reach ended early. What stays inexact is inside corners of
//! slanted quads, where the field bends along the corner's bisector and blocks across the bend see a direction between
//! the two edges': the ramp's width there is between theirs.
//!
//! **Halos** are the same field with the outline moved outwards by the halo width: coverage ramps from 1 to 0 over
//! `1 + blur` physical px centred on the moved outline (so the width is where the halo is half covered, and blur
//! softens it both ways). The field can't see further than 6 texels outside the outline, where it saturates, so the
//! ramp's outer end is cut back to that: a halo too wide for its glyph's size gets narrower instead of filling the
//! quad. At 16 px text (0.5 px per texel) that allows 3 px, ramp included; within a texel of that reach, filtering mixes
//! in saturated texels, so a halo cut back to it has an edge soft by a fraction of a texel. A halo with no width or no
//! alpha is skipped (its quad is emptied in the vertex shader). The fill covers the halo's inside, so the ring shows
//! the halo colour from the outline out to the width, with no seam at the outline.
//!
//! **Boxes** are an analytic rounded-rectangle SDF (no texture), antialiased over one physical px like everything else.
//! The corner radius is clamped to half the shorter side, so a large radius makes a pill. A shadow is the same box,
//! moved by the offset on screen (not rotated with the box), and blurred: coverage is `½ − ½ erf(d / (σ√2))` for the
//! distance `d` from the moved box, the exact Gaussian blur of a straight edge, and a little fuller than the true blur
//! around corners. `σ` combines the style's blur as a Gaussian of `σ = blur / 2` (CSS box shadows) with a pixel filter
//! of `1 / √(2π)` px, whose edge has the slope of the one-px ramp: `σ² = (blur / 2)² + 1 / 2π`.
//!
//! **Snapping.** A quad flagged [`QuadInstance::SNAP`] (colour icon markers), upright and unslanted, is moved by under
//! half a physical pixel so its top-left corner is on a pixel corner: an image with a texel per physical pixel (an app
//! view drawn at the screen's density) then covers whole pixels, each texel drawn as it is instead of blurred across two
//! by filtering, as the platform would draw the view itself.
//!
//! **Blending.** Premultiplied colour over the target, whose view is not sRGB: blending happens on the stored gamma
//! values, like every layer ([`map`](crate::map)). The target's alpha is 1 everywhere between layers, and "over" keeps
//! it at 1 (`a + 1 · (1 − a)`), so symbols never disturb what the map keeps in it.
//!
//! **Atlases** ([`SymbolAtlases`]) are the GPU side of the atlas pages, shared by every map: R8 pages of glyphs
//! (filled from `level_text::AtlasUpload`s) and of SDF icons, and RGBA8 pages of colour icons. Colour icons are
//! **premultiplied**: filtering premultiplied texels towards a transparent neighbour fades the colour out, where
//! filtering straight alpha would pull in the transparent texels' black and leave a dark fringe. Pages are square,
//! created the first time a write names them (wgpu zero-fills new textures), and never removed. Each has its bind
//! group, made once. Sampling is linear, clamped to the edge. Quads never reach past their `rect`: a colour icon
//! antialiases its edges when its rect includes the transparent padding texel around it (glyph rects already include
//! the 6-texel SDF buffer).
//!
//! **GLES 3.0.** There is no base instance, so each batch's instances are bound at their byte offset in the instance
//! buffer and drawn from instance 0 (instance-rate vertex buffers are core GLES 3.0), whatever [`TileIndex`] the
//! device uses. No storage buffers; the uniforms are 16 bytes; pages are at most the device's texture side (2048 on
//! GLES, `level_text`'s largest page). `queue.write_texture` takes tightly packed rows on every backend: wgpu restages
//! them to the copy alignment, and its GLES backend unpacks with an alignment of 1.
//!
//! **Cost.** Per frame, one write of the instances (boxes, quads, then the puck's icons and shapes) into one buffer per
//! renderer that only grows (geometrically), and a 16-byte uniform write; no GPU objects are created in steady state.
//! Encoding is a few state changes and one draw per batch per pass.
//!
//! [`TileIndex`]: crate::TileIndex

use std::f32::consts::TAU;
use std::num::NonZeroU64;
use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use level_text::AtlasUpload;
use wgpu::util::DeviceExt;

use crate::context::{DEPTH_FORMAT, GpuContext};
use crate::puck::{PUCK_BYTES, PuckPart, PuckShape};

/// One glyph or icon on screen: 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct QuadInstance {
    /// Where the centre of the quad goes, in logical px from the target's top-left.
    pub center: [f32; 2],
    /// The quad's texels in its atlas page: x, y, width, height. For colour icons, include the transparent padding
    /// texel around the icon, so its edges are filtered (antialiased) instead of cut off by the quad.
    pub rect: [u16; 4],
    /// Rotation, clockwise on screen, in units of π / 32768 (`i16::MIN..=i16::MAX` covers −π‥π). See
    /// [`encode_angle`](Self::encode_angle).
    pub angle: i16,
    /// Logical px per texel, in 1/4096 (so 4096 = 1 px per texel). See [`encode_scale`](Self::encode_scale).
    pub scale: u16,
    /// Fill colour (glyphs and SDF icons: the tint; colour icons: multiplied in, normally white), straight alpha,
    /// gamma-space sRGB, with the symbol's opacity already folded into alpha.
    pub color: [u8; 4],
    /// Halo colour (SDF only), straight alpha, opacity folded in.
    pub halo: [u8; 4],
    /// Halo width in logical px × 8 (SDF only). 0 draws no halo.
    pub halo_width: u8,
    /// Halo blur in logical px × 8 (SDF only).
    pub halo_blur: u8,
    /// Synthetic italic: slant in degrees (−45‥45), shearing x by −y·tan(slant) around the quad's centre before
    /// rotation (y down, so the top leans right).
    pub slant: i8,
    /// [`SNAP`](Self::SNAP), or 0.
    pub flags: u8,
}

impl QuadInstance {
    /// A flag: an upright, unslanted quad's top-left corner goes to the nearest physical pixel corner, so an image with
    /// a texel per physical pixel is drawn exactly, texel for pixel, instead of filtered across two. At most half a
    /// physical pixel off: icons and captured views, not text.
    pub const SNAP: u8 = 1;

    /// `radians` (clockwise; any value, wrapped to −π‥π) in the units of [`angle`](Self::angle).
    pub fn encode_angle(radians: f32) -> i16 {
        // −½‥½ turn (π and −π are both −½), as 65536ths of a turn: π / 32768 radians each.
        let turns = (radians / TAU).rem_euclid(1.0);
        let turns = if turns >= 0.5 { turns - 1.0 } else { turns };
        (turns * 65536.0).round().clamp(-32768.0, 32767.0) as i16
    }

    /// `px_per_texel` logical px per texel in the units of [`scale`](Self::scale) (clamped to 0‥16).
    pub fn encode_scale(px_per_texel: f32) -> u16 {
        (px_per_texel * 4096.0).round().clamp(0.0, 65535.0) as u16
    }
}

/// A text background box (pill labels): a rounded rectangle with an optional drop shadow. 48 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct BoxInstance {
    /// The box's centre, in logical px from the target's top-left.
    pub center: [f32; 2],
    /// Half its width and height, in logical px.
    pub half_size: [f32; 2],
    /// Rotation around the centre, in radians, clockwise on screen.
    pub angle: f32,
    /// Corner radius in logical px, clamped to half the shorter side (half the height, for a box wider than tall), so
    /// large values make a pill.
    pub radius: f32,
    /// Gamma-space sRGB, straight alpha, opacity folded in.
    pub color: [u8; 4],
    /// The shadow's colour, straight alpha, opacity folded in; alpha 0 draws no shadow.
    pub shadow_color: [u8; 4],
    /// Where the shadow is, relative to the box: logical px on screen, y down, not rotated with the box.
    pub shadow_offset: [f32; 2],
    /// Shadow blur in logical px: a Gaussian of σ = blur / 2, as CSS box shadows. 0 is a sharp copy of the box.
    pub shadow_blur: f32,
    /// Padding (0).
    pub _pad: f32,
}

/// An atlas page: which atlas, and the page's index in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AtlasPage {
    /// Page `n` of the glyph atlas (`level_text::GlyphAtlas`): R8 signed distance fields.
    Glyph(u16),
    /// Page `n` of the SDF icons: R8, encoded like glyphs, so they can be tinted and haloed like text.
    SdfIcon(u16),
    /// Page `n` of the colour icons: RGBA8, premultiplied alpha.
    ColorIcon(u16),
}

impl AtlasPage {
    /// Whether the page holds signed distance fields (glyphs and SDF icons), which draw a halo pass.
    pub const fn is_sdf(self) -> bool {
        !matches!(self, AtlasPage::ColorIcon(_))
    }

    /// The page's texture format.
    pub const fn format(self) -> wgpu::TextureFormat {
        if self.is_sdf() { wgpu::TextureFormat::R8Unorm } else { wgpu::TextureFormat::Rgba8Unorm }
    }

    /// Bytes per texel in writes to the page.
    pub const fn texel_bytes(self) -> u32 {
        if self.is_sdf() { 1 } else { 4 }
    }

    /// Which atlas (an index into [`SymbolAtlases::pages`]) and which page in it.
    const fn slot(self) -> (usize, usize) {
        match self {
            AtlasPage::Glyph(n) => (0, n as usize),
            AtlasPage::SdfIcon(n) => (1, n as usize),
            AtlasPage::ColorIcon(n) => (2, n as usize),
        }
    }
}

/// A run of quads drawn from one atlas page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuadBatch {
    /// The page its quads sample.
    pub atlas: AtlasPage,
    /// Its quads: a range of [`SymbolFrame::quads`]. The part past the end of `quads` is ignored.
    pub instances: Range<u32>,
}

/// Everything the symbol layers draw this frame.
#[derive(Clone, Copy, Debug)]
pub struct SymbolFrame<'a> {
    /// The atlas pages the batches sample. Batches of pages it doesn't have are skipped.
    pub atlases: &'a SymbolAtlases,
    /// Logical size of the target (px); screen positions are in this space.
    pub viewport: [f32; 2],
    /// Text backgrounds, all drawn below every glyph and icon, in order.
    pub boxes: &'a [BoxInstance],
    /// Glyphs and icons: drawn only as far as `batches` refer to them.
    pub quads: &'a [QuadInstance],
    /// Runs of `quads` by page, bottom to top.
    pub batches: &'a [QuadBatch],
    /// How many of `batches` (the labels) are drawn below the puck; the rest (the app's markers) are drawn above it.
    pub below_puck: usize,
    /// Labels drawn between the frame's layers, bottom first, where a style has layers of other kinds above symbol
    /// layers (an app's pins over the base map's labels, say): each cut's labels are drawn just before its layer. The
    /// labels after the last cut are drawn after every layer. Empty: every label is drawn after every layer.
    pub cuts: &'a [SymbolCut],
    /// The location puck, bottom first (see [`puck`](crate::puck)). Empty draws none.
    pub puck: &'a [PuckPart],
}

/// Labels drawn before one of the frame's layers ([`SymbolFrame::cuts`]): the boxes and batches from where the cut
/// before it ended (or the start) up to its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymbolCut {
    /// The layer (an index into [`Frame::layers`](crate::Frame::layers)) they're drawn before. Cuts' layers don't
    /// decrease; a cut at or past the last layer is drawn after every layer.
    pub layer: usize,
    /// Where they end in [`SymbolFrame::boxes`] (exclusive).
    pub boxes: usize,
    /// Where they end in [`SymbolFrame::batches`] (exclusive), at most [`SymbolFrame::below_puck`].
    pub batches: usize,
}

/// Texels to write into an atlas page (the icon atlases' uploads; glyph uploads go through
/// [`SymbolAtlases::upload_glyphs`]).
#[derive(Clone, Copy, Debug)]
pub struct PageWrite<'a> {
    /// The page.
    pub page: AtlasPage,
    /// The page's side in texels, used if it doesn't exist yet (pages are square; an existing page keeps its size).
    pub page_size: u32,
    /// Left edge of the region.
    pub x: u32,
    /// Top edge of the region.
    pub y: u32,
    /// Width of the region.
    pub width: u32,
    /// Height of the region.
    pub height: u32,
    /// `width × height` texels, row by row from the top, tightly packed: one byte each on SDF pages, four
    /// (premultiplied RGBA) on colour pages.
    pub data: &'a [u8],
}

/// Why a [`PageWrite`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageWriteError {
    /// A new page's size is 0 or larger than the device's largest texture side.
    PageSize(u32),
    /// The region reaches past the page.
    OutOfBounds,
    /// `data` isn't `width × height` texels.
    DataLength {
        /// Bytes given.
        len: usize,
        /// Bytes expected.
        expected: usize,
    },
}

impl std::fmt::Display for PageWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PageWriteError::PageSize(size) => write!(f, "atlas page size {size} is not supported by this GPU"),
            PageWriteError::OutOfBounds => write!(f, "atlas write reaches past its page"),
            PageWriteError::DataLength { len, expected } => {
                write!(f, "atlas write has {len} bytes, expected {expected}")
            }
        }
    }
}

impl std::error::Error for PageWriteError {}

/// One atlas page on the GPU.
#[derive(Debug)]
pub(crate) struct AtlasTexture {
    texture: wgpu::Texture,
    size: u32,
    /// The texture, the sampler and the page's size, for the quad pipelines' group 1.
    group: wgpu::BindGroup,
    _size_uniform: wgpu::Buffer,
}

/// The bind group layout of an atlas page: its texture, the sampler, and `1 / size` for the vertex shader.
///
/// The atlases and every format's pipelines each create it. Layouts with the same entries are interchangeable
/// (group-equivalent, in WebGPU's terms), so the pages' bind groups work with every pipeline.
fn page_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("level atlas page"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(16),
                },
                count: None,
            },
        ],
    })
}

/// The GPU side of the glyph and icon atlases: one texture per page. Lives on the GPU thread; one per device, shared
/// by every map (like [`GeometryArena`](crate::GeometryArena)).
#[derive(Debug)]
pub struct SymbolAtlases {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    max_side: u32,
    /// Glyph, SDF-icon and colour-icon pages, by index; `None` for indices not written yet.
    pages: [Vec<Option<AtlasTexture>>; 3],
}

impl SymbolAtlases {
    /// Atlases with no pages yet.
    pub fn new(ctx: &GpuContext) -> Self {
        let sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("level atlas"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout: page_layout(&ctx.device),
            sampler,
            max_side: ctx.caps.max_texture_side,
            pages: Default::default(),
        }
    }

    /// Applies glyph uploads from `level_text::GlyphAtlas::take_uploads`, in order, creating each page the first time
    /// its index appears, with the atlas's `page_size` (`AtlasConfig::page_size`). An upload that doesn't fit (a bug
    /// upstream) is logged and skipped.
    pub fn upload_glyphs(&mut self, ctx: &GpuContext, page_size: u32, uploads: &[AtlasUpload]) {
        for upload in uploads {
            let write = PageWrite {
                page: AtlasPage::Glyph(upload.page),
                page_size,
                x: upload.x,
                y: upload.y,
                width: upload.width,
                height: upload.height,
                data: &upload.data,
            };
            if let Err(error) = self.write(ctx, &write) {
                log::warn!("glyph upload to page {} skipped: {error}", upload.page);
            }
        }
    }

    /// Writes texels into a page, creating the page (zero-filled, `page_size` square) if it doesn't exist.
    ///
    /// # Errors
    ///
    /// [`PageWriteError`] if a new page's size isn't supported, the region reaches past the page, or `data` isn't the
    /// region's size. Nothing is created or written then.
    pub fn write(&mut self, ctx: &GpuContext, write: &PageWrite) -> Result<(), PageWriteError> {
        let (atlas, index) = write.page.slot();
        let size = match self.pages[atlas].get(index).and_then(Option::as_ref) {
            Some(page) => page.size,
            None if write.page_size > 0 && write.page_size <= self.max_side => write.page_size,
            None => return Err(PageWriteError::PageSize(write.page_size)),
        };
        let fits = |start: u32, length: u32| start.checked_add(length).is_some_and(|end| end <= size);
        if !fits(write.x, write.width) || !fits(write.y, write.height) {
            return Err(PageWriteError::OutOfBounds);
        }
        // At most the page's side, so no overflow.
        let row = write.width * write.page.texel_bytes();
        let expected = row as usize * write.height as usize;
        if write.data.len() != expected {
            return Err(PageWriteError::DataLength { len: write.data.len(), expected });
        }
        let pages = &mut self.pages[atlas];
        if pages.len() <= index {
            pages.resize_with(index + 1, || None);
        }
        let page = pages[index]
            .get_or_insert_with(|| Self::create_page(ctx, &self.layout, &self.sampler, write.page, write.page_size));
        if expected == 0 {
            return Ok(());
        }
        ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &page.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: write.x, y: write.y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            write.data,
            // Tightly packed rows: wgpu restages them to the copy alignment (see the module docs).
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(write.height) },
            wgpu::Extent3d { width: write.width, height: write.height, depth_or_array_layers: 1 },
        );
        Ok(())
    }

    fn create_page(
        ctx: &GpuContext,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        page: AtlasPage,
        size: u32,
    ) -> AtlasTexture {
        let label = match page {
            AtlasPage::Glyph(_) => "level glyph page",
            AtlasPage::SdfIcon(_) => "level SDF icon page",
            AtlasPage::ColorIcon(_) => "level colour icon page",
        };
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: page.format(),
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let inverse = 1.0 / size as f32;
        let size_uniform = ctx.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(&[inverse, inverse, size as f32, size as f32]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: size_uniform.as_entire_binding() },
            ],
        });
        AtlasTexture { texture, size, group, _size_uniform: size_uniform }
    }

    /// The side of `page` in texels, if it exists.
    pub fn page_size(&self, page: AtlasPage) -> Option<u32> {
        self.page(page).map(|page| page.size)
    }

    /// GPU memory the pages take, in bytes.
    pub fn bytes(&self) -> u64 {
        let pages = |atlas: &Vec<Option<AtlasTexture>>, texel: u64| {
            atlas.iter().flatten().map(|page| u64::from(page.size).pow(2) * texel).sum::<u64>()
        };
        pages(&self.pages[0], 1) + pages(&self.pages[1], 1) + pages(&self.pages[2], 4)
    }

    pub(crate) fn page(&self, page: AtlasPage) -> Option<&AtlasTexture> {
        let (atlas, index) = page.slot();
        self.pages[atlas].get(index)?.as_ref()
    }

    /// The texture of `page`, if it exists, for copies into it on the GPU (usage `COPY_DST`, besides sampling).
    pub fn page_texture(&self, page: AtlasPage) -> Option<&wgpu::Texture> {
        self.page(page).map(|page| &page.texture)
    }
}

/// `QuadInstance`: centre, rect, angle + scale, colour, halo colour, halo width + blur + slant + flags.
const QUAD_ATTRIBUTES: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![
    0 => Float32x2, 1 => Uint16x4, 2 => Uint16x2, 3 => Unorm8x4, 4 => Unorm8x4, 5 => Uint8x4
];
/// `BoxInstance`: centre, half size, angle + radius, colour, shadow colour, shadow offset, shadow blur + padding.
const BOX_ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
    0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Unorm8x4, 4 => Unorm8x4, 5 => Float32x2, 6 => Float32x2
];
const QUAD_BYTES: u64 = size_of::<QuadInstance>() as u64;
const BOX_BYTES: u64 = size_of::<BoxInstance>() as u64;

fn instance_layout(stride: u64, attributes: &'static [wgpu::VertexAttribute]) -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout { array_stride: stride, step_mode: wgpu::VertexStepMode::Instance, attributes }
}

/// The symbol pipelines for one colour format (part of [`Pipelines`](crate::Pipelines)).
#[derive(Debug)]
pub(crate) struct SymbolPipelines {
    globals_layout: wgpu::BindGroupLayout,
    shadow: wgpu::RenderPipeline,
    boxes: wgpu::RenderPipeline,
    halo: wgpu::RenderPipeline,
    sdf: wgpu::RenderPipeline,
    icon: wgpu::RenderPipeline,
    /// The location puck's shapes.
    puck: wgpu::RenderPipeline,
}

impl SymbolPipelines {
    pub(crate) fn new(ctx: &GpuContext, format: wgpu::TextureFormat) -> Self {
        let device = &ctx.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("level symbols"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/symbols.wgsl").into()),
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("level symbol globals"),
            entries: &[crate::map::uniform_entry(0, size_of::<SymbolGlobals>() as u64, false)],
        });
        let page_layout = page_layout(device);
        // Boxes need no page; quads bind theirs as group 1. Group 0 stays bound across the two.
        let box_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("level symbol boxes"),
            bind_group_layouts: &[Some(&globals_layout)],
            immediate_size: 0,
        });
        let quad_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("level symbol quads"),
            bind_group_layouts: &[Some(&globals_layout), Some(&page_layout)],
            immediate_size: 0,
        });
        let pipeline = |label: &str, layout: &wgpu::PipelineLayout, (vs, fs): (&str, &str), quads: bool| {
            let buffers = [Some(if quads {
                instance_layout(QUAD_BYTES, &QUAD_ATTRIBUTES)
            } else {
                instance_layout(BOX_BYTES, &BOX_ATTRIBUTES)
            })];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..wgpu::PrimitiveState::default()
                },
                // Over everything: the pass has the clip depth buffer, which symbols ignore.
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: ctx.caps.sample_count,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: ctx.pipeline_cache(),
            })
        };
        Self {
            shadow: pipeline("level box shadow", &box_layout, ("vs_box_shadow", "fs_box_shadow"), false),
            boxes: pipeline("level box", &box_layout, ("vs_box", "fs_box"), false),
            halo: pipeline("level symbol halo", &quad_layout, ("vs_halo", "fs_halo"), true),
            sdf: pipeline("level symbol sdf", &quad_layout, ("vs_quad", "fs_sdf"), true),
            icon: pipeline("level symbol icon", &quad_layout, ("vs_quad", "fs_icon"), true),
            puck: crate::puck::pipeline(ctx, format, &globals_layout),
            globals_layout,
        }
    }
}

/// The shader's `Globals`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct SymbolGlobals {
    /// 2 / the viewport (logical px → clip), physical px per logical px, 0.
    to_clip: [f32; 4],
}

/// A batch as drawn: valid, on a page that exists, merged with its neighbours.
#[derive(Clone, Debug)]
struct Run {
    atlas: AtlasPage,
    instances: Range<u32>,
}

/// A part of the puck as drawn: a shape, or an icon on its page, and where its instance is in the buffer (bytes).
#[derive(Clone, Copy, Debug)]
enum PuckDraw {
    Shape(u64),
    Icon(AtlasPage, u64),
}

/// A section of the labels: what's drawn before frame layer `layer` (`usize::MAX`: after every layer).
#[derive(Clone, Debug)]
struct Section {
    layer: usize,
    /// A range of the frame's boxes.
    boxes: Range<u32>,
    /// A range of [`SymbolRenderer::runs`].
    runs: Range<usize>,
}

/// Per-map symbol state: the instance buffer and uniforms, and this frame's runs. Part of
/// [`MapRenderer`](crate::MapRenderer).
#[derive(Debug)]
pub(crate) struct SymbolRenderer {
    globals: wgpu::Buffer,
    group: wgpu::BindGroup,
    /// Boxes, quads, then the puck's icons and shapes; grows geometrically.
    instances: Option<wgpu::Buffer>,
    /// This frame's boxes (at the start of `instances`), where its quads start, and its runs of quads.
    boxes: u32,
    quad_base: u64,
    runs: Vec<Run>,
    /// How many of `runs` are below the puck.
    runs_below: usize,
    /// The labels' sections: one per cut, then the rest (at layer `usize::MAX`).
    sections: Vec<Section>,
    /// The puck's parts, bottom first.
    puck: Vec<PuckDraw>,
}

impl SymbolRenderer {
    pub(crate) fn new(ctx: &GpuContext, pipelines: &SymbolPipelines) -> Self {
        let globals = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("level symbol globals"),
            size: size_of::<SymbolGlobals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("level symbol globals"),
            layout: &pipelines.globals_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() }],
        });
        Self {
            globals,
            group,
            instances: None,
            boxes: 0,
            quad_base: 0,
            runs: Vec::new(),
            runs_below: 0,
            sections: Vec::new(),
            puck: Vec::new(),
        }
    }

    /// Adds the valid `batches` to the runs, merging each with the run before it where it can, but not with runs
    /// before `first` (another section, or the other side of the puck).
    fn add_runs(&mut self, batches: &[QuadBatch], first: usize, quad_count: u32, atlases: &SymbolAtlases) {
        for batch in batches {
            let instances = batch.instances.start.min(quad_count)..batch.instances.end.min(quad_count);
            if instances.is_empty() || atlases.page(batch.atlas).is_none() {
                continue;
            }
            match self.runs[first..].last_mut() {
                Some(run) if run.atlas == batch.atlas && run.instances.end == instances.start => {
                    run.instances.end = instances.end;
                }
                _ => self.runs.push(Run { atlas: batch.atlas, instances }),
            }
        }
    }

    /// Sorts out what `frame` draws and writes its instances and uniforms, before the pass.
    pub(crate) fn prepare(&mut self, ctx: &GpuContext, frame: Option<&SymbolFrame>, pixel_ratio: f32) {
        self.boxes = 0;
        self.runs.clear();
        self.runs_below = 0;
        self.sections.clear();
        self.puck.clear();
        let Some(frame) = frame else { return };
        let [width, height] = frame.viewport;
        if !(width > 0.0 && height > 0.0 && pixel_ratio > 0.0 && width.is_finite() && height.is_finite()) {
            return;
        }
        let quad_count = frame.quads.len().min(u32::MAX as usize) as u32;
        self.boxes = frame.boxes.len().min(u32::MAX as usize) as u32;
        let below_puck = frame.below_puck.min(frame.batches.len());
        // The labels by section, each cut's clamped to follow the one before.
        let rest = SymbolCut { layer: usize::MAX, boxes: self.boxes as usize, batches: below_puck };
        let (mut layer, mut boxes, mut batches) = (0, 0, 0);
        for cut in frame.cuts.iter().chain([&rest]) {
            layer = cut.layer.max(layer);
            let box_end = cut.boxes.clamp(boxes, self.boxes as usize);
            let batch_end = cut.batches.clamp(batches, below_puck);
            let first = self.runs.len();
            self.add_runs(&frame.batches[batches..batch_end], first, quad_count, frame.atlases);
            if box_end > boxes || self.runs.len() > first {
                let boxes = boxes as u32..box_end as u32;
                self.sections.push(Section { layer, boxes, runs: first..self.runs.len() });
            }
            (boxes, batches) = (box_end, batch_end);
        }
        self.runs_below = self.runs.len();
        self.add_runs(&frame.batches[below_puck..], self.runs_below, quad_count, frame.atlases);
        let mut puck_quads: Vec<QuadInstance> = Vec::new();
        let mut puck_shapes: Vec<PuckShape> = Vec::new();
        for part in frame.puck {
            match *part {
                PuckPart::Shape(shape) => puck_shapes.push(shape),
                PuckPart::Icon { atlas, quad } if frame.atlases.page(atlas).is_some() => puck_quads.push(quad),
                PuckPart::Icon { .. } => {}
            }
        }
        if self.boxes == 0 && self.runs.is_empty() && puck_quads.is_empty() && puck_shapes.is_empty() {
            return;
        }

        let globals = SymbolGlobals { to_clip: [2.0 / width, 2.0 / height, pixel_ratio, 0.0] };
        ctx.queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        let boxes: &[u8] = bytemuck::cast_slice(&frame.boxes[..self.boxes as usize]);
        let quads: &[u8] = if self.runs.is_empty() { &[] } else { bytemuck::cast_slice(frame.quads) };
        // Every stride is a multiple of 16, so each part starts aligned for vertex buffers and buffer writes.
        self.quad_base = boxes.len() as u64;
        let puck_quad_base = self.quad_base + quads.len() as u64;
        let puck_shape_base = puck_quad_base + (puck_quads.len() as u64) * QUAD_BYTES;
        let (mut next_quad, mut next_shape) = (puck_quad_base, puck_shape_base);
        for part in frame.puck {
            match *part {
                PuckPart::Shape(_) => {
                    self.puck.push(PuckDraw::Shape(next_shape));
                    next_shape += PUCK_BYTES;
                }
                PuckPart::Icon { atlas, .. } if frame.atlases.page(atlas).is_some() => {
                    self.puck.push(PuckDraw::Icon(atlas, next_quad));
                    next_quad += QUAD_BYTES;
                }
                PuckPart::Icon { .. } => {}
            }
        }
        let needed = next_shape;
        if self.instances.as_ref().is_none_or(|buffer| buffer.size() < needed) {
            self.instances = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("level symbol instances"),
                size: needed.next_power_of_two().max(4096),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.instances.as_ref().expect("ensured above");
        for (offset, bytes) in [
            (0, boxes),
            (self.quad_base, quads),
            (puck_quad_base, bytemuck::cast_slice(&puck_quads)),
            (puck_shape_base, bytemuck::cast_slice(&puck_shapes)),
        ] {
            if !bytes.is_empty() {
                ctx.queue.write_buffer(buffer, offset, bytes);
            }
        }
    }

    /// Draws the labels of the sections due before frame layer `layer`, from section `*next` on, and moves `*next`
    /// past them. Returns whether it drew anything: then the pass's bind groups and vertex buffer are the symbols'.
    pub(crate) fn draw_cuts(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipelines: &SymbolPipelines,
        atlases: &SymbolAtlases,
        layer: usize,
        next: &mut usize,
    ) -> bool {
        let mut drew = false;
        while let Some(section) = self.sections.get(*next).filter(|s| s.layer <= layer) {
            drew |= self.draw_section(pass, section, pipelines, atlases);
            *next += 1;
        }
        drew
    }

    /// Draws a section of the labels: its box shadows, its boxes, then its batches' halos and fills.
    fn draw_section(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        section: &Section,
        pipelines: &SymbolPipelines,
        atlases: &SymbolAtlases,
    ) -> bool {
        let Some(buffer) = &self.instances else { return false };
        pass.set_bind_group(0, &self.group, &[]);
        let boxes = section.boxes.len() as u32;
        if boxes > 0 {
            // From instance 0, as quads (no base instance on GLES 3.0).
            let bytes = |i: u32| u64::from(i) * BOX_BYTES;
            pass.set_vertex_buffer(0, buffer.slice(bytes(section.boxes.start)..bytes(section.boxes.end)));
            pass.set_pipeline(&pipelines.shadow);
            pass.draw(0..4, 0..boxes);
            pass.set_pipeline(&pipelines.boxes);
            pass.draw(0..4, 0..boxes);
        }
        self.draw_runs(pass, &self.runs[section.runs.clone()], pipelines, atlases, buffer);
        true
    }

    /// Draws the rest of what [`prepare`](Self::prepare) set up, after every layer: the labels' sections from `next`
    /// on (those [`draw_cuts`](Self::draw_cuts) hasn't drawn), the puck, then the markers' halos and fills.
    pub(crate) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipelines: &SymbolPipelines,
        atlases: &SymbolAtlases,
        next: usize,
    ) {
        for section in self.sections.get(next..).unwrap_or_default() {
            self.draw_section(pass, section, pipelines, atlases);
        }
        let Some(buffer) = &self.instances else { return };
        let above = &self.runs[self.runs_below..];
        if self.puck.is_empty() && above.is_empty() {
            return;
        }
        pass.set_bind_group(0, &self.group, &[]);
        for part in &self.puck {
            match *part {
                PuckDraw::Shape(offset) => {
                    pass.set_pipeline(&pipelines.puck);
                    pass.set_vertex_buffer(0, buffer.slice(offset..offset + PUCK_BYTES));
                }
                PuckDraw::Icon(atlas, offset) => {
                    let Some(page) = atlases.page(atlas) else { continue };
                    pass.set_pipeline(if atlas.is_sdf() { &pipelines.sdf } else { &pipelines.icon });
                    pass.set_bind_group(1, &page.group, &[]);
                    pass.set_vertex_buffer(0, buffer.slice(offset..offset + QUAD_BYTES));
                }
            }
            pass.draw(0..4, 0..1);
        }
        self.draw_runs(pass, above, pipelines, atlases, buffer);
    }

    /// Draws `runs`: the halos of those on SDF pages, then every fill.
    fn draw_runs(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        runs: &[Run],
        pipelines: &SymbolPipelines,
        atlases: &SymbolAtlases,
        buffer: &wgpu::Buffer,
    ) {
        let halos = runs.iter().filter(|run| run.atlas.is_sdf()).map(|run| (run, &pipelines.halo));
        let fills = runs.iter().map(|run| (run, if run.atlas.is_sdf() { &pipelines.sdf } else { &pipelines.icon }));
        let mut pipeline: Option<&wgpu::RenderPipeline> = None;
        let mut bound: Option<AtlasPage> = None;
        for (run, next) in halos.chain(fills) {
            let Some(page) = atlases.page(run.atlas) else { continue };
            if !pipeline.is_some_and(|current| std::ptr::eq(current, next)) {
                pass.set_pipeline(next);
                pipeline = Some(next);
            }
            if bound != Some(run.atlas) {
                pass.set_bind_group(1, &page.group, &[]);
                bound = Some(run.atlas);
            }
            // No base instance on GLES 3.0: the batch's instances are bound where they start, and drawn from 0.
            let bytes = |instance: u32| self.quad_base + u64::from(instance) * QUAD_BYTES;
            pass.set_vertex_buffer(0, buffer.slice(bytes(run.instances.start)..bytes(run.instances.end)));
            pass.draw(0..4, 0..run.instances.len() as u32);
        }
    }
}

/// Translates WGSL `source` to GLSL ES 3.00 as wgpu's GLES backend does, every entry point, after validating it with
/// only the optional `capabilities` given. Returns how many entry points it translated, or why it couldn't.
#[cfg(test)]
pub(crate) fn translate_to_gles(source: &str, capabilities: naga::valid::Capabilities) -> Result<usize, String> {
    use naga::back::glsl;
    let module = naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
        .validate(&module)
        .map_err(|e| format!("{e:?}"))?;
    // wgpu-hal's flags for GLES (without the draw parameters GLES 3.0 lacks).
    let options = glsl::Options {
        version: glsl::Version::Embedded { version: 300, is_webgl: false },
        writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE | glsl::WriterFlags::FORCE_POINT_SIZE,
        ..glsl::Options::default()
    };
    for entry in &module.entry_points {
        let pipeline =
            glsl::PipelineOptions { shader_stage: entry.stage, entry_point: entry.name.clone(), multiview: None };
        let mut out = String::new();
        glsl::Writer::new(&mut out, &module, &info, &options, &pipeline, naga::proc::BoundsCheckPolicies::default())
            .and_then(|mut writer| writer.write())
            .map_err(|e| format!("{}: {e}", entry.name))?;
    }
    Ok(module.entry_points.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_translates_to_glsl_es_300() {
        // Boxes and box shadows (vertex and fragment); quads and halos; SDF fills, halos and colour icons. Nothing
        // optional needed.
        let source = include_str!("shaders/symbols.wgsl");
        assert_eq!(translate_to_gles(source, naga::valid::Capabilities::empty()), Ok(9));
    }

    #[test]
    fn instances_have_their_contract_sizes() {
        assert_eq!(size_of::<QuadInstance>(), 32);
        assert_eq!(size_of::<BoxInstance>(), 48);
        assert_eq!(size_of::<SymbolGlobals>(), 16);
        for (layout, stride) in
            [(instance_layout(QUAD_BYTES, &QUAD_ATTRIBUTES), 32), (instance_layout(BOX_BYTES, &BOX_ATTRIBUTES), 48)]
        {
            assert_eq!(layout.array_stride, stride);
            // Each attribute starts where the previous one ends, and the last ends at the stride.
            let mut end = 0;
            for attribute in layout.attributes {
                assert_eq!(attribute.offset, end, "{attribute:?}");
                end += attribute.format.size();
            }
            assert_eq!(end, stride);
        }
    }

    #[test]
    fn attributes_read_the_fields_they_name() {
        let quad = QuadInstance {
            center: [1.0, 2.0],
            rect: [3, 4, 5, 6],
            angle: -7,
            scale: 8,
            color: [9, 10, 11, 12],
            halo: [13, 14, 15, 16],
            halo_width: 17,
            halo_blur: 18,
            slant: -19,
            flags: 20,
        };
        let bytes = bytemuck::bytes_of(&quad);
        let at = |i: usize| QUAD_ATTRIBUTES[i].offset as usize;
        assert_eq!(bytes[at(1)..at(1) + 2], 3u16.to_ne_bytes());
        assert_eq!(bytes[at(2)..at(2) + 2], (-7i16).to_ne_bytes());
        assert_eq!(bytes[at(2) + 2..at(2) + 4], 8u16.to_ne_bytes());
        assert_eq!(bytes[at(3)..at(3) + 4], [9, 10, 11, 12]);
        assert_eq!(bytes[at(5)..at(5) + 4], [17, 18, (-19i8) as u8, 20]);
        let boxed = BoxInstance { angle: 0.5, radius: 3.0, shadow_blur: 4.0, ..BoxInstance::default() };
        let bytes = bytemuck::bytes_of(&boxed);
        let at = |i: usize| BOX_ATTRIBUTES[i].offset as usize;
        assert_eq!(bytes[at(2)..at(2) + 8], *bytemuck::bytes_of(&[0.5f32, 3.0]));
        assert_eq!(bytes[at(6)..at(6) + 4], 4.0f32.to_ne_bytes());
    }

    #[test]
    fn shader_constants_match_level_text() {
        let shader = include_str!("shaders/symbols.wgsl");
        // The outline is encoded as 1 − SDF_CUTOFF, truncated to a byte (SDF_EDGE); the shader takes it half a byte
        // lower, for the truncation.
        let edge = 1.0 - level_text::SDF_CUTOFF;
        assert_eq!(level_text::SDF_EDGE, (edge * 255.0) as u8);
        assert!(shader.contains(&format!("const SDF_EDGE: f32 = {edge} - 0.5 / 255.0;")));
        assert!(shader.contains(&format!("const SDF_RADIUS: f32 = {}.0;", level_text::SDF_RADIUS)));
        // The field saturates 6 texels outside the outline (where the edge value is used up), which is also the
        // glyphs' empty buffer.
        assert_eq!(level_text::SDF_RADIUS as f32 * edge, level_text::SDF_BUFFER as f32);
        assert!(shader.contains("const SDF_REACH: f32 = SDF_EDGE * SDF_RADIUS;"));
    }

    #[test]
    fn angles_and_scales_encode() {
        use std::f32::consts::PI;
        assert_eq!(QuadInstance::encode_angle(0.0), 0);
        assert_eq!(QuadInstance::encode_angle(PI / 2.0), 16384);
        assert_eq!(QuadInstance::encode_angle(-PI / 4.0), -8192);
        // Wrapped: a full turn more is the same angle, and so are π and −π.
        assert_eq!(QuadInstance::encode_angle(PI / 2.0 + TAU), 16384);
        assert_eq!(QuadInstance::encode_angle(PI), i16::MIN);
        assert_eq!(QuadInstance::encode_angle(-PI), i16::MIN);
        assert_eq!(QuadInstance::encode_angle(f32::NAN), 0);
        assert_eq!(QuadInstance::encode_scale(1.0), 4096);
        assert_eq!(QuadInstance::encode_scale(0.5), 2048);
        assert_eq!(QuadInstance::encode_scale(100.0), u16::MAX);
        assert_eq!(QuadInstance::encode_scale(-1.0), 0);
    }

    #[test]
    fn pages_know_their_format() {
        assert!(AtlasPage::Glyph(0).is_sdf() && AtlasPage::SdfIcon(3).is_sdf() && !AtlasPage::ColorIcon(0).is_sdf());
        assert_eq!(AtlasPage::Glyph(1).format(), wgpu::TextureFormat::R8Unorm);
        assert_eq!(AtlasPage::ColorIcon(1).format(), wgpu::TextureFormat::Rgba8Unorm);
        for page in [AtlasPage::Glyph(0), AtlasPage::SdfIcon(0), AtlasPage::ColorIcon(0)] {
            assert_eq!(Some(page.texel_bytes()), page.format().block_copy_size(None));
        }
    }
}
