//! Drawing the location puck (docs/PLAN.md §4.8): above the labels, below the app's markers, in the symbols' part of
//! the frame ([`SymbolFrame::puck`](crate::SymbolFrame::puck)).
//!
//! The puck comes to the renderer as a few [`PuckPart`]s, bottom first:
//!
//! - [`PuckShape`]s, analytic shapes drawn by one pipeline (`shaders/puck.wgsl`): a disc with a fill, a stroke and a
//!   blurred halo under it (the accuracy circle; the dot with its ring and halo), or a cone that fades away from its
//!   tip (the heading).
//! - Icons: an app's icon from the atlas pages, as a [`QuadInstance`], drawn by the symbol quad pipelines.
//!
//! **Planes.** A shape is laid out in a plane of its own, and a homography maps each pixel of the target into it. For
//! the dot and the cone the plane is the screen around the puck (physical px, turned for the cone), so they stay round
//! and the same size at any pitch. For the accuracy circle it is the ground around the location (metres), so the
//! circle lies flat on the map, an ellipse when the map is tilted, whose size follows the zoom and the latitude. The
//! CPU works the homography out in f64 relative to the location, so it is exact at any zoom; pixels where the ground
//! plane is behind the camera (above the horizon) draw nothing.
//!
//! **Edges.** Each edge is antialiased over one physical px like every other edge: the distance from it, measured in
//! the plane, is turned into physical px with the homography's derivative along the direction from the centre (worked
//! out in the shader, not taken from screen derivatives, so it is exact inside 2 × 2 pixel blocks too). On a tilted
//! plane that is first order: on a plane in perspective the edge of a 30-unit disc is within 0.04 of coverage of its
//! exact distance (`tests/puck.rs`). Towards the plane's horizon, where the plane runs off to infinity, the first-order
//! distance would take the horizon for an edge; the disc's implicit equation doesn't, and the larger of the two is
//! used. A disc's fill and stroke split each pixel between them, as circle layers do, and its halo is the whole disc
//! blurred by a Gaussian (combined with the pixel filter, as box shadows), under it.
//!
//! **Cost.** At most a handful of shapes a frame: one instanced draw each, from the symbols' instance buffer.

use bytemuck::{Pod, Zeroable};

use crate::context::{DEPTH_FORMAT, GpuContext};
use crate::symbols::{AtlasPage, QuadInstance};

/// One shape of the location puck (see the [module docs](self)). 144 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct PuckShape {
    /// The shape's plane from the target's physical px (x right, y down, a pixel's centre at its index + 0.5): a
    /// 3 × 3 homography, by rows, each row's fourth value unused. Pixel `p` is at `(r0 · p1, r1 · p1) / (r2 · p1)`
    /// in the plane, with `p1 = (p.x, p.y, 1)`; where `r2 · p1` isn't positive nothing is drawn.
    pub to_local: [[f32; 4]; 3],
    /// The part of the target the shape may cover, physical px: left, top, right, bottom. Keep it tight: every pixel
    /// in it runs the shader.
    pub bounds: [f32; 4],
    /// The disc's fill, or the cone's colour at its tip: gamma-space sRGB, straight alpha.
    pub fill: [f32; 4],
    /// The disc's stroke colour.
    pub stroke: [f32; 4],
    /// The disc's halo colour; alpha 0 draws none.
    pub halo: [f32; 4],
    /// A [`DISC`](Self::DISC): its radius (plane units), the stroke's width (physical px), how far the stroke reaches
    /// past the radius (physical px: the width for a ring outside the fill, half of it for a line centred on the
    /// edge), and the halo's blur as a Gaussian σ (physical px). A [`CONE`](Self::CONE): its length (plane units) and
    /// half its angle (radians), then two zeros; it points along the plane's −y.
    pub size: [f32; 4],
    /// [`DISC`](Self::DISC) or [`CONE`](Self::CONE).
    pub kind: u32,
    /// Padding (0).
    pub _pad: [u32; 3],
}

impl PuckShape {
    /// A disc with a fill, a stroke and a halo.
    pub const DISC: u32 = 0;
    /// A cone, fading from its tip to its length.
    pub const CONE: u32 = 1;
}

/// A part of the location puck, drawn in order (bottom first).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PuckPart {
    /// A shape of the puck pipeline.
    Shape(PuckShape),
    /// An app's icon: a quad on an atlas page, drawn as symbols draw their icons. Skipped if the page doesn't exist.
    Icon {
        /// The page it samples.
        atlas: AtlasPage,
        /// The quad.
        quad: QuadInstance,
    },
}

/// `PuckShape`: three homography rows, bounds, fill, stroke, halo, size, kind + padding.
pub(crate) const PUCK_ATTRIBUTES: [wgpu::VertexAttribute; 9] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4,
    7 => Float32x4, 8 => Uint32x4
];
pub(crate) const PUCK_BYTES: u64 = size_of::<PuckShape>() as u64;

/// The puck pipeline for one colour format, with the symbols' globals as its group 0.
pub(crate) fn pipeline(
    ctx: &GpuContext,
    format: wgpu::TextureFormat,
    globals_layout: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let device = &ctx.device;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("level puck"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shaders/puck.wgsl").into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("level puck"),
        bind_group_layouts: &[Some(globals_layout)],
        immediate_size: 0,
    });
    let buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: PUCK_BYTES,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &PUCK_ATTRIBUTES,
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("level puck"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_puck"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..wgpu::PrimitiveState::default()
        },
        // Over everything, as symbols: the pass's clip depth is ignored.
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
            entry_point: Some("fs_puck"),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_translates_to_glsl_es_300() {
        let source = include_str!("shaders/puck.wgsl");
        assert_eq!(crate::symbols::translate_to_gles(source, naga::valid::Capabilities::empty()), Ok(2));
    }

    #[test]
    fn shapes_have_their_contract_size() {
        assert_eq!(size_of::<PuckShape>(), 144);
        // Each attribute starts where the previous one ends, and the last ends at the stride.
        let mut end = 0;
        for attribute in &PUCK_ATTRIBUTES {
            assert_eq!(attribute.offset, end, "{attribute:?}");
            end += attribute.format.size();
        }
        assert_eq!(end, PUCK_BYTES);
        let shape = PuckShape { size: [1.0, 2.0, 3.0, 4.0], kind: PuckShape::CONE, ..PuckShape::default() };
        let bytes = bytemuck::bytes_of(&shape);
        let at = |i: usize| PUCK_ATTRIBUTES[i].offset as usize;
        assert_eq!(bytes[at(7)..at(7) + 16], *bytemuck::bytes_of(&[1.0f32, 2.0, 3.0, 4.0]));
        assert_eq!(bytes[at(8)..at(8) + 4], PuckShape::CONE.to_ne_bytes());
    }
}
