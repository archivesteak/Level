//! Vsync from `AChoreographer` on a dedicated looper thread, and the 120 Hz frame-rate hint.
//!
//! The engine calls [`Choreographer::request_vsync`] only while it has something to draw; this wakes the looper
//! thread, which posts one frame callback. The callback forwards Choreographer's frame time (CLOCK_MONOTONIC ns, the
//! vsync the frame is for) to the engine, so animations are timed from the display, not the wall clock.

use std::ffi::{c_long, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, OnceLock};

use level::{VsyncRequester, VsyncSink};

struct State {
    looper: AtomicPtr<ndk_sys::ALooper>,
    requested: AtomicBool,
    posted: AtomicBool,
    shutdown: AtomicBool,
    sink: OnceLock<VsyncSink>,
}

/// A Choreographer-driven vsync source. Cheap to clone the `Arc`.
pub struct Choreographer {
    state: Arc<State>,
}

impl Choreographer {
    /// Starts the looper thread. Frames go nowhere until [`connect`](Self::connect) is called.
    pub fn start() -> Arc<Self> {
        let state = Arc::new(State {
            looper: AtomicPtr::new(null_mut()),
            requested: AtomicBool::new(false),
            posted: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            sink: OnceLock::new(),
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread_state = state.clone();
        std::thread::Builder::new()
            .name("level-vsync".into())
            .spawn(move || run(&thread_state, &ready_tx))
            .expect("spawn vsync thread");
        let _ = ready_rx.recv();
        Arc::new(Self { state })
    }

    /// Sends vsync callbacks to the engine behind `sink`.
    pub fn connect(&self, sink: VsyncSink) {
        let _ = self.state.sink.set(sink);
    }
}

impl VsyncRequester for Choreographer {
    fn request_vsync(&self) {
        self.state.requested.store(true, Ordering::Release);
        wake(&self.state);
    }
}

impl Drop for Choreographer {
    fn drop(&mut self) {
        self.state.shutdown.store(true, Ordering::Release);
        wake(&self.state);
    }
}

fn wake(state: &State) {
    let looper = state.looper.load(Ordering::Acquire);
    if !looper.is_null() {
        // SAFETY: the looper pointer stays valid for the life of the vsync thread, which only exits after shutdown
        // is set; ALooper_wake is documented as callable from any thread.
        unsafe { ndk_sys::ALooper_wake(looper) };
    }
}

fn run(state: &Arc<State>, ready: &std::sync::mpsc::Sender<()>) {
    // SAFETY: plain NDK calls on this thread: prepare a looper for it, then get this thread's choreographer.
    let (looper, choreographer) = unsafe {
        let looper = ndk_sys::ALooper_prepare(0);
        ndk_sys::ALooper_acquire(looper);
        (looper, ndk_sys::AChoreographer_getInstance())
    };
    state.looper.store(looper, Ordering::Release);
    let _ = ready.send(());
    if choreographer.is_null() {
        log::error!("AChoreographer unavailable; frames will not be paced");
        return;
    }
    let data = Arc::as_ptr(state).cast_mut().cast::<c_void>();
    while !state.shutdown.load(Ordering::Acquire) {
        if state.requested.swap(false, Ordering::AcqRel) && !state.posted.swap(true, Ordering::AcqRel) {
            // SAFETY: `choreographer` belongs to this thread; `data` points to the `State` kept alive by the `Arc`
            // this thread holds until it returns, which only happens after the last callback could have run.
            // `postFrameCallback` (API 24) takes a `long` frame time, which is 64-bit on the ABIs we ship
            // (arm64-v8a, x86_64), so the 32-bit overflow it was deprecated for doesn't apply.
            #[allow(deprecated)]
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback(choreographer, Some(on_frame), data)
            };
        }
        // SAFETY: polls this thread's looper; wakes on ALooper_wake or when the posted frame callback is due.
        unsafe { ndk_sys::ALooper_pollOnce(-1, null_mut(), null_mut(), null_mut()) };
    }
    // SAFETY: balances the ALooper_acquire above.
    unsafe { ndk_sys::ALooper_release(looper) };
}

unsafe extern "C" fn on_frame(frame_time_nanos: c_long, data: *mut c_void) {
    // SAFETY: `data` is the `State` pointer passed in `run`, alive while the thread runs (see there).
    let state = unsafe { &*data.cast::<State>() };
    state.posted.store(false, Ordering::Release);
    if let Some(sink) = state.sink.get() {
        sink.vsync(frame_time_nanos as u64);
    }
}

/// `ANativeWindow_setFrameRate` (API 30+), looked up at runtime so the library still loads on older Android.
type SetFrameRate = unsafe extern "C" fn(*mut ndk_sys::ANativeWindow, f32, i8) -> i32;

fn set_frame_rate_fn() -> Option<SetFrameRate> {
    static FN: OnceLock<Option<SetFrameRate>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: dlopen/dlsym with valid NUL-terminated names; libandroid.so is always loaded in app processes.
        unsafe {
            let lib = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
            if lib.is_null() {
                return None;
            }
            let sym = libc::dlsym(lib, c"ANativeWindow_setFrameRate".as_ptr());
            (!sym.is_null()).then(|| std::mem::transmute::<*mut c_void, SetFrameRate>(sym))
        }
    })
}

/// Asks the compositor to run the display at `fps` while the map animates (0 = no preference). No-op before API 30.
pub fn set_frame_rate(window: &ndk::native_window::NativeWindow, fps: f32) {
    if let Some(set) = set_frame_rate_fn() {
        const COMPATIBILITY_DEFAULT: i8 = 0;
        // SAFETY: `window` is a live ANativeWindow reference held by the caller.
        let result = unsafe { set(window.ptr().as_ptr(), fps, COMPATIBILITY_DEFAULT) };
        if result != 0 {
            log::debug!("ANativeWindow_setFrameRate({fps}) returned {result}");
        }
    }
}
