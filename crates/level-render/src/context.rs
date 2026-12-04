//! Creating the GPU instance, adapter and device, and describing what the device can do.

use std::ffi::CStr;
use std::fmt;
use std::path::PathBuf;

use crate::pipeline_cache::{PipelineCache, PipelineCacheSave};

/// Which graphics API the engine asks wgpu for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendChoice {
    /// The platform default: Metal on Apple, DX12 then Vulkan on Windows, Vulkan then GLES elsewhere.
    Auto,
    /// Vulkan only. Android uses this when the device passes the Vulkan policy (docs/PLAN.md §4.9).
    Vulkan,
    /// OpenGL ES 3.0 only. Android's fallback for old or blocklisted drivers.
    Gles,
    /// Metal only (Apple platforms).
    Metal,
    /// DirectX 12 only (Windows).
    Dx12,
}

impl BackendChoice {
    fn backends(self) -> wgpu::Backends {
        match self {
            BackendChoice::Auto => wgpu::Backends::PRIMARY | wgpu::Backends::GL,
            BackendChoice::Vulkan => wgpu::Backends::VULKAN,
            BackendChoice::Gles => wgpu::Backends::GL,
            BackendChoice::Metal => wgpu::Backends::METAL,
            BackendChoice::Dx12 => wgpu::Backends::DX12,
        }
    }
}

/// Whether draws may pass their tile as `first_instance` (see [`TileIndex`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FirstInstance {
    /// Use `first_instance` where the device honours it, and emulate it elsewhere.
    #[default]
    Auto,
    /// Emulate it even where it works ([`TileIndex::Immediate`], or [`TileIndex::UniformOffset`] without
    /// immediates): tests exercise the path of devices without base instances this way.
    Emulate,
    /// Emulate it with [`TileIndex::UniformOffset`] even where better ways work, to test that last resort.
    EmulateWithUniformOffsets,
}

/// How a draw tells the shader which frame tile it draws: the tile's index is `base + instance_index`.
///
/// Instanced draws with a `first_instance` are the cheapest (no state change per draw), but not every device honours
/// one: Metal on Apple GPUs before Apple3 (and the iOS simulator) ignores it, and GLES 3.0 has no base instance at
/// all. Those devices lack [`wgpu::DownlevelFlags::BASE_VERTEX`], which covers base vertex and first instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileIndex {
    /// `first_instance` is the tile and `base` is 0: bare draws.
    FirstInstance,
    /// `base` is an immediate ([`wgpu::Features::IMMEDIATES`]) set before each draw, with `first_instance` 0.
    Immediate,
    /// `base` is read from a uniform buffer at a dynamic offset set before each draw, with `first_instance` 0.
    UniformOffset,
}

/// Options for [`GpuContext::new`].
#[derive(Clone, Debug)]
pub struct GpuOptions {
    /// Which graphics API to use.
    pub backend: BackendChoice,
    /// Use a software adapter (WARP on Windows). Render tests use this so results don't depend on the GPU.
    pub force_software: bool,
    /// Allow 4× MSAA where it's cheap (Vulkan and Metal). GLES never uses MSAA: its resolve costs a full-screen blit.
    pub allow_msaa: bool,
    /// Whether to rely on `first_instance` where it works ([`FirstInstance::Auto`]) or emulate it (tests).
    pub first_instance: FirstInstance,
    /// Vulkan device extensions to enable too, all or none: when the device supports every one, they're enabled and
    /// [`GpuContext::extra_extensions`] is set. Android's compositor presentation asks for its buffer and fence
    /// extensions this way. Ignored on other backends.
    pub vulkan_extensions: &'static [&'static CStr],
    /// A folder to keep the driver's compiled pipelines in between runs, where the backend can (Vulkan): from the
    /// second launch on, pipelines then build in a fraction of the time. See [`GpuContext::pipeline_cache_save`].
    pub pipeline_cache_dir: Option<PathBuf>,
}

impl Default for GpuOptions {
    fn default() -> Self {
        Self {
            backend: BackendChoice::Auto,
            force_software: false,
            allow_msaa: true,
            first_instance: FirstInstance::Auto,
            vulkan_extensions: &[],
            pipeline_cache_dir: None,
        }
    }
}

/// Why the GPU couldn't be set up.
#[derive(Debug)]
pub enum GpuError {
    /// No adapter matched the requested backend.
    NoAdapter(String),
    /// The adapter refused to create a device.
    Device(String),
    /// A surface couldn't be created or configured.
    Surface(String),
    /// The Vulkan driver is on Level's denylist ([`denylist`](crate::denylist)): which one.
    Denied(&'static str),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuError::NoAdapter(e) => write!(f, "no GPU adapter: {e}"),
            GpuError::Device(e) => write!(f, "GPU device creation failed: {e}"),
            GpuError::Surface(e) => write!(f, "surface error: {e}"),
            GpuError::Denied(driver) => write!(f, "Level doesn't use Vulkan on {driver}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// What the device can do, decided once when it's created.
#[derive(Clone, Debug)]
pub struct GpuCaps {
    /// The backend in use.
    pub backend: wgpu::Backend,
    /// MSAA sample count for map rendering: 4 on Vulkan and Metal, 1 on GLES or when unsupported.
    pub sample_count: u32,
    /// Whether transient (on-chip, memoryless) attachments are available for MSAA colour and depth.
    pub transient_attachments: bool,
    /// The largest 2D texture side the device supports.
    pub max_texture_side: u32,
    /// Required alignment for dynamic uniform buffer offsets.
    pub uniform_offset_alignment: u32,
    /// How draws pass their tile to the shader.
    pub tile_index: TileIndex,
}

/// The process-wide GPU: one instance, adapter, device and queue shared by every map and snapshot.
pub struct GpuContext {
    /// The wgpu instance (needed to create surfaces).
    pub instance: wgpu::Instance,
    /// The chosen adapter.
    pub adapter: wgpu::Adapter,
    /// The device.
    pub device: wgpu::Device,
    /// The queue.
    pub queue: wgpu::Queue,
    /// Adapter details, for logs and the debug overlay.
    pub info: wgpu::AdapterInfo,
    /// What the device can do.
    pub caps: GpuCaps,
    /// The Vulkan extensions of [`GpuOptions::vulkan_extensions`] are enabled.
    pub extra_extensions: bool,
    /// The driver's pipeline cache, kept in [`GpuOptions::pipeline_cache_dir`].
    pipeline_cache: Option<PipelineCache>,
}

impl fmt::Debug for GpuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuContext").field("info", &self.info).field("caps", &self.caps).finish()
    }
}

/// The colour format used for offscreen targets and as the preferred surface view format.
/// Non-sRGB, so blending happens in gamma space and colours match design tools (docs/PLAN.md §2).
pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The depth format for per-tile clipping (see [`map`](crate::map)). Fixed-point, so a clip value placed inside a
/// quantisation step compares exactly after the perspective divide; 16 bits is plenty and supported everywhere.
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;

/// Opens a Vulkan device with [`GpuOptions::vulkan_extensions`] enabled too, when there are some, the adapter is a
/// Vulkan one and it supports every one. `None` when that doesn't apply: open the device as usual.
#[cfg(all(feature = "vulkan", not(target_arch = "wasm32")))]
fn open_with_extensions(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
    options: &GpuOptions,
) -> Option<Result<(wgpu::Device, wgpu::Queue, bool), GpuError>> {
    use wgpu::hal::api::Vulkan;

    if options.vulkan_extensions.is_empty() {
        return None;
    }
    // SAFETY: only reads the adapter's properties and opens a device from it, as `request_device` does.
    let opened = unsafe {
        let hal = adapter.as_hal::<Vulkan>()?;
        let supported = hal.physical_device_capabilities();
        let missing: Vec<&CStr> =
            options.vulkan_extensions.iter().copied().filter(|e| !supported.supports_extension(e)).collect();
        if !missing.is_empty() {
            log::info!("Vulkan: no {missing:?}; compositor presentation is off");
            return None;
        }
        let wanted = options.vulkan_extensions;
        let add = Box::new(move |args: wgpu::hal::vulkan::CreateDeviceCallbackArgs<'_, '_, '_>| {
            for extension in wanted {
                if !args.extensions.contains(extension) {
                    args.extensions.push(extension);
                }
            }
        });
        hal.open_with_callback(
            descriptor.required_features,
            &descriptor.required_limits,
            &descriptor.memory_hints,
            Some(add),
        )
    };
    let opened = match opened {
        Ok(opened) => opened,
        Err(e) => return Some(Err(GpuError::Device(e.to_string()))),
    };
    // SAFETY: `opened` was opened from this adapter with the descriptor's features and limits.
    let created = unsafe { adapter.create_device_from_hal::<Vulkan>(opened, descriptor) };
    Some(created.map(|(device, queue)| (device, queue, true)).map_err(|e| GpuError::Device(e.to_string())))
}

/// Why Level won't use this Vulkan adapter, when its driver is on the denylist.
#[cfg(all(feature = "vulkan", not(target_arch = "wasm32")))]
fn vulkan_denied(adapter: &wgpu::Adapter) -> Option<&'static str> {
    use wgpu::hal::api::Vulkan;

    // SAFETY: only reads the adapter's properties.
    let hal = unsafe { adapter.as_hal::<Vulkan>() }?;
    let properties = hal.physical_device_capabilities().properties();
    let name = properties.device_name_as_c_str().ok()?.to_string_lossy();
    crate::denylist::denied(&crate::denylist::VulkanDriver {
        vendor: properties.vendor_id,
        device: properties.device_id,
        name: &name,
        driver_version: properties.driver_version,
        api_version: properties.api_version,
    })
}

#[cfg(not(all(feature = "vulkan", not(target_arch = "wasm32"))))]
fn vulkan_denied(_adapter: &wgpu::Adapter) -> Option<&'static str> {
    None
}

#[cfg(not(all(feature = "vulkan", not(target_arch = "wasm32"))))]
fn open_with_extensions(
    _adapter: &wgpu::Adapter,
    _descriptor: &wgpu::DeviceDescriptor<'_>,
    _options: &GpuOptions,
) -> Option<Result<(wgpu::Device, wgpu::Queue, bool), GpuError>> {
    None
}

impl GpuContext {
    /// Creates the instance, adapter, device and queue. Blocks while the driver initialises (tens to hundreds of ms),
    /// so call it off the UI thread.
    pub fn new(options: &GpuOptions) -> Result<Self, GpuError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = options.backend.backends();
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: options.force_software,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        Self::from_adapter(instance, adapter, options)
    }

    fn from_adapter(instance: wgpu::Instance, adapter: wgpu::Adapter, options: &GpuOptions) -> Result<Self, GpuError> {
        let info = adapter.get_info();
        if info.backend == wgpu::Backend::Vulkan
            && let Some(driver) = vulkan_denied(&adapter)
        {
            return Err(GpuError::Denied(driver));
        }
        let adapter_limits = adapter.limits();
        let base = if info.backend == wgpu::Backend::Gl {
            wgpu::Limits::downlevel_webgl2_defaults()
        } else {
            wgpu::Limits::downlevel_defaults()
        };
        let mut limits = base.using_resolution(adapter_limits.clone()).using_alignment(adapter_limits.clone());
        let base_instance = adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::BASE_VERTEX);
        let immediates =
            adapter.features().contains(wgpu::Features::IMMEDIATES) && adapter_limits.max_immediate_size >= 4;
        let tile_index = match options.first_instance {
            FirstInstance::Auto if base_instance => TileIndex::FirstInstance,
            FirstInstance::Auto | FirstInstance::Emulate if immediates => TileIndex::Immediate,
            _ => TileIndex::UniformOffset,
        };
        let mut required_features = wgpu::Features::empty();
        if options.pipeline_cache_dir.is_some()
            && adapter.features().contains(wgpu::Features::PIPELINE_CACHE)
            && wgpu::util::pipeline_cache_key(&info).is_some()
        {
            required_features |= wgpu::Features::PIPELINE_CACHE;
        }
        if tile_index == TileIndex::Immediate {
            required_features |= wgpu::Features::IMMEDIATES;
            limits.max_immediate_size = 4;
        }
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("level"),
            required_features,
            required_limits: limits.clone(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        };
        let (device, queue, extra_extensions) = match open_with_extensions(&adapter, &descriptor, options) {
            Some(opened) => opened?,
            None => {
                let (device, queue) = pollster::block_on(adapter.request_device(&descriptor))
                    .map_err(|e| GpuError::Device(e.to_string()))?;
                (device, queue, false)
            }
        };

        let msaa_ok = options.allow_msaa
            && info.backend != wgpu::Backend::Gl
            && adapter
                .get_texture_format_features(COLOR_FORMAT)
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4)
            && adapter
                .get_texture_format_features(DEPTH_FORMAT)
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
        let caps = GpuCaps {
            backend: info.backend,
            sample_count: if msaa_ok { 4 } else { 1 },
            transient_attachments: matches!(info.backend, wgpu::Backend::Vulkan | wgpu::Backend::Metal),
            max_texture_side: limits.max_texture_dimension_2d,
            uniform_offset_alignment: limits.min_uniform_buffer_offset_alignment,
            tile_index,
        };
        log::info!(
            "GPU: {} ({:?}, {:?}), MSAA {}x, transient attachments: {}, tile index: {:?}",
            info.name,
            info.backend,
            info.device_type,
            caps.sample_count,
            caps.transient_attachments,
            caps.tile_index
        );
        let pipeline_cache =
            options.pipeline_cache_dir.as_deref().and_then(|dir| PipelineCache::open(&device, &info, dir));
        Ok(Self { instance, adapter, device, queue, info, caps, extra_extensions, pipeline_cache })
    }

    /// The pipeline cache every pipeline is created through: `None` without [`GpuOptions::pipeline_cache_dir`] or
    /// on backends without one.
    pub fn pipeline_cache(&self) -> Option<&wgpu::PipelineCache> {
        self.pipeline_cache.as_ref().map(|c| &c.cache)
    }

    /// What to write to keep the pipelines built so far for the next run, when that's changed since it was read or
    /// last saved: call after creating pipelines, then [`PipelineCacheSave::write`] it (it does file IO, so off any
    /// thread that draws).
    pub fn pipeline_cache_save(&self) -> Option<PipelineCacheSave> {
        self.pipeline_cache.as_ref()?.pending_save()
    }

    /// Usage flags for attachments that are never read back (MSAA colour, depth):
    /// transient where the backend supports it, so tile-based GPUs keep them on-chip.
    pub fn scratch_attachment_usage(&self) -> wgpu::TextureUsages {
        if self.caps.transient_attachments {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        }
    }
}
