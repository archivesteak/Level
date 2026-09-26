//! NDK calls looked up at runtime (`dlopen`/`dlsym`), so the library loads on every Android version: what a device is
//! too old for is simply missing.

use std::ffi::{CStr, c_int, c_void};
use std::sync::OnceLock;

pub(crate) type AHardwareBuffer = c_void;
pub(crate) type ANativeWindow = c_void;
pub(crate) type AImageReader = c_void;
pub(crate) type AImage = c_void;

/// `AHardwareBuffer_Desc`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct AHardwareBufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    pub stride: u32,
    pub rfu0: u32,
    pub rfu1: u64,
}

// android/hardware_buffer.h, media/NdkImage.h.
pub(crate) const AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM: u32 = 1;
pub(crate) const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
pub(crate) const AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER: u64 = 1 << 9;
pub(crate) const AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY: u64 = 1 << 11;
pub(crate) const AIMAGE_FORMAT_RGBA_8888: i32 = 1;
pub(crate) const AMEDIA_OK: i32 = 0;
pub(crate) const AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE: i32 = -30001;

/// `AImageReader_ImageListener`.
#[repr(C)]
pub(crate) struct AImageReaderImageListener {
    pub context: *mut c_void,
    pub on_image_available: Option<unsafe extern "C" fn(context: *mut c_void, reader: *mut AImageReader)>,
}

/// The function `name` of the library `lib`, as an `F`, or `None` if it has none.
///
/// # Safety
/// `lib` must be a `dlopen` handle, and `F` the function pointer type of the symbol.
pub(crate) unsafe fn load<F: Copy>(lib: *mut c_void, name: &CStr) -> Option<F> {
    // SAFETY: forwarded from the caller.
    let symbol = unsafe { libc::dlsym(lib, name.as_ptr()) };
    // SAFETY: `F` is the symbol's function pointer type, the same size as a pointer.
    (!symbol.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&symbol) })
}

/// `libandroid.so`, which every app process has loaded.
pub(crate) fn libandroid() -> Option<*mut c_void> {
    // SAFETY: dlopen with a NUL-terminated name.
    let lib = unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };
    (!lib.is_null()).then_some(lib)
}

/// Hardware buffers and native windows (Android 8+).
pub(crate) struct Buffers {
    pub allocate: unsafe extern "C" fn(*const AHardwareBufferDesc, *mut *mut AHardwareBuffer) -> c_int,
    pub acquire: unsafe extern "C" fn(*mut AHardwareBuffer),
    pub release: unsafe extern "C" fn(*mut AHardwareBuffer),
    pub describe: unsafe extern "C" fn(*const AHardwareBuffer, *mut AHardwareBufferDesc),
    pub window_acquire: unsafe extern "C" fn(*mut ANativeWindow),
    pub window_release: unsafe extern "C" fn(*mut ANativeWindow),
    /// A Java `Surface` for a native window: `(JNIEnv*, ANativeWindow*) -> jobject`.
    pub window_to_surface: unsafe extern "C" fn(*mut c_void, *mut ANativeWindow) -> *mut c_void,
}

impl Buffers {
    pub(crate) fn get() -> Option<&'static Buffers> {
        static BUFFERS: OnceLock<Option<Buffers>> = OnceLock::new();
        BUFFERS
            .get_or_init(|| {
                let lib = libandroid()?;
                // SAFETY: each symbol is loaded as the signature the NDK headers give it.
                unsafe {
                    Some(Buffers {
                        allocate: load(lib, c"AHardwareBuffer_allocate")?,
                        acquire: load(lib, c"AHardwareBuffer_acquire")?,
                        release: load(lib, c"AHardwareBuffer_release")?,
                        describe: load(lib, c"AHardwareBuffer_describe")?,
                        window_acquire: load(lib, c"ANativeWindow_acquire")?,
                        window_release: load(lib, c"ANativeWindow_release")?,
                        window_to_surface: load(lib, c"ANativeWindow_toSurface")?,
                    })
                }
            })
            .as_ref()
    }
}

/// Image readers (`libmediandk.so`, Android 8+): a window whose frames the reader's owner gets as hardware buffers.
pub(crate) struct ImageReaders {
    pub new_with_usage: unsafe extern "C" fn(i32, i32, i32, u64, i32, *mut *mut AImageReader) -> i32,
    pub delete: unsafe extern "C" fn(*mut AImageReader),
    pub window: unsafe extern "C" fn(*mut AImageReader, *mut *mut ANativeWindow) -> i32,
    pub set_listener: unsafe extern "C" fn(*mut AImageReader, *mut AImageReaderImageListener) -> i32,
    /// `AImageReader_acquireNextImageAsync`. (Not `acquireLatestImageAsync`: when it skips frames, the fence fd it
    /// returns is also the skipped frame's release fence, owned by the reader, so closing it closes the reader's.)
    pub acquire_next_async: unsafe extern "C" fn(*mut AImageReader, *mut *mut AImage, *mut c_int) -> i32,
    pub image_delete_async: unsafe extern "C" fn(*mut AImage, c_int),
    pub image_buffer: unsafe extern "C" fn(*const AImage, *mut *mut AHardwareBuffer) -> i32,
}

impl ImageReaders {
    pub(crate) fn get() -> Option<&'static ImageReaders> {
        static READERS: OnceLock<Option<ImageReaders>> = OnceLock::new();
        READERS
            .get_or_init(|| {
                // SAFETY: dlopen with a NUL-terminated name; libmediandk is a public NDK library. It stays loaded.
                let lib = unsafe { libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW) };
                if lib.is_null() {
                    return None;
                }
                // SAFETY: each symbol is loaded as the signature the NDK headers give it.
                unsafe {
                    Some(ImageReaders {
                        new_with_usage: load(lib, c"AImageReader_newWithUsage")?,
                        delete: load(lib, c"AImageReader_delete")?,
                        window: load(lib, c"AImageReader_getWindow")?,
                        set_listener: load(lib, c"AImageReader_setImageListener")?,
                        acquire_next_async: load(lib, c"AImageReader_acquireNextImageAsync")?,
                        image_delete_async: load(lib, c"AImage_deleteAsync")?,
                        image_buffer: load(lib, c"AImage_getHardwareBuffer")?,
                    })
                }
            })
            .as_ref()
    }
}
