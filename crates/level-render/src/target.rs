//! Where frames are drawn: a window surface or an offscreen texture, plus the MSAA and depth attachments.

use crate::context::{COLOR_FORMAT, DEPTH_FORMAT, GpuContext, GpuError};

/// The attachments shared by surface and offscreen targets: optional MSAA colour and the depth buffer.
#[derive(Debug)]
struct Attachments {
    width: u32,
    height: u32,
    msaa: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
}

impl Attachments {
    fn new(ctx: &GpuContext, format: wgpu::TextureFormat, width: u32, height: u32) -> Self {
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let samples = ctx.caps.sample_count;
        let usage = ctx.scratch_attachment_usage();
        let msaa = (samples > 1).then(|| {
            ctx.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("level msaa colour"),
                    size,
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        });
        let depth = ctx
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("level depth"),
                size,
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        Self { width, height, msaa, depth }
    }
}

/// The views one frame renders into. With MSAA, `color` is the multisampled texture and `resolve` the final image.
#[derive(Debug)]
pub struct FrameViews<'a> {
    /// The view draws go to.
    pub color: &'a wgpu::TextureView,
    /// The single-sample view MSAA resolves into, if multisampling.
    pub resolve: Option<&'a wgpu::TextureView>,
    /// The depth view (tile clipping).
    pub depth: &'a wgpu::TextureView,
    /// Size in physical pixels.
    pub size: (u32, u32),
}

impl FrameViews<'_> {
    /// Starts the single render pass a map frame uses: clears colour to `clear` and depth to 1.
    /// MSAA colour and depth are discarded after the pass (they only live on-chip on tile-based GPUs).
    pub fn begin_pass<'e>(&self, encoder: &'e mut wgpu::CommandEncoder, clear: wgpu::Color) -> wgpu::RenderPass<'e> {
        let store = if self.resolve.is_some() { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store };
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("level map"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: self.color,
                depth_slice: None,
                resolve_target: self.resolve,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: self.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }
}

/// What happened when asking the surface for the next image.
#[derive(Debug)]
pub enum Acquired {
    /// Draw into this frame, then [`SurfaceFrame::present`] it.
    Frame(SurfaceFrame),
    /// The surface was out of date and has been reconfigured; try again next frame.
    Reconfigured,
    /// Nothing to draw into right now (timeout, occluded or minimised); skip this frame.
    Skip,
    /// The surface is gone and must be recreated from the platform window.
    Lost,
}

/// An acquired swapchain image.
#[derive(Debug)]
pub struct SurfaceFrame {
    texture: wgpu::SurfaceTexture,
    view: wgpu::TextureView,
}

impl SurfaceFrame {
    /// Queues the image for display. Call after submitting the frame's commands.
    pub fn present(self, ctx: &GpuContext) {
        ctx.queue.present(self.texture);
    }

    /// The image, to present elsewhere (another thread, in its own time). Call after submitting the frame's commands.
    pub fn into_texture(self) -> wgpu::SurfaceTexture {
        self.texture
    }
}

/// A window surface with the attachments a map frame needs.
#[derive(Debug)]
pub struct SurfaceTarget {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    view_format: wgpu::TextureFormat,
    attachments: Attachments,
}

impl SurfaceTarget {
    /// Configures `surface` at `width` × `height` physical pixels.
    pub fn new(ctx: &GpuContext, surface: wgpu::Surface<'static>, width: u32, height: u32) -> Result<Self, GpuError> {
        let caps = surface.get_capabilities(&ctx.adapter);
        let Some(&first) = caps.formats.first() else {
            return Err(GpuError::Surface("the surface isn't compatible with this GPU adapter".into()));
        };
        // Prefer an 8-bit non-sRGB format. If the surface only offers sRGB, render through a non-sRGB view of it.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(first);
        let view_format = format.remove_srgb_suffix();
        let view_formats = if view_format == format { vec![] } else { vec![view_format] };
        let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            caps.alpha_modes[0]
        };
        let (width, height) = (width.max(1), height.max(1));
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats,
        };
        surface.configure(&ctx.device, &config);
        let attachments = Attachments::new(ctx, view_format, width, height);
        Ok(Self { surface, config, view_format, attachments })
    }

    /// The format pipelines drawing into this target must use.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.view_format
    }

    /// Size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Resizes the swapchain and attachments. Cheap if the size didn't change.
    pub fn resize(&mut self, ctx: &GpuContext, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == self.size() {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&ctx.device, &self.config);
        self.attachments = Attachments::new(ctx, self.view_format, width, height);
    }

    /// Gets the next image to draw into.
    pub fn acquire(&mut self, ctx: &GpuContext) -> Acquired {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture) | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                let view = texture
                    .texture
                    .create_view(&wgpu::TextureViewDescriptor { format: Some(self.view_format), ..Default::default() });
                Acquired::Frame(SurfaceFrame { texture, view })
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&ctx.device, &self.config);
                Acquired::Reconfigured
            }
            wgpu::CurrentSurfaceTexture::Lost => Acquired::Lost,
            other => {
                log::debug!("surface: skipping frame ({other:?})");
                Acquired::Skip
            }
        }
    }

    /// The views for drawing `frame`.
    pub fn views<'a>(&'a self, frame: &'a SurfaceFrame) -> FrameViews<'a> {
        let (color, resolve) = match &self.attachments.msaa {
            Some(msaa) => (msaa, Some(&frame.view)),
            None => (&frame.view, None),
        };
        FrameViews {
            color,
            resolve,
            depth: &self.attachments.depth,
            size: (self.attachments.width, self.attachments.height),
        }
    }
}

/// The attachments for drawing into textures a presenter provides (Android's compositor buffers): each frame draws
/// into one of them, given as a view of `format`.
#[derive(Debug)]
pub struct TextureTarget {
    format: wgpu::TextureFormat,
    attachments: Attachments,
}

impl TextureTarget {
    /// Attachments for `width` × `height` textures of `format`.
    pub fn new(ctx: &GpuContext, format: wgpu::TextureFormat, width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self { format, attachments: Attachments::new(ctx, format, width, height) }
    }

    /// The format pipelines drawing into this target must use.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.attachments.width, self.attachments.height)
    }

    /// The views for drawing a frame into `view` (a texture of this target's size and format).
    pub fn views<'a>(&'a self, view: &'a wgpu::TextureView) -> FrameViews<'a> {
        let (color, resolve) = match &self.attachments.msaa {
            Some(msaa) => (msaa, Some(view)),
            None => (view, None),
        };
        FrameViews {
            color,
            resolve,
            depth: &self.attachments.depth,
            size: (self.attachments.width, self.attachments.height),
        }
    }
}

/// An offscreen colour target that can be read back (snapshots, render tests).
#[derive(Debug)]
pub struct OffscreenTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    attachments: Attachments,
}

/// RGBA8 pixels read back from an [`OffscreenTarget`], tightly packed, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, RGBA, not premultiplied (the map is opaque).
    pub rgba: Vec<u8>,
}

impl OffscreenTarget {
    /// Creates a `width` × `height` target in [`COLOR_FORMAT`].
    pub fn new(ctx: &GpuContext, width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("level offscreen"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let attachments = Attachments::new(ctx, COLOR_FORMAT, width, height);
        Self { texture, view, attachments }
    }

    /// The format pipelines drawing into this target must use.
    pub fn format(&self) -> wgpu::TextureFormat {
        COLOR_FORMAT
    }

    /// The views for drawing a frame.
    pub fn views(&self) -> FrameViews<'_> {
        let (color, resolve) = match &self.attachments.msaa {
            Some(msaa) => (msaa, Some(&self.view)),
            None => (&self.view, None),
        };
        FrameViews {
            color,
            resolve,
            depth: &self.attachments.depth,
            size: (self.attachments.width, self.attachments.height),
        }
    }

    /// Copies the rendered image back to the CPU. Blocks until the GPU has finished; use for snapshots and tests.
    pub fn read(&self, ctx: &GpuContext) -> Result<Image, GpuError> {
        let (width, height) = (self.attachments.width, self.attachments.height);
        let unpadded = width * 4;
        let padded = unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("level readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder =
            ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("readback") });
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        let submission = ctx.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = tx.send(result);
        });
        ctx.device
            .poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: None })
            .map_err(|e| GpuError::Device(format!("readback wait failed: {e}")))?;
        rx.recv()
            .map_err(|_| GpuError::Device("readback callback dropped".into()))?
            .map_err(|e| GpuError::Device(format!("readback map failed: {e}")))?;
        let mapped = buffer.get_mapped_range(..).map_err(|e| GpuError::Device(format!("readback range: {e}")))?;
        let mut rgba = Vec::with_capacity((unpadded * height) as usize);
        for row in mapped.chunks_exact(padded as usize) {
            rgba.extend_from_slice(&row[..unpadded as usize]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(Image { width, height, rgba })
    }
}
