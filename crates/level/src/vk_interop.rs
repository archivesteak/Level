//! Raw Vulkan next to wgpu's, on Android: hardware buffers imported as images, and sync fences imported and exported
//! as semaphores. Used by the compositor presenter and icon surfaces, on the GPU thread, with wgpu's device and queue.

use std::ffi::{c_int, c_void};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;

use ash::vk;
use level_render::GpuContext;
use wgpu::hal::api::Vulkan;

/// wgpu's Vulkan device and queue, with the extension functions interop needs.
pub(crate) struct Vk {
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub family: u32,
    ahb_fns: ash::android::external_memory_android_hardware_buffer::Device,
    semaphore_fns: ash::khr::external_semaphore_fd::Device,
    memory_types: vk::PhysicalDeviceMemoryProperties,
}

impl Vk {
    /// wgpu's device of `ctx`, which must have the interop extensions on (`compositor::VULKAN_EXTENSIONS`).
    pub(crate) fn new(ctx: &GpuContext) -> Result<Self, String> {
        // SAFETY: handles wgpu owns and keeps alive while `ctx` lives; users of this are dropped before it.
        unsafe {
            let hal_device = ctx.device.as_hal::<Vulkan>().ok_or("not a Vulkan device")?;
            let hal_queue = ctx.queue.as_hal::<Vulkan>().ok_or("not a Vulkan queue")?;
            let device = hal_device.raw_device().clone();
            let instance = hal_device.shared_instance().raw_instance();
            let memory_types = instance.get_physical_device_memory_properties(hal_device.raw_physical_device());
            Ok(Self {
                ahb_fns: ash::android::external_memory_android_hardware_buffer::Device::new(instance, &device),
                semaphore_fns: ash::khr::external_semaphore_fd::Device::new(instance, &device),
                family: hal_device.queue_family_index(),
                queue: hal_queue.as_raw(),
                device,
                memory_types,
            })
        }
    }

    /// An image on `ahb`'s memory, `width` × `height` RGBA8, for `usage`. On failure nothing is left behind.
    ///
    /// # Safety
    /// `ahb` must be a live hardware buffer of that size and format, kept alive while the image is.
    pub(crate) unsafe fn import(
        &self,
        ahb: NonNull<c_void>,
        width: u32,
        height: u32,
        usage: vk::ImageUsageFlags,
    ) -> Result<(vk::Image, vk::DeviceMemory), String> {
        let device = &self.device;
        // SAFETY: forwarded from the caller; what's made is destroyed on failure.
        unsafe {
            let mut format_props = vk::AndroidHardwareBufferFormatPropertiesANDROID::default();
            let mut props = vk::AndroidHardwareBufferPropertiesANDROID::default().push_next(&mut format_props);
            self.ahb_fns
                .get_android_hardware_buffer_properties(ahb.as_ptr().cast(), &mut props)
                .map_err(|e| format!("buffer properties: {e}"))?;
            let (size, type_bits) = (props.allocation_size, props.memory_type_bits);
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID);
            let image_info = vk::ImageCreateInfo::default()
                .push_next(&mut external)
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .extent(vk::Extent3D { width, height, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = device.create_image(&image_info, None).map_err(|e| format!("image: {e}"))?;
            let memory = (|| {
                let type_index = (0..self.memory_types.memory_type_count)
                    .find(|i| type_bits & (1 << i) != 0)
                    .ok_or("no memory type for the buffer")?;
                let mut import = vk::ImportAndroidHardwareBufferInfoANDROID::default().buffer(ahb.as_ptr().cast());
                let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
                let alloc = vk::MemoryAllocateInfo::default()
                    .push_next(&mut import)
                    .push_next(&mut dedicated)
                    .allocation_size(size)
                    .memory_type_index(type_index);
                let memory = device.allocate_memory(&alloc, None).map_err(|e| format!("memory import: {e}"))?;
                if let Err(e) = device.bind_image_memory(image, memory, 0) {
                    device.free_memory(memory, None);
                    return Err(format!("bind: {e}"));
                }
                Ok(memory)
            })();
            match memory {
                Ok(memory) => Ok((image, memory)),
                Err(e) => {
                    device.destroy_image(image, None);
                    Err(e)
                }
            }
        }
    }

    /// A semaphore whose payload can be exported as a sync fence (`export_fence`).
    pub(crate) fn exportable_semaphore(&self) -> Result<vk::Semaphore, String> {
        let mut export =
            vk::ExportSemaphoreCreateInfo::default().handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: a valid create info.
        unsafe { self.device.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut export), None) }
            .map_err(|e| format!("semaphore: {e}"))
    }

    /// A plain semaphore, for waits on imported fences (`import_fence`).
    pub(crate) fn semaphore(&self) -> Result<vk::Semaphore, String> {
        // SAFETY: a valid create info.
        unsafe { self.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
            .map_err(|e| format!("semaphore: {e}"))
    }

    /// Makes `semaphore` wait for `fence` (temporarily: until the next wait on it executes). Returns `false` if the
    /// fence couldn't be imported, after waiting for it on the CPU instead (rare, and it has usually signalled).
    ///
    /// # Safety
    /// `semaphore` must be live, unsignalled and not waited on by pending work.
    pub(crate) unsafe fn import_fence(&self, semaphore: vk::Semaphore, fence: OwnedFd) -> bool {
        let import = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(semaphore)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .fd(fence.as_raw_fd());
        // SAFETY: forwarded from the caller.
        match unsafe { self.semaphore_fns.import_semaphore_fd(&import) } {
            Ok(()) => {
                // Vulkan owns the fd now.
                let _ = fence.into_raw_fd();
                true
            }
            Err(e) => {
                log::warn!("fence import: {e}; waiting on the CPU");
                wait_fence(&fence);
                false
            }
        }
    }

    /// The payload of `semaphore`, which a submission signals, as a sync fence fd the caller owns (-1: it has
    /// already signalled). The semaphore is unsignalled after.
    ///
    /// # Safety
    /// A submitted, not yet waited-on signal operation must be pending on `semaphore`.
    pub(crate) unsafe fn export_fence(&self, semaphore: vk::Semaphore) -> Result<c_int, String> {
        let export = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        // SAFETY: forwarded from the caller.
        unsafe { self.semaphore_fns.get_semaphore_fd(&export) }.map_err(|e| format!("fence export: {e}"))
    }
}

/// Blocks until `fence` signals.
pub(crate) fn wait_fence(fence: &OwnedFd) {
    let mut poll = libc::pollfd { fd: fence.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd. A wait a signal interrupts starts again.
    while unsafe { libc::poll(&mut poll, 1, -1) } < 0
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
}

/// A sync fence handed over as a raw fd (`-1`: none, already signalled).
pub(crate) fn fence(fd: i32) -> Option<OwnedFd> {
    // SAFETY: the caller hands over ownership of a fence fd, or -1.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}
