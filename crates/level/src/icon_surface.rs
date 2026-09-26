//! Icon surfaces (Android, Vulkan): windows an app draws into, whose frames become an icon (docs/PLAN.md §4.13).
//!
//! A marker showing an app view (a composable) shows it as an ordinary icon: the engine draws it in the map's own
//! frame with the map's camera, so it moves exactly with the map, where a view laid over the map reaches the screen a
//! frame apart from it. The app renders its view on the GPU into an [`IconSurface`], an `AImageReader`'s window, which
//! its UI toolkit draws into like any window. Each frame drawn is copied on the GPU into the icon's place in the atlas,
//! and the maps showing the icon draw again. Nothing goes through the CPU: the view is drawn on the GPU, its buffer is
//! imported into Vulkan, copied into the atlas page and handed back to the reader behind a fence.
//!
//! **Host side.** An [`IconSurface`] owns a reader and its window, at one size. Dropping it stops its frames; the icon
//! keeps the last one (`Engine::remove_icon` removes it). An app draws into a new surface when its view changes size,
//! and may drop a surface that sits idle and make a new one when the view changes again, so idle views keep no
//! buffers. Several surfaces can feed one icon: a frame of an older surface never replaces a newer one's.
//!
//! **Frames.** The reader's listener, on the reader's own thread, takes the newest frame (handing older ones back),
//! waits there until the app's GPU work drawing it is done, and leaves it for the GPU thread, which it tells. The GPU
//! queue never waits for an app's drawing, so a map frame never queues behind a view's. The GPU thread takes the frame
//! and
//! 1. under the icon atlas's lock, checks the surface is still wanted, and gives the icon a blank slot of the
//!    surface's size if it hasn't one (cleared by an ordinary atlas upload);
//! 2. writes the top row of the slot's transparent padding through wgpu and submits it: that leaves the page in the
//!    copy-destination layout wgpu tracks for it;
//! 3. submits a raw copy after that. It takes the buffer over from the foreign queue family (from `UNDEFINED`, which
//!    keeps its contents when acquiring from outside Vulkan, as Skia relies on), copies it into the slot, and hands it
//!    back; the submission's signal becomes the fence the reader waits on before the app draws into the buffer again.
//!
//! The page is left in the layout wgpu tracks, so wgpu's next use of it (drawing symbols) orders after the copy as
//! after its own write: its barrier from the copy-destination state covers every earlier transfer on the queue.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ash::vk;
use crossbeam_channel::Sender;
use level_core::symbol::{SymbolResources, lock_atlas};
use level_render::{AtlasPage, GpuContext, PageWrite, SymbolAtlases};
use level_text::IconKind;
use parking_lot::Mutex;
use wgpu::hal::api::Vulkan;

use crate::engine::Shared;
use crate::gpu_thread::Msg;
use crate::ndk::{
    AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, AHardwareBuffer, AHardwareBufferDesc, AIMAGE_FORMAT_RGBA_8888, AImage,
    AImageReader, AImageReaderImageListener, AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE, AMEDIA_OK, ANativeWindow, Buffers,
    ImageReaders,
};
use crate::vk_interop::{Vk, fence, wait_fence};

/// Images taken from a reader at once, at most: the one being copied, the one waiting for the GPU thread (or the newest
/// the listener has), and the next the listener takes.
const MAX_IMAGES: i32 = 3;
/// Buffers of one surface kept imported: the reader's, and the few more the app's toolkit draws into.
const MAX_IMPORTS: usize = 8;
/// Copies in flight at most before the GPU thread waits for the oldest.
const MAX_COPIES: usize = 8;

/// Why an icon surface couldn't be made.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum IconSurfaceError {
    /// The GPU can't take frames from other APIs here (it needs Vulkan and Android's hardware buffer interop), or it
    /// isn't ready yet ([`Engine::icon_surfaces_supported`](crate::Engine::icon_surfaces_supported)).
    #[error("this device can't draw icons from surfaces")]
    Unsupported,
    /// The size is empty or larger than an icon can be.
    #[error("an icon surface of {width} × {height} px is empty or larger than an icon can be ({max} px a side)")]
    Size {
        /// Width asked for.
        width: u32,
        /// Height asked for.
        height: u32,
        /// The largest side an icon can have.
        max: u32,
    },
    /// The pixel ratio isn't a positive number.
    #[error("icon surface pixel ratio {0} is not positive")]
    PixelRatio(f32),
    /// The image reader couldn't be made.
    #[error("the image reader failed ({0})")]
    Reader(i32),
}

/// Messages to the GPU thread about icon surfaces.
pub(crate) enum IconSurfaceMsg {
    /// A new surface: its reader, now the GPU thread's.
    Add(Box<Reader>),
    /// The host dropped surface `serial`.
    Drop(u64),
    /// Surface `serial` has a frame waiting.
    Frame(u64),
}

/// An icon surface's reader listener, shared by the reader's thread, the host and the GPU thread.
struct Listener {
    serial: u64,
    reader: NonNull<AImageReader>,
    commands: Sender<Msg>,
    /// The host still has the surface. Cleared under the icon atlas's lock (see [`IconSurface`]'s `Drop`).
    alive: AtomicBool,
    frames: Mutex<Frames>,
}

// SAFETY: NDK readers are thread-safe; the listener uses its reader only as `Frames::open` allows.
unsafe impl Send for Listener {}
// SAFETY: as above.
unsafe impl Sync for Listener {}

/// A reader's frames for the GPU thread.
struct Frames {
    /// The reader can be used. The GPU thread clears it before deleting the reader: the listener uses the reader only
    /// while holding this lock with this set, so deleting (which waits for the listener's thread, holding the reader's
    /// own lock) can't deadlock with it.
    open: bool,
    /// The newest frame, drawn, not yet taken by the GPU thread.
    ready: Option<TakenImage>,
    /// A `Frame` message is on its way and not yet handled.
    pending: bool,
}

unsafe extern "C" fn on_image_available(context: *mut c_void, _reader: *mut AImageReader) {
    // SAFETY: `context` is the reader's `Listener`, which the GPU thread keeps until after the reader is deleted,
    // when this isn't called any more.
    let listener = unsafe { &*context.cast::<Listener>() };
    listener.take_newest();
}

impl Listener {
    /// On the reader's thread: takes the newest frame (handing older ones back), waits until it's drawn, and leaves it
    /// for the GPU thread.
    fn take_newest(&self) {
        let Some(readers) = ImageReaders::get() else { return };
        let (image, drawn) = {
            let mut frames = self.frames.lock();
            if !frames.open {
                return;
            }
            let mut newest: Option<(TakenImage, Option<OwnedFd>)> = None;
            loop {
                let (mut image, mut fd) = (null_mut(), -1);
                // SAFETY: the reader is open (see `Frames::open`); out pointers are valid. The fence fd is ours.
                let status = unsafe { (readers.acquire_next_async)(self.reader.as_ptr(), &mut image, &mut fd) };
                let drawn = fence(fd);
                let Some(image) = NonNull::new(image).filter(|_| status == AMEDIA_OK) else {
                    if status != AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
                        log::warn!("icon surface: the image reader failed ({status})");
                    }
                    break;
                };
                // Newer than the frame waiting for the GPU thread, which goes.
                frames.ready = None;
                if let Some((older, older_drawn)) = newest.replace((TakenImage { image, readers }, drawn)) {
                    // Back to the app's toolkit, which draws into it again once it's drawn.
                    older.release(older_drawn.map_or(-1, IntoRawFd::into_raw_fd));
                }
            }
            let Some(newest) = newest else { return };
            newest
        };
        // Waited for here, not on the GPU queue: a map frame never waits for an app's drawing.
        if let Some(drawn) = drawn {
            wait_fence(&drawn);
        }
        let mut frames = self.frames.lock();
        if !frames.open {
            // The reader is being deleted, which takes the image back: it mustn't be used any more.
            std::mem::forget(image);
            return;
        }
        frames.ready = Some(image);
        let tell = !frames.pending && self.alive.load(Ordering::Acquire);
        frames.pending |= tell;
        drop(frames);
        if tell {
            let _ = self.commands.send(Msg::IconSurface(IconSurfaceMsg::Frame(self.serial)));
        }
    }

    /// On the GPU thread: the newest frame, if one waits.
    fn take(&self) -> Option<TakenImage> {
        let mut frames = self.frames.lock();
        frames.pending = false;
        frames.ready.take()
    }
}

/// A window whose frames become the icon `name` (see the module docs), from
/// [`Engine::create_icon_surface`](crate::Engine::create_icon_surface).
pub struct IconSurface {
    serial: u64,
    size: (u32, u32),
    /// Our reference to the reader's window.
    window: NonNull<ANativeWindow>,
    listener: Arc<Listener>,
    shared: Arc<Shared>,
}

// SAFETY: native windows are reference counted and thread-safe; the rest is `Send`.
unsafe impl Send for IconSurface {}
// SAFETY: `&IconSurface` only reads plain fields.
unsafe impl Sync for IconSurface {}

impl std::fmt::Debug for IconSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconSurface").field("serial", &self.serial).field("size", &self.size).finish()
    }
}

impl IconSurface {
    /// A surface of `width` × `height` px for the icon `name`, at `pixel_ratio` px per dp.
    pub(crate) fn new(
        shared: &Arc<Shared>,
        name: &str,
        width: u32,
        height: u32,
        pixel_ratio: f32,
    ) -> Result<Self, IconSurfaceError> {
        if shared.icon_surfaces_supported() != Some(true) {
            return Err(IconSurfaceError::Unsupported);
        }
        let (Some(readers), Some(buffers)) = (ImageReaders::get(), Buffers::get()) else {
            return Err(IconSurfaceError::Unsupported);
        };
        let max = shared.resources.max_icon_side();
        if width == 0 || height == 0 || width > max || height > max {
            return Err(IconSurfaceError::Size { width, height, max });
        }
        if !(pixel_ratio.is_finite() && pixel_ratio > 0.0) {
            return Err(IconSurfaceError::PixelRatio(pixel_ratio));
        }
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let mut reader = null_mut();
        // SAFETY: plain NDK calls with valid out pointers; the sizes fit an i32 (at most an atlas page).
        let status = unsafe {
            (readers.new_with_usage)(
                width as i32,
                height as i32,
                AIMAGE_FORMAT_RGBA_8888,
                AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
                MAX_IMAGES,
                &mut reader,
            )
        };
        let reader = NonNull::new(reader).filter(|_| status == AMEDIA_OK).ok_or(IconSurfaceError::Reader(status))?;
        let listener = Arc::new(Listener {
            serial,
            reader,
            commands: shared.commands.clone(),
            alive: AtomicBool::new(true),
            frames: Mutex::new(Frames { open: true, ready: None, pending: false }),
        });
        let mut callback = Box::new(AImageReaderImageListener {
            context: Arc::as_ptr(&listener).cast_mut().cast(),
            on_image_available: Some(on_image_available),
        });
        let mut window = null_mut();
        // SAFETY: the reader is live; the callback and its context stay alive until the reader is deleted (they
        // move to the GPU thread's `Reader`, which deletes the reader before dropping them).
        let status = unsafe {
            let status = (readers.window)(reader.as_ptr(), &mut window);
            if status == AMEDIA_OK && !window.is_null() {
                (buffers.window_acquire)(window);
                (readers.set_listener)(reader.as_ptr(), &mut *callback)
            } else {
                status
            }
        };
        let reader = Reader {
            serial,
            name: name.into(),
            size: (width, height),
            pixel_ratio,
            listener: listener.clone(),
            _callback: callback,
            imports: Vec::new(),
        };
        let Some(window) = NonNull::new(window).filter(|_| status == AMEDIA_OK) else {
            if !window.is_null() {
                // SAFETY: the reference acquired above.
                unsafe { (buffers.window_release)(window) };
            }
            drop(reader);
            return Err(IconSurfaceError::Reader(status));
        };
        shared.send(Msg::IconSurface(IconSurfaceMsg::Add(Box::new(reader))));
        Ok(Self { serial, size: (width, height), window, listener, shared: shared.clone() })
    }

    /// The window to draw into (an `ANativeWindow*`), valid while this lives. Its buffers are `width` × `height`
    /// RGBA8, premultiplied, as Android surfaces are.
    pub fn window(&self) -> NonNull<c_void> {
        self.window
    }

    /// Width and height in px.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The window as a Java `android.view.Surface`: a new local reference in the frame of `env` (a `JNIEnv*` of the
    /// calling thread), or null if the surface couldn't be made.
    ///
    /// # Safety
    /// `env` must be the calling thread's `JNIEnv*`.
    pub unsafe fn java_surface(&self, env: *mut c_void) -> *mut c_void {
        let Some(buffers) = Buffers::get() else { return null_mut() };
        // SAFETY: a live window; `env` is guaranteed by the caller.
        unsafe { (buffers.window_to_surface)(env, self.window.as_ptr()) }
    }
}

impl Drop for IconSurface {
    fn drop(&mut self) {
        // Under the atlas's lock: a frame being copied either registered its slot before this (and `remove_icon`
        // after this removes it), or sees the surface is gone.
        {
            let symbols = self.shared.resources.symbols();
            let _atlas = lock_atlas(&symbols.icons);
            self.listener.alive.store(false, Ordering::Release);
        }
        self.shared.send(Msg::IconSurface(IconSurfaceMsg::Drop(self.serial)));
        if let Some(buffers) = Buffers::get() {
            // SAFETY: our reference, from `new`.
            unsafe { (buffers.window_release)(self.window.as_ptr()) };
        }
    }
}

/// A surface's reader, on the GPU thread, with the buffers of it imported so far.
pub(crate) struct Reader {
    serial: u64,
    name: Arc<str>,
    size: (u32, u32),
    pixel_ratio: f32,
    /// Its reader's, which this deletes.
    listener: Arc<Listener>,
    /// The listener the reader calls (the NDK may keep a pointer to it).
    _callback: Box<AImageReaderImageListener>,
    imports: Vec<Import>,
}

// SAFETY: the reader is only used by the GPU thread once the host has made it (NDK readers are thread-safe).
unsafe impl Send for Reader {}

impl Drop for Reader {
    /// Closes the reader to its listener and deletes it. Its imports must be destroyed first (`IconSurfaces::remove`).
    fn drop(&mut self) {
        debug_assert!(self.imports.is_empty(), "imports outlive their reader");
        {
            let mut frames = self.listener.frames.lock();
            frames.open = false;
            frames.ready = None;
        }
        let Some(readers) = ImageReaders::get() else { return };
        let reader = self.listener.reader.as_ptr();
        // SAFETY: the reader is live; afterwards nothing of it is used (the listener sees it closed). Deleting it
        // waits for its listener's thread, and takes back an image the listener still has.
        unsafe {
            (readers.set_listener)(reader, null_mut());
            (readers.delete)(reader);
        }
    }
}

/// One of a reader's buffers, imported into Vulkan.
struct Import {
    /// Our reference to the buffer.
    ahb: NonNull<AHardwareBuffer>,
    image: vk::Image,
    memory: vk::DeviceMemory,
}

/// An image taken from a reader, handed back when dropped (with `release`'s fence, or none). Its reader must be open
/// then (see [`Frames::open`]).
struct TakenImage {
    image: NonNull<AImage>,
    readers: &'static ImageReaders,
}

// SAFETY: NDK images may be used from any thread.
unsafe impl Send for TakenImage {}

impl TakenImage {
    /// Hands the image back to its reader, which reuses the buffer once `fence` (an fd we own, or -1) signals.
    fn release(self, fence: c_int) {
        let (image, readers) = (self.image, self.readers);
        std::mem::forget(self);
        // SAFETY: the image is live and ours; the fence's ownership passes to the NDK.
        unsafe { (readers.image_delete_async)(image.as_ptr(), fence) };
    }
}

impl Drop for TakenImage {
    fn drop(&mut self) {
        // SAFETY: the image is live and ours; nothing of it is in use.
        unsafe { (self.readers.image_delete_async)(self.image.as_ptr(), -1) };
    }
}

/// A copy's command buffer and synchronisation, reused once its fence signals.
struct CopySlot {
    command: vk::CommandBuffer,
    fence: vk::Fence,
    /// Signalled when the copy is done (exported as the reader's release fence).
    signal: vk::Semaphore,
    busy: bool,
}

/// Raw Vulkan for the copies, made on the first frame.
struct Copier {
    /// Keeps wgpu's device (and so the raw one) alive while this lives.
    _wgpu_device: wgpu::Device,
    vk: Vk,
    pool: vk::CommandPool,
    slots: Vec<CopySlot>,
}

/// A frame now in an icon: which icon, and whether its slot is new (the icon changed size).
pub(crate) struct Shown {
    pub name: Arc<str>,
    pub resized: bool,
}

/// Every icon surface, on the GPU thread.
#[derive(Default)]
pub(crate) struct IconSurfaces {
    readers: HashMap<u64, Reader>,
    /// By icon: the newest surface whose frame it shows.
    shown: HashMap<Arc<str>, u64>,
    copier: Option<Copier>,
    /// Surfaces with a frame waiting while the engine was paused.
    deferred: Vec<u64>,
}

/// Whether icon surfaces work with `ctx`: Vulkan with the interop extensions, and image readers.
pub(crate) fn supported(ctx: &GpuContext) -> bool {
    ctx.extra_extensions
        && ctx.caps.backend == wgpu::Backend::Vulkan
        && ImageReaders::get().is_some()
        && Buffers::get().is_some()
}

impl IconSurfaces {
    pub(crate) fn add(&mut self, reader: Reader) {
        self.readers.insert(reader.serial, reader);
    }

    /// Surface `serial` has a frame waiting, but the engine is paused: it's taken on [`resume`](Self::resume).
    pub(crate) fn defer(&mut self, serial: u64) {
        if !self.deferred.contains(&serial) {
            self.deferred.push(serial);
        }
    }

    /// The surfaces whose frames waited while the engine was paused.
    pub(crate) fn resume(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.deferred)
    }

    /// The host dropped surface `serial`: once the GPU is done with its buffers, they and its reader go.
    pub(crate) fn remove(&mut self, serial: u64) {
        let Some(mut reader) = self.readers.remove(&serial) else { return };
        self.deferred.retain(|&s| s != serial);
        if let Some(copier) = &mut self.copier {
            copier.wait_all();
            copier.destroy_imports(&mut reader.imports);
        }
        if !self.readers.values().any(|r| r.name == reader.name) {
            self.shown.remove(&reader.name);
        }
    }

    /// Copies surface `serial`'s newest frame into its icon (see the module docs). `None` if there was none to copy,
    /// or it couldn't be.
    pub(crate) fn frame(
        &mut self,
        serial: u64,
        ctx: &GpuContext,
        atlases: &mut SymbolAtlases,
        resources: &SymbolResources,
    ) -> Option<Shown> {
        let reader = self.readers.get_mut(&serial)?;
        // From here a new frame sends a new message.
        let image = reader.listener.take()?;
        // A newer surface feeds the icon now.
        if self.shown.get(&reader.name).is_some_and(|&newest| newest > serial) {
            return None;
        }
        let buffers = Buffers::get()?;
        let mut ahb = null_mut();
        // SAFETY: the image is live; the buffer is valid while it is (an import takes a reference to keep it).
        let status = unsafe { (image.readers.image_buffer)(image.image.as_ptr(), &mut ahb) };
        let ahb = NonNull::new(ahb).filter(|_| status == AMEDIA_OK)?;
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: a live buffer and a valid out pointer.
        unsafe { (buffers.describe)(ahb.as_ptr(), &mut desc) };

        // The icon's slot, if the surface is still wanted.
        let (entry, resized) = {
            let mut atlas = lock_atlas(&resources.icons);
            if !reader.listener.alive.load(Ordering::Acquire) {
                return None;
            }
            let (width, height) = reader.size;
            let current = atlas.find(&reader.name).and_then(|id| atlas.get(id)).filter(|entry| {
                entry.kind == IconKind::Color
                    && entry.inner_rect()[2..] == [width, height]
                    && entry.texels_per_dp == reader.pixel_ratio
            });
            match current {
                Some(entry) => (entry, false),
                None => match atlas.insert_blank(&reader.name, width, height, reader.pixel_ratio) {
                    Ok(entry) => (entry, true),
                    Err(e) => {
                        log::warn!("icon {:?} can't show its surface: {e}", reader.name);
                        return None;
                    }
                },
            }
        };
        self.shown.insert(reader.name.clone(), serial);
        if resized {
            // The slot's clearing upload (which also makes the page, the first time).
            crate::gpu_thread::upload_atlases(ctx, atlases, resources);
        }
        // The page into wgpu's copy-destination state: its top padding row, zeros already, written again.
        let page = AtlasPage::ColorIcon(entry.page);
        let [x, y, width, _] = entry.rect.map(u32::from);
        let zeros = vec![0u8; width as usize * 4];
        let page_size = atlases.page_size(page)?;
        let write = PageWrite { page, page_size, x, y, width, height: 1, data: &zeros };
        if let Err(e) = atlases.write(ctx, &write) {
            log::warn!("icon surface: {e}");
            return None;
        }
        ctx.queue.submit([]);
        // SAFETY: the page's image, alive while the atlases are (the GPU thread's).
        let target = unsafe { atlases.page_texture(page)?.as_hal::<Vulkan>()?.raw_handle() };

        let copier = match &mut self.copier {
            Some(copier) => copier,
            None => match Copier::new(ctx) {
                Ok(copier) => self.copier.insert(copier),
                Err(e) => {
                    log::error!("icon surfaces can't copy: {e}");
                    return None;
                }
            },
        };
        let source = match copier.import(reader, ahb, buffers, desc.width, desc.height) {
            Ok(source) => source,
            Err(e) => {
                log::warn!("icon surface buffer import: {e}");
                return None;
            }
        };
        let [ix, iy, iw, ih] = entry.inner_rect();
        let extent = [desc.width.min(iw), desc.height.min(ih)];
        // SAFETY: both images are live, the source drawn and ours until the release fence; the target is an atlas
        // page wgpu left in the copy-destination layout.
        match unsafe { copier.copy(source, target, [ix, iy], extent) } {
            Ok(release) => image.release(release),
            Err(e) => {
                log::warn!("icon surface copy: {e}");
                return None;
            }
        }
        Some(Shown { name: reader.name.clone(), resized })
    }
}

impl Drop for IconSurfaces {
    fn drop(&mut self) {
        let serials: Vec<u64> = self.readers.keys().copied().collect();
        for serial in serials {
            self.remove(serial);
        }
        if let Some(copier) = self.copier.take() {
            drop(copier);
        }
    }
}

impl Copier {
    fn new(ctx: &GpuContext) -> Result<Self, String> {
        let vk = Vk::new(ctx)?;
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(vk.family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER | vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: a valid create info on wgpu's live device.
        let pool = unsafe { vk.device.create_command_pool(&info, None) }.map_err(|e| format!("command pool: {e}"))?;
        Ok(Self { _wgpu_device: ctx.device.clone(), vk, pool, slots: Vec::new() })
    }

    /// The image over `ahb` (a buffer of `reader`'s), imported the first time it's seen.
    fn import(
        &mut self,
        reader: &mut Reader,
        ahb: NonNull<AHardwareBuffer>,
        buffers: &Buffers,
        width: u32,
        height: u32,
    ) -> Result<vk::Image, String> {
        if let Some(import) = reader.imports.iter().find(|import| import.ahb == ahb) {
            return Ok(import.image);
        }
        if reader.imports.len() >= MAX_IMPORTS {
            // The toolkit moved to new buffers: the old ones go (once no copy reads them).
            self.wait_all();
            let mut oldest = vec![reader.imports.remove(0)];
            self.destroy_imports(&mut oldest);
        }
        let usage = vk::ImageUsageFlags::TRANSFER_SRC;
        // SAFETY: the buffer is live (the image holding it is), and our reference below keeps it so.
        let (image, memory) = unsafe { self.vk.import(ahb, width, height, usage)? };
        // SAFETY: a live buffer; the reference is released with the import.
        unsafe { (buffers.acquire)(ahb.as_ptr()) };
        reader.imports.push(Import { ahb, image, memory });
        Ok(image)
    }

    /// Destroys `imports` and lets go of their buffers. No copy may be using them.
    fn destroy_imports(&self, imports: &mut Vec<Import>) {
        let buffers = Buffers::get();
        for import in imports.drain(..) {
            // SAFETY: no pending work uses them (the caller waited); the reference is ours.
            unsafe {
                self.vk.device.destroy_image(import.image, None);
                self.vk.device.free_memory(import.memory, None);
                if let Some(buffers) = buffers {
                    (buffers.release)(import.ahb.as_ptr());
                }
            }
        }
    }

    /// Waits for every copy in flight.
    fn wait_all(&mut self) {
        let fences: Vec<vk::Fence> = self.slots.iter().filter(|slot| slot.busy).map(|slot| slot.fence).collect();
        if fences.is_empty() {
            return;
        }
        // SAFETY: live fences of submitted work.
        unsafe {
            if let Err(e) = self.vk.device.wait_for_fences(&fences, true, u64::MAX) {
                log::error!("icon surface copies: {e}");
            }
            let _ = self.vk.device.reset_fences(&fences);
        }
        self.slots.iter_mut().for_each(|slot| slot.busy = false);
    }

    /// A slot no copy is using: a finished one, a new one, or the oldest once it finishes.
    fn free_slot(&mut self) -> Result<usize, String> {
        let device = &self.vk.device;
        for (index, slot) in self.slots.iter_mut().enumerate() {
            // SAFETY: a live fence.
            if !slot.busy || unsafe { device.get_fence_status(slot.fence) } == Ok(true) {
                if slot.busy {
                    // SAFETY: signalled, so no longer in use.
                    unsafe { device.reset_fences(&[slot.fence]) }.map_err(|e| format!("fence: {e}"))?;
                    slot.busy = false;
                }
                return Ok(index);
            }
        }
        if self.slots.len() < MAX_COPIES {
            let slot = self.new_slot()?;
            self.slots.push(slot);
            return Ok(self.slots.len() - 1);
        }
        self.wait_all();
        Ok(0)
    }

    fn new_slot(&self) -> Result<CopySlot, String> {
        let device = &self.vk.device;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: valid create infos on the live device; on failure what was made is destroyed.
        unsafe {
            let command = device.allocate_command_buffers(&info).map_err(|e| format!("command buffer: {e}"))?[0];
            let made = (|| {
                let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| format!("{e}"))?;
                match self.vk.exportable_semaphore() {
                    Ok(signal) => Ok((fence, signal)),
                    Err(e) => {
                        device.destroy_fence(fence, None);
                        Err(e)
                    }
                }
            })();
            match made {
                Ok((fence, signal)) => Ok(CopySlot { command, fence, signal, busy: false }),
                Err(e) => {
                    device.free_command_buffers(self.pool, &[command]);
                    Err(e)
                }
            }
        }
    }

    /// Copies `extent` texels of `source` (a reader's buffer, drawn, the foreign queue family's) to `offset` in
    /// `target` (an atlas page in `TRANSFER_DST_OPTIMAL`). Returns the fence the reader must wait for before the
    /// buffer is drawn into again.
    ///
    /// # Safety
    /// See [`IconSurfaces::frame`].
    unsafe fn copy(
        &mut self,
        source: vk::Image,
        target: vk::Image,
        offset: [u32; 2],
        extent: [u32; 2],
    ) -> Result<c_int, String> {
        let index = self.free_slot()?;
        let slot = &self.slots[index];
        let device = &self.vk.device;
        let (ours, foreign) = (self.vk.family, vk::QUEUE_FAMILY_FOREIGN_EXT);
        let color = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        // The buffer from the app's toolkit, contents kept; the page after wgpu's write to it.
        let acquire = [
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .src_queue_family_index(foreign)
                .dst_queue_family_index(ours)
                .image(source)
                .subresource_range(color),
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(target)
                .subresource_range(color),
        ];
        // And the buffer back to the toolkit.
        let release = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(ours)
            .dst_queue_family_index(foreign)
            .image(source)
            .subresource_range(color);
        let layers = vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let region = vk::ImageCopy {
            src_subresource: layers,
            src_offset: vk::Offset3D::default(),
            dst_subresource: layers,
            dst_offset: vk::Offset3D { x: offset[0] as i32, y: offset[1] as i32, z: 0 },
            extent: vk::Extent3D { width: extent[0], height: extent[1], depth: 1 },
        };
        // SAFETY: the slot is free (its last submission finished); handles are live (the caller's contract).
        unsafe {
            let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device.begin_command_buffer(slot.command, &begin).map_err(|e| format!("record: {e}"))?;
            let transfer = vk::PipelineStageFlags::TRANSFER;
            device.cmd_pipeline_barrier(
                slot.command,
                transfer,
                transfer,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &acquire,
            );
            device.cmd_copy_image(
                slot.command,
                source,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                target,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
            device.cmd_pipeline_barrier(
                slot.command,
                transfer,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[release],
            );
            device.end_command_buffer(slot.command).map_err(|e| format!("record: {e}"))?;

            let commands = [slot.command];
            let signals = [slot.signal];
            let submit = vk::SubmitInfo::default().command_buffers(&commands).signal_semaphores(&signals);
            device.queue_submit(self.vk.queue, &[submit], slot.fence).map_err(|e| format!("submit: {e}"))?;
            self.slots[index].busy = true;
            match self.vk.export_fence(self.slots[index].signal) {
                Ok(fence) => Ok(fence),
                Err(e) => {
                    // No fence to hand over: the buffer goes back only once the copy is done. The semaphore stays
                    // signalled with nothing to wait on it, so it's replaced.
                    log::warn!("icon surface release {e}; waiting for the copy");
                    self.wait_all();
                    let slot = self.slots.swap_remove(index);
                    let device = &self.vk.device;
                    device.destroy_fence(slot.fence, None);
                    device.destroy_semaphore(slot.signal, None);
                    device.free_command_buffers(self.pool, &[slot.command]);
                    Ok(-1)
                }
            }
        }
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        // SAFETY: waits for everything this submitted, then destroys what it made.
        unsafe {
            let _ = self.vk.device.queue_wait_idle(self.vk.queue);
            for slot in self.slots.drain(..) {
                self.vk.device.destroy_fence(slot.fence, None);
                self.vk.device.destroy_semaphore(slot.signal, None);
            }
            self.vk.device.destroy_command_pool(self.pool, None);
        }
    }
}
