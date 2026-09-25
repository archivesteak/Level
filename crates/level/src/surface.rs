//! How a host hands the engine something to draw on.

use std::any::Any;
use std::ffi::c_void;
use std::fmt;
use std::ptr::NonNull;

use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

/// Something the engine can create a GPU surface on.
pub enum SurfaceSource {
    /// A window the engine keeps alive while it draws on it (desktop). Create with [`SurfaceSource::window`].
    Window(WindowSurface),
    /// Raw platform handles, e.g. an Android `ANativeWindow`. Create with [`SurfaceSource::raw`].
    Raw(RawSurface),
    /// A `CAMetalLayer` (iOS, macOS). Create with [`SurfaceSource::metal_layer`].
    MetalLayer(MetalLayer),
}

impl fmt::Debug for SurfaceSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SurfaceSource::Window(window) => f.debug_tuple("SurfaceSource::Window").field(&window.raw.window).finish(),
            SurfaceSource::Raw(raw) => f.debug_tuple("SurfaceSource::Raw").field(&raw.window).finish(),
            SurfaceSource::MetalLayer(layer) => f.debug_tuple("SurfaceSource::MetalLayer").field(&layer.0).finish(),
        }
    }
}

/// Raw display and window handles. See [`SurfaceSource::raw`].
#[derive(Debug)]
pub struct RawSurface {
    pub(crate) display: RawDisplayHandle,
    pub(crate) window: RawWindowHandle,
}

// SAFETY: the handles are only dereferenced by wgpu on the GPU thread while the caller keeps them alive (the contract
// of `SurfaceSource::raw`); Android's ANativeWindow and the other platform windows wgpu supports may be used from any
// thread.
unsafe impl Send for RawSurface {}

/// A window's handles, read on its own thread, and the window itself. See [`SurfaceSource::window`].
pub struct WindowSurface {
    raw: RawSurface,
    window: Box<dyn Any + Send>,
}

/// A `CAMetalLayer` pointer. See [`SurfaceSource::metal_layer`].
#[derive(Debug)]
pub struct MetalLayer(pub(crate) NonNull<c_void>);

// SAFETY: wgpu retains the layer when it creates the surface, and Metal layers may be drawn to from any thread.
// The caller keeps it alive until then (the contract of `SurfaceSource::metal_layer`).
unsafe impl Send for MetalLayer {}

/// A surface and whatever must outlive it.
pub(crate) struct CreatedSurface {
    pub surface: wgpu::Surface<'static>,
    /// The window a [`SurfaceSource::Window`] keeps alive. Drop it after the surface.
    pub owner: Option<Box<dyn Any + Send>>,
}

impl SurfaceSource {
    /// Draws on `window`, such as an `Arc<winit::window::Window>`. Call it on the window's own thread: the handles
    /// are read here (winit only hands them out there), then the surface is created on the engine's GPU thread,
    /// which keeps `window` alive until the surface is released. Keep a reference of your own, so the window isn't
    /// dropped on the GPU thread.
    ///
    /// On macOS, embed a `CAMetalLayer` with [`metal_layer`](Self::metal_layer) instead: AppKit views may only be
    /// touched on the main thread.
    pub fn window<W>(window: W) -> Result<Self, HandleError>
    where
        W: HasWindowHandle + HasDisplayHandle + Send + 'static,
    {
        let raw = RawSurface { display: window.display_handle()?.as_raw(), window: window.window_handle()?.as_raw() };
        Ok(SurfaceSource::Window(WindowSurface { raw, window: Box::new(window) }))
    }

    /// Wraps raw handles.
    ///
    /// # Safety
    /// The handles must be valid, and must stay valid until [`Map::detach_surface`](crate::Map::detach_surface)
    /// returns (or the map is dropped).
    pub unsafe fn raw(display: RawDisplayHandle, window: RawWindowHandle) -> Self {
        SurfaceSource::Raw(RawSurface { display, window })
    }

    /// Wraps a `CAMetalLayer*`.
    ///
    /// # Safety
    /// `layer` must point to a live `CAMetalLayer` that stays alive until the surface is attached.
    pub unsafe fn metal_layer(layer: NonNull<c_void>) -> Self {
        SurfaceSource::MetalLayer(MetalLayer(layer))
    }

    /// Creates the wgpu surface. Called on the GPU thread.
    pub(crate) fn create(self, instance: &wgpu::Instance) -> Result<CreatedSurface, String> {
        match self {
            SurfaceSource::Window(WindowSurface { raw, window }) => {
                // SAFETY: the handles came from `window`, which is returned alongside the surface and dropped after it.
                let surface = unsafe { create_raw(instance, &raw) }?;
                Ok(CreatedSurface { surface, owner: Some(window) })
            }
            SurfaceSource::Raw(raw) => {
                // SAFETY: the caller of `SurfaceSource::raw` guaranteed the handles outlive the surface.
                let surface = unsafe { create_raw(instance, &raw) }?;
                Ok(CreatedSurface { surface, owner: None })
            }
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            SurfaceSource::MetalLayer(layer) => {
                // SAFETY: the caller of `SurfaceSource::metal_layer` guaranteed a live CAMetalLayer; wgpu retains it.
                let surface = unsafe {
                    instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer.0.as_ptr()))
                }
                .map_err(|e| e.to_string())?;
                Ok(CreatedSurface { surface, owner: None })
            }
            #[cfg(not(all(target_vendor = "apple", feature = "metal")))]
            SurfaceSource::MetalLayer(_) => Err("Metal layers need an Apple platform with the `metal` feature".into()),
        }
    }
}

/// # Safety
/// The handles must stay valid for the surface's lifetime.
unsafe fn create_raw(instance: &wgpu::Instance, raw: &RawSurface) -> Result<wgpu::Surface<'static>, String> {
    // SAFETY: forwarded to the caller.
    unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw.display),
            raw_window_handle: raw.window,
        })
    }
    .map_err(|e| e.to_string())
}
