//! Apple: a host-paced map's frames presented in the host's Core Animation transaction (`docs/PLAN.md` §4.13).
//!
//! A view laid over a map moves in the host's Core Animation transactions, while a `CAMetalLayer`'s frames reach the
//! screen on their own. With `presentsWithTransaction`, a drawable presented on a thread goes to the screen with that
//! thread's transaction instead. So for a [host frame](crate::Map::host_frame) the GPU thread draws into a drawable
//! acquired that way and hands it to the host's thread, which presents it ([`HostFrame::wait`](crate::HostFrame::wait))
//! in the transaction that moves its views: both reach the screen together. The map's own frames present at once, as
//! usual.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};

/// A map's `CAMetalLayer`, presenting its frames either at once or with the presenting thread's transaction.
pub(crate) struct PresentingLayer {
    layer: Retained<AnyObject>,
    with_transaction: bool,
}

// SAFETY: a Metal layer's drawables and presentation properties may be used from any thread (wgpu draws on it from
// the GPU thread); it's only used there.
unsafe impl Send for PresentingLayer {}

impl PresentingLayer {
    /// Retains `layer`.
    ///
    /// # Safety
    /// `layer` must be a live `CAMetalLayer`.
    pub(crate) unsafe fn new(layer: NonNull<c_void>) -> Option<Self> {
        // SAFETY: a live Objective-C object, guaranteed by the caller.
        let layer = unsafe { Retained::retain(layer.as_ptr().cast::<AnyObject>()) }?;
        // SAFETY: a `CAMetalLayer` property.
        let with_transaction: bool = unsafe { msg_send![&*layer, presentsWithTransaction] };
        Some(Self { layer, with_transaction })
    }

    /// Drawables acquired from now present with the presenting thread's transaction (`true`), or at once.
    pub(crate) fn set_with_transaction(&mut self, on: bool) {
        if self.with_transaction == on {
            return;
        }
        self.with_transaction = on;
        // SAFETY: a `CAMetalLayer` property. Setting it opens an implicit transaction on this thread, which has no run
        // loop to commit it: flushed at once.
        unsafe {
            let _: () = msg_send![&*self.layer, setPresentsWithTransaction: on];
            let _: () = msg_send![class!(CATransaction), flush];
        }
    }
}

/// A host frame's drawable, drawn and submitted, for the host's thread to present in its transaction.
#[derive(Debug)]
pub(crate) struct HostPresent {
    texture: wgpu::SurfaceTexture,
    queue: wgpu::Queue,
}

impl HostPresent {
    pub(crate) fn new(texture: wgpu::SurfaceTexture, queue: wgpu::Queue) -> Self {
        Self { texture, queue }
    }

    /// Presents the frame with the calling thread's Core Animation transaction: once the GPU has it scheduled, it's
    /// shown when the transaction commits.
    pub(crate) fn present(self) {
        self.queue.present(self.texture);
    }
}
