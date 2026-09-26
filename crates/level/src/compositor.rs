//! Presenting through Android's compositor (Android 14+, Vulkan): the map draws into AHardwareBuffers of its own and
//! attaches each to a child `SurfaceControl` of the host's surface, instead of a swapchain (docs/PLAN.md §4.13).
//!
//! A frame goes to the screen one of two ways:
//! - in a transaction of its own, applied at once (the map paces itself, as with a swapchain);
//! - in the host's transaction for a UI frame ([`Map::host_frame`](crate::Map::host_frame)): the host applies it with
//!   the frame that moves its views (`AttachedSurfaceControl.applyTransactionOnDraw`), so the compositor shows the map
//!   and the views together, never one without the other.
//!
//! The GPU never waits on the CPU and the CPU never waits on the GPU: each frame's end is exported as a sync fence the
//! compositor waits on, and each buffer's release fence is imported as a semaphore the next frame into it waits on.
//! Around wgpu's own submission, raw submissions hand the image to the compositor (queue family foreign, `GENERAL`)
//! and back (`COLOR_ATTACHMENT_OPTIMAL`, as wgpu tracks it).

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::fd::OwnedFd;
use std::ptr::{NonNull, null_mut};
use std::sync::{Arc, OnceLock};

use ash::vk;
use level_render::{FrameViews, GpuContext, TextureTarget};
use parking_lot::Mutex;
use wgpu::hal::api::Vulkan;

use crate::ndk::{
    AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM, AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
    AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, AHardwareBuffer,
    AHardwareBufferDesc, Buffers, load,
};
use crate::vk_interop::{Vk, fence};

/// The Vulkan device extensions this and icon surfaces need ([`level_render::GpuOptions::vulkan_extensions`]).
pub(crate) const VULKAN_EXTENSIONS: &[&CStr] = &[
    ash::android::external_memory_android_hardware_buffer::NAME,
    ash::ext::queue_family_foreign::NAME,
    ash::khr::external_semaphore_fd::NAME,
];

/// The buffers' format: the map's colour format, which the compositor shows as is.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Buffers in flight at most: one on screen, one queued, one being drawn, and room for a host frame whose UI frame
/// is late.
const MAX_BUFFERS: usize = 5;

// android/surface_control.h.
const ASURFACE_TRANSACTION_VISIBILITY_SHOW: i8 = 1;
const ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE: i8 = 2;

type ASurfaceControl = c_void;
type ASurfaceTransaction = c_void;
type ASurfaceTransactionStats = c_void;
type OnComplete = unsafe extern "C" fn(context: *mut c_void, stats: *mut ASurfaceTransactionStats);
type OnRelease = unsafe extern "C" fn(context: *mut c_void, release_fence_fd: c_int);

/// The surface control calls this uses, looked up at runtime so the library still loads on older Android.
struct Ndk {
    buffers: &'static Buffers,
    control_create_from_window: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut ASurfaceControl,
    control_release: unsafe extern "C" fn(*mut ASurfaceControl),
    transaction_create: unsafe extern "C" fn() -> *mut ASurfaceTransaction,
    transaction_delete: unsafe extern "C" fn(*mut ASurfaceTransaction),
    transaction_apply: unsafe extern "C" fn(*mut ASurfaceTransaction),
    transaction_reparent: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *mut ASurfaceControl),
    set_buffer: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, *mut AHardwareBuffer, c_int),
    set_visibility: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i8),
    set_transparency: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut ASurfaceControl, i8),
    set_on_complete: unsafe extern "C" fn(*mut ASurfaceTransaction, *mut c_void, OnComplete),
    previous_release_fence: unsafe extern "C" fn(*mut ASurfaceTransactionStats, *mut ASurfaceControl) -> c_int,
    /// API 34.
    transaction_from_java: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut ASurfaceTransaction,
    /// API 36: a release callback per buffer (else releases are worked out from completions).
    set_buffer_with_release: Option<
        unsafe extern "C" fn(
            *mut ASurfaceTransaction,
            *mut ASurfaceControl,
            *mut AHardwareBuffer,
            c_int,
            *mut c_void,
            OnRelease,
        ),
    >,
}

impl Ndk {
    /// The calls, or `None` before Android 14.
    fn get() -> Option<&'static Ndk> {
        static NDK: OnceLock<Option<Ndk>> = OnceLock::new();
        NDK.get_or_init(|| {
            let buffers = Buffers::get()?;
            let lib = crate::ndk::libandroid()?;
            // SAFETY: each symbol is loaded as the signature the NDK headers give it.
            unsafe {
                Some(Ndk {
                    buffers,
                    control_create_from_window: load(lib, c"ASurfaceControl_createFromWindow")?,
                    control_release: load(lib, c"ASurfaceControl_release")?,
                    transaction_create: load(lib, c"ASurfaceTransaction_create")?,
                    transaction_delete: load(lib, c"ASurfaceTransaction_delete")?,
                    transaction_apply: load(lib, c"ASurfaceTransaction_apply")?,
                    transaction_reparent: load(lib, c"ASurfaceTransaction_reparent")?,
                    set_buffer: load(lib, c"ASurfaceTransaction_setBuffer")?,
                    set_visibility: load(lib, c"ASurfaceTransaction_setVisibility")?,
                    set_transparency: load(lib, c"ASurfaceTransaction_setBufferTransparency")?,
                    set_on_complete: load(lib, c"ASurfaceTransaction_setOnComplete")?,
                    previous_release_fence: load(lib, c"ASurfaceTransactionStats_getPreviousReleaseFenceFd")?,
                    transaction_from_java: load(lib, c"ASurfaceTransaction_fromJava")?,
                    set_buffer_with_release: load(lib, c"ASurfaceTransaction_setBufferWithRelease"),
                })
            }
        })
        .as_ref()
    }
}

/// A host's `android.view.SurfaceControl.Transaction`, as the NDK sees it: a frame goes into it, and the host applies
/// it with its UI frame. See [`Map::host_frame`](crate::Map::host_frame).
#[derive(Debug)]
pub struct HostTransaction(NonNull<ASurfaceTransaction>);

// SAFETY: the transaction is only touched by the GPU thread while the host waits for the frame, and by the host after.
unsafe impl Send for HostTransaction {}

impl HostTransaction {
    /// The native transaction of the Java `SurfaceControl.Transaction` `transaction`. `None` before Android 14.
    ///
    /// # Safety
    /// `env` must be the calling thread's `JNIEnv*` and `transaction` a live local or global reference to a
    /// `SurfaceControl.Transaction`, which must stay alive until the frame put into it is done.
    pub unsafe fn from_java(env: *mut c_void, transaction: *mut c_void) -> Option<Self> {
        let ndk = Ndk::get()?;
        // SAFETY: guaranteed by the caller.
        NonNull::new(unsafe { (ndk.transaction_from_java)(env, transaction) }).map(Self)
    }
}

/// Whether frames can go through the compositor: Android 14+, and the Vulkan extensions it needs are on.
pub(crate) fn available(ctx: &GpuContext) -> bool {
    ctx.extra_extensions && ctx.caps.backend == wgpu::Backend::Vulkan && Ndk::get().is_some()
}

/// Where a frame goes.
pub(crate) enum Present {
    /// In a transaction of its own, applied at once.
    Now,
    /// Into the host's transaction, which the host applies with its UI frame.
    Into(HostTransaction),
}

/// A buffer the compositor gave back, and the fence to wait on before drawing into it again.
struct Released {
    buffer: u64,
    fence: Option<OwnedFd>,
}

/// What the compositor's callbacks report, from its binder threads.
#[derive(Default)]
struct Releases {
    /// Buffers given back (Android 16+: one callback per buffer).
    released: Vec<Released>,
    /// Transactions shown, by sequence number, with the release fence of the buffer the surface showed before
    /// (Android 14–15).
    completed: Vec<(u64, Option<OwnedFd>)>,
}

/// The context of a completion callback.
struct CompletionContext {
    releases: Arc<Mutex<Releases>>,
    control: *mut ASurfaceControl,
    seq: u64,
}

/// The context of a release callback.
struct ReleaseContext {
    releases: Arc<Mutex<Releases>>,
    buffer: u64,
}

unsafe extern "C" fn on_complete(context: *mut c_void, stats: *mut ASurfaceTransactionStats) {
    // SAFETY: `context` is the box `present` leaked for this transaction, reclaimed exactly once here.
    let context = unsafe { Box::from_raw(context.cast::<CompletionContext>()) };
    let Some(ndk) = Ndk::get() else { return };
    // SAFETY: `stats` is valid during the callback; the surface control is alive (it's released only after the
    // compositor let go of every transaction, see `Drop`). The fence fd is handed over.
    let fence = fence(unsafe { (ndk.previous_release_fence)(stats, context.control) });
    context.releases.lock().completed.push((context.seq, fence));
}

unsafe extern "C" fn on_release(context: *mut c_void, release_fence_fd: c_int) {
    // SAFETY: `context` is the box `present` leaked for this buffer, reclaimed exactly once here.
    let context = unsafe { Box::from_raw(context.cast::<ReleaseContext>()) };
    context.releases.lock().released.push(Released { buffer: context.buffer, fence: fence(release_fence_fd) });
}

#[derive(Debug, PartialEq)]
enum State {
    /// Never drawn into.
    New,
    /// The compositor let go of it; drawing into it waits for the fence.
    Free,
    /// A frame is being drawn into it.
    Drawing,
    /// In transaction `seq`: on screen or about to be.
    Presented { seq: u64 },
}

/// One of the map's buffers: an AHardwareBuffer, imported into Vulkan and wrapped for wgpu.
struct Buffer {
    id: u64,
    ahb: NonNull<AHardwareBuffer>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: wgpu::TextureView,
    /// Kept for the view (and dropped before the image, see `Drop`).
    texture: Option<wgpu::Texture>,
    /// Command buffers (recorded once): `UNDEFINED` → colour attachment, the compositor's → ours, ours → the
    /// compositor's.
    first: vk::CommandBuffer,
    acquire: vk::CommandBuffer,
    release: vk::CommandBuffer,
    /// Waits for the buffer's release fence (imported each time).
    released: vk::Semaphore,
    /// Signalled when the frame drawn into it is done (exported as the compositor's acquire fence).
    drawn: vk::Semaphore,
    state: State,
    fence: Option<OwnedFd>,
}

/// A frame being drawn: which buffer.
pub(crate) struct CompositorFrame {
    index: usize,
}

/// A map's presentation through the compositor. See the module docs.
pub(crate) struct Compositor {
    ndk: &'static Ndk,
    /// wgpu's device, to wait for it before freeing buffers.
    wgpu_device: wgpu::Device,
    vk: Vk,
    pool: vk::CommandPool,
    control: NonNull<ASurfaceControl>,
    target: TextureTarget,
    buffers: Vec<Buffer>,
    next_buffer_id: u64,
    releases: Arc<Mutex<Releases>>,
    /// The next transaction's sequence number.
    seq: u64,
    /// Transactions not yet shown, oldest first, with their buffer (Android 14–15).
    in_flight: VecDeque<(u64, u64)>,
    shown: bool,
}

// SAFETY: the compositor lives on the GPU thread; its raw handles are only used there (and by the compositor's
// callbacks through `releases`, which is behind a mutex).
unsafe impl Send for Compositor {}

impl Compositor {
    /// Presents on a child surface of `window` (an `ANativeWindow*`), `width` × `height` px.
    ///
    /// # Safety
    /// `window` must be a live `ANativeWindow` for the duration of this call; `ctx` must have been checked with
    /// [`available`].
    pub(crate) unsafe fn new(
        ctx: &GpuContext,
        window: NonNull<c_void>,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let ndk = Ndk::get().ok_or("no SurfaceControl")?;
        let vk = Vk::new(ctx)?;
        // SAFETY: plain Vulkan and NDK calls on handles wgpu owns and keeps alive while `ctx` lives (the compositor is
        // dropped before it).
        unsafe {
            let pool = vk
                .device
                .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(vk.family), None)
                .map_err(|e| format!("command pool: {e}"))?;
            let control = NonNull::new((ndk.control_create_from_window)(window.as_ptr(), c"level".as_ptr()))
                .ok_or("ASurfaceControl_createFromWindow failed");
            let control = match control {
                Ok(control) => control,
                Err(e) => {
                    vk.device.destroy_command_pool(pool, None);
                    return Err(e.into());
                }
            };
            Ok(Self {
                ndk,
                wgpu_device: ctx.device.clone(),
                vk,
                pool,
                control,
                target: TextureTarget::new(ctx, FORMAT, width, height),
                buffers: Vec::new(),
                next_buffer_id: 0,
                releases: Arc::default(),
                seq: 0,
                in_flight: VecDeque::new(),
                shown: false,
            })
        }
    }

    /// The format pipelines drawing into this must use.
    pub(crate) fn format(&self) -> wgpu::TextureFormat {
        FORMAT
    }

    /// New buffers at `width` × `height` px. The surface shows the last frame until the next one.
    pub(crate) fn resize(&mut self, ctx: &GpuContext, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if self.target.size() == (width, height) {
            return;
        }
        self.target = TextureTarget::new(ctx, FORMAT, width, height);
        self.drop_buffers();
    }

    /// A buffer to draw the next frame into, or `None` if every one is still with the compositor.
    pub(crate) fn frame(&mut self, ctx: &GpuContext) -> Option<CompositorFrame> {
        self.collect_releases();
        let free = self.buffers.iter().position(|b| b.state == State::Free);
        let index = match free.or_else(|| self.buffers.iter().position(|b| b.state == State::New)) {
            Some(index) => index,
            None if self.buffers.len() < MAX_BUFFERS => match self.new_buffer(ctx) {
                Ok(buffer) => {
                    self.buffers.push(buffer);
                    self.buffers.len() - 1
                }
                Err(e) => {
                    log::error!("compositor buffer: {e}");
                    return None;
                }
            },
            None => {
                log::debug!("every compositor buffer is in use; skipping a frame");
                return None;
            }
        };
        Some(CompositorFrame { index })
    }

    /// The views to draw `frame` with.
    pub(crate) fn views(&self, frame: &CompositorFrame) -> FrameViews<'_> {
        self.target.views(&self.buffers[frame.index].view)
    }

    /// Takes the buffer back from the compositor (after its release fence) for the frame. Call before submitting
    /// the frame's commands.
    pub(crate) fn begin(&mut self, frame: &CompositorFrame) {
        let buffer = &mut self.buffers[frame.index];
        let (command, wait) =
            if buffer.state == State::New { (buffer.first, None) } else { (buffer.acquire, buffer.fence.take()) };
        // SAFETY: the command buffer was recorded for this image (simultaneous use); the semaphore is the buffer's
        // own, whose last wait has executed (the buffer went round the compositor since).
        unsafe {
            let mut waits = Vec::new();
            if let Some(fd) = wait
                && self.vk.import_fence(buffer.released, fd)
            {
                waits.push(buffer.released);
            }
            let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
            let commands = [command];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages[..waits.len()])
                .command_buffers(&commands);
            if let Err(e) = self.vk.device.queue_submit(self.vk.queue, &[submit], vk::Fence::null()) {
                log::error!("compositor acquire: {e}");
            }
        }
        buffer.state = State::Drawing;
    }

    /// Hands the drawn buffer to the compositor, which shows it once the frame is done: now, or with the host's UI
    /// frame. Call after submitting the frame's commands.
    pub(crate) fn present(&mut self, frame: CompositorFrame, present: Present) {
        let ndk = self.ndk;
        let buffer = &mut self.buffers[frame.index];
        // SAFETY: as in `begin`; the exported fd is owned here and handed to the transaction.
        let acquire_fence = unsafe {
            let commands = [buffer.release];
            let signals = [buffer.drawn];
            let submit = vk::SubmitInfo::default().command_buffers(&commands).signal_semaphores(&signals);
            if let Err(e) = self.vk.device.queue_submit(self.vk.queue, &[submit], vk::Fence::null()) {
                log::error!("compositor release: {e}");
                return;
            }
            match self.vk.export_fence(buffer.drawn) {
                Ok(fd) => fd,
                Err(e) => {
                    log::error!("frame {e}");
                    return;
                }
            }
        };
        let seq = self.seq;
        self.seq += 1;
        buffer.state = State::Presented { seq };
        let (transaction, own) = match present {
            // SAFETY: plain NDK call.
            Present::Now => (unsafe { (ndk.transaction_create)() }, true),
            Present::Into(host) => (host.0.as_ptr(), false),
        };
        if transaction.is_null() {
            log::error!("ASurfaceTransaction_create failed");
            return;
        }
        let control = self.control.as_ptr();
        // SAFETY: live transaction and surface control; the buffer stays alive while the compositor holds it (it
        // takes its own reference); the fence fd's ownership passes to the transaction. The callbacks' contexts are
        // reclaimed by the callbacks.
        unsafe {
            if !self.shown {
                (ndk.set_visibility)(transaction, control, ASURFACE_TRANSACTION_VISIBILITY_SHOW);
                (ndk.set_transparency)(transaction, control, ASURFACE_TRANSACTION_TRANSPARENCY_OPAQUE);
                self.shown = true;
            }
            match ndk.set_buffer_with_release {
                Some(set_buffer_with_release) => {
                    let context =
                        Box::into_raw(Box::new(ReleaseContext { releases: self.releases.clone(), buffer: buffer.id }));
                    set_buffer_with_release(
                        transaction,
                        control,
                        buffer.ahb.as_ptr(),
                        acquire_fence,
                        context.cast(),
                        on_release,
                    );
                }
                None => {
                    (ndk.set_buffer)(transaction, control, buffer.ahb.as_ptr(), acquire_fence);
                    let context =
                        Box::into_raw(Box::new(CompletionContext { releases: self.releases.clone(), control, seq }));
                    (ndk.set_on_complete)(transaction, context.cast(), on_complete);
                    self.in_flight.push_back((seq, buffer.id));
                }
            }
            if own {
                (ndk.transaction_apply)(transaction);
                (ndk.transaction_delete)(transaction);
            }
        }
    }

    /// Frees the buffers the compositor gave back.
    fn collect_releases(&mut self) {
        let (released, completed) = {
            let mut releases = self.releases.lock();
            (std::mem::take(&mut releases.released), std::mem::take(&mut releases.completed))
        };
        for release in released {
            if let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == release.buffer) {
                buffer.state = State::Free;
                buffer.fence = release.fence;
            }
        }
        // Android 14–15: once transaction `seq` is shown, the buffers of earlier ones are free: the one shown just
        // before it after the release fence, the others (replaced before they were shown) at once. Its own buffer
        // stays in flight until a later transaction replaces it.
        for (seq, mut fence) in completed {
            let mut replaced = Vec::new();
            while self.in_flight.front().is_some_and(|&(s, _)| s < seq) {
                replaced.extend(self.in_flight.pop_front().map(|(_, id)| id));
            }
            for (i, id) in replaced.iter().enumerate().rev() {
                if let Some(buffer) = self.buffers.iter_mut().find(|b| b.id == *id) {
                    buffer.state = State::Free;
                    buffer.fence = if i + 1 == replaced.len() { fence.take() } else { None };
                }
            }
        }
    }

    /// Allocates a buffer and imports it: an image on the AHardwareBuffer's memory, its command buffers and
    /// semaphores, and the wgpu texture over it.
    fn new_buffer(&mut self, ctx: &GpuContext) -> Result<Buffer, String> {
        let (width, height) = self.target.size();
        let desc = AHardwareBufferDesc {
            width,
            height,
            layers: 1,
            format: AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
            usage: AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER
                | AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE
                | AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY,
            stride: 0,
            rfu0: 0,
            rfu1: 0,
        };
        let mut ahb = null_mut();
        let buffers = self.ndk.buffers;
        // SAFETY: a valid description and out pointer.
        let status = unsafe { (buffers.allocate)(&desc, &mut ahb) };
        let ahb = NonNull::new(ahb).filter(|_| status == 0).ok_or(format!("AHardwareBuffer_allocate: {status}"))?;
        // From here, `cleanup` undoes whatever was made if a later step fails.
        let mut made = Made::default();
        // SAFETY: Vulkan calls on live handles; everything made is recorded in `made` and destroyed on failure.
        let result = unsafe { self.import(ctx, ahb, width, height, &mut made) };
        match result {
            Ok(buffer) => Ok(buffer),
            Err(e) => {
                // SAFETY: nothing made is in use yet.
                unsafe { made.destroy(&self.vk.device, self.pool) };
                // SAFETY: our reference from `allocate`.
                unsafe { (buffers.release)(ahb.as_ptr()) };
                Err(e)
            }
        }
    }

    /// # Safety
    /// See `new_buffer`.
    unsafe fn import(
        &mut self,
        ctx: &GpuContext,
        ahb: NonNull<AHardwareBuffer>,
        width: u32,
        height: u32,
        made: &mut Made,
    ) -> Result<Buffer, String> {
        let device = &self.vk.device;
        // SAFETY: forwarded from the caller.
        unsafe {
            let (image, memory) = self.vk.import(ahb, width, height, vk::ImageUsageFlags::COLOR_ATTACHMENT)?;
            made.image = image;
            made.memory = memory;
            let drawn = self.vk.exportable_semaphore()?;
            made.semaphores.push(drawn);
            let released = self.vk.semaphore()?;
            made.semaphores.push(released);

            let commands = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(3),
                )
                .map_err(|e| format!("command buffers: {e}"))?;
            made.commands.extend(&commands);
            let (ours, foreign) = (self.vk.family, vk::QUEUE_FAMILY_FOREIGN_EXT);
            let attachment = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            // The image as wgpu expects it before each frame: a colour attachment, ours.
            self.record(commands[0], image, vk::ImageLayout::UNDEFINED, attachment, ours, ours)?;
            self.record(commands[1], image, vk::ImageLayout::GENERAL, attachment, foreign, ours)?;
            // And as the compositor expects it: `GENERAL`, its own.
            self.record(commands[2], image, attachment, vk::ImageLayout::GENERAL, ours, foreign)?;

            let hal = ctx.device.as_hal::<Vulkan>().ok_or("not a Vulkan device")?;
            let desc = wgpu::hal::TextureDescriptor {
                label: Some("level compositor buffer"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUses::COLOR_TARGET,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: vec![],
            };
            // The image and memory are ours: destroyed after the wgpu texture (see `Drop for Buffer`'s owner).
            let hal_texture =
                hal.texture_from_raw(image, &desc, Some(Box::new(|| {})), wgpu::hal::vulkan::TextureMemory::External);
            drop(hal);
            let texture = ctx.device.create_texture_from_hal::<Vulkan>(
                hal_texture,
                &wgpu::TextureDescriptor {
                    label: Some("level compositor buffer"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                },
                wgpu::TextureUses::COLOR_TARGET,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let id = self.next_buffer_id;
            self.next_buffer_id += 1;
            *made = Made::default();
            Ok(Buffer {
                id,
                ahb,
                image,
                memory,
                view,
                texture: Some(texture),
                first: commands[0],
                acquire: commands[1],
                release: commands[2],
                released,
                drawn,
                state: State::New,
                fence: None,
            })
        }
    }

    /// Records a layout change and queue family transfer of `image` into `command`, for any number of submissions.
    ///
    /// # Safety
    /// `command` and `image` must be live and not in use.
    unsafe fn record(
        &self,
        command: vk::CommandBuffer,
        image: vk::Image,
        from: vk::ImageLayout,
        to: vk::ImageLayout,
        from_family: u32,
        to_family: u32,
    ) -> Result<(), String> {
        let attachment = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        // Leaving the colour attachment: after the frame's writes. Entering it: before the next frame's.
        let (src_stage, src_access, dst_stage, dst_access) = if from == attachment {
            (
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::AccessFlags::empty(),
            )
        } else {
            // From the stage the release fence's semaphore wait blocks, so the change happens after the compositor
            // is done reading.
            (
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags::empty(),
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            )
        };
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .old_layout(from)
            .new_layout(to)
            .src_queue_family_index(from_family)
            .dst_queue_family_index(to_family)
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let device = &self.vk.device;
        // SAFETY: forwarded from the caller.
        unsafe {
            let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::SIMULTANEOUS_USE);
            device.begin_command_buffer(command, &begin).map_err(|e| format!("record: {e}"))?;
            device.cmd_pipeline_barrier(
                command,
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            device.end_command_buffer(command).map_err(|e| format!("record: {e}"))
        }
    }

    /// Destroys every buffer once the GPU is done with them. The compositor keeps its own references to the
    /// AHardwareBuffers it still shows.
    fn drop_buffers(&mut self) {
        if self.buffers.is_empty() {
            return;
        }
        let _ = self.wgpu_device.poll(wgpu::PollType::wait_indefinitely());
        let device = &self.vk.device;
        // SAFETY: waits for our raw submissions too, after which nothing uses the buffers.
        unsafe {
            let _ = device.queue_wait_idle(self.vk.queue);
        }
        for mut buffer in self.buffers.drain(..) {
            // wgpu first (its texture is over the image), then the image and the rest.
            drop(buffer.texture.take());
            // SAFETY: idle (above); the handles belong to this buffer.
            unsafe {
                device.free_command_buffers(self.pool, &[buffer.first, buffer.acquire, buffer.release]);
                device.destroy_semaphore(buffer.released, None);
                device.destroy_semaphore(buffer.drawn, None);
                device.destroy_image(buffer.image, None);
                device.free_memory(buffer.memory, None);
                (self.ndk.buffers.release)(buffer.ahb.as_ptr());
            }
        }
        self.in_flight.clear();
    }
}

/// Takes the map off the screen and frees everything. The host's surface must still be alive (the GPU thread drops
/// this before `Map::detach_surface` returns).
impl Drop for Compositor {
    fn drop(&mut self) {
        self.drop_buffers();
        // SAFETY: plain NDK and Vulkan calls on handles this owns; the buffers are gone and the GPU idle.
        unsafe {
            let transaction = (self.ndk.transaction_create)();
            if !transaction.is_null() {
                (self.ndk.transaction_reparent)(transaction, self.control.as_ptr(), null_mut());
                (self.ndk.transaction_apply)(transaction);
                (self.ndk.transaction_delete)(transaction);
            }
            (self.ndk.control_release)(self.control.as_ptr());
            self.vk.device.destroy_command_pool(self.pool, None);
        }
    }
}

/// What `import` made so far, for undoing a failure.
#[derive(Default)]
struct Made {
    image: vk::Image,
    memory: vk::DeviceMemory,
    semaphores: Vec<vk::Semaphore>,
    commands: Vec<vk::CommandBuffer>,
}

impl Made {
    /// # Safety
    /// Nothing made may be in use.
    unsafe fn destroy(self, device: &ash::Device, pool: vk::CommandPool) {
        // SAFETY: forwarded from the caller; null handles are ignored by Vulkan.
        unsafe {
            if !self.commands.is_empty() {
                device.free_command_buffers(pool, &self.commands);
            }
            for semaphore in self.semaphores {
                device.destroy_semaphore(semaphore, None);
            }
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
        }
    }
}
