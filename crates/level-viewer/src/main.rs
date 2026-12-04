//! Level Viewer: a desktop window for developing the engine.
//!
//! The map window is drawn by the engine: live OpenFreeMap tiles in Level Light, through the same runtime, tile
//! loader and renderer the phones use. A second window, the inspector, shows what the engine reports and moves the
//! camera.
//!
//! Input: drag to pan, the wheel or a trackpad to zoom (around the cursor), right-drag to rotate, `[` and `]` to
//! rotate by 15°, Page Up and Page Down to tilt, `N` to face north, `T` to switch between the style's base palette
//! and its `dark` theme. Touch screens pan, pinch and rotate as on a phone.
//!
//! `level-viewer [--style FILE] [lng lat zoom]`: `--style` shows a Level Style file instead of Level Light and reloads
//! it whenever it's saved (errors show in the inspector; the map keeps the last good style). `lng lat zoom` starts
//! somewhere else than Portland.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use level::fetch::HttpFetcher;
use level::{
    BackendChoice, Camera, DVec2, Engine, EngineConfig, Event, GesturePhase, LngLat, Map, MapStyle, PlatformGesture,
    Pointer, SurfaceSource, TouchEvent, TouchKind,
};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

/// The mouse's pointer id; touch ids are folded below it.
const MOUSE_POINTER: u32 = u32::MAX;
/// Zoom levels per wheel notch.
const WHEEL_NOTCH_ZOOM: f64 = 0.5;
/// Logical px of trackpad scrolling per zoom level.
const TRACKPAD_PX_PER_ZOOM: f64 = 200.0;
/// Degrees of rotation per logical px of right-drag.
const RIGHT_DRAG_DEG_PER_PX: f64 = 0.5;
/// How often the inspector checks for a moved camera.
const INSPECTOR_REFRESH: Duration = Duration::from_millis(100);

const PLACES: [(&str, f64, f64, f64); 5] = [
    ("Portland", -122.68, 45.52, 13.0),
    ("Paris", 2.3470, 48.8589, 13.0),
    ("Tokyo", 139.7671, 35.6812, 12.0),
    ("New York", -73.9855, 40.7580, 13.0),
    ("World", 0.0, 20.0, 1.0),
];

/// Pointers down on the map (mouse and touch), fed to the engine as Android-style touch events.
#[derive(Default)]
struct Pointers {
    down: BTreeMap<u32, Pointer>,
}

impl Pointers {
    fn down(&mut self, map: &Map, id: u32, at: DVec2) {
        let kind = if self.down.is_empty() { TouchKind::Down } else { TouchKind::PointerDown };
        self.down.insert(id, Pointer::new(id, at.x, at.y));
        self.send(map, kind, id);
    }

    fn moved(&mut self, map: &Map, id: u32, at: DVec2) {
        if let Some(pointer) = self.down.get_mut(&id) {
            *pointer = Pointer::new(id, at.x, at.y);
            self.send(map, TouchKind::Move, id);
        }
    }

    /// A pointer lifted (or, with `cancel`, the whole gesture was taken away). The lifted pointer is still in the
    /// event, as on Android.
    fn up(&mut self, map: &Map, id: u32, at: DVec2, cancel: bool) {
        let Some(pointer) = self.down.get_mut(&id) else { return };
        *pointer = Pointer::new(id, at.x, at.y);
        let kind = if cancel {
            TouchKind::Cancel
        } else if self.down.len() == 1 {
            TouchKind::Up
        } else {
            TouchKind::PointerUp
        };
        self.send(map, kind, id);
        if cancel {
            self.down.clear();
        } else {
            self.down.remove(&id);
        }
    }

    fn send(&self, map: &Map, kind: TouchKind, id: u32) {
        let pointers: Vec<Pointer> = self.down.values().copied().collect();
        map.touch(&TouchEvent::new(kind, level::clock::now_ns(), id, &pointers));
    }
}

/// The theme `T` switches to.
const DARK_THEME: &str = "dark";

/// The map window: its surface belongs to the engine.
struct MapView {
    // Declared before the window: dropping the map releases the surface first.
    map: Map,
    window: Arc<Window>,
    pointers: Pointers,
    /// The cursor in logical px.
    cursor: DVec2,
    /// A right-drag rotation: where it started, horizontally.
    rotating_from: Option<f64>,
    /// Showing the style's `dark` theme.
    dark: bool,
}

impl MapView {
    fn new(event_loop: &ActiveEventLoop, engine: &Engine, camera: Camera, style: MapStyle) -> Self {
        let attributes = Window::default_attributes()
            .with_title(format!("Level {}", level::VERSION))
            .with_inner_size(winit::dpi::LogicalSize::new(1100.0, 760.0));
        let window = Arc::new(event_loop.create_window(attributes).expect("create the map window"));
        let map = engine.create_map(camera);
        map.set_style(style);
        let size = window.inner_size();
        let source = SurfaceSource::window(window.clone()).expect("the map window's handles");
        map.attach_surface(source, size.width, size.height, window.scale_factor() as f32);
        Self { map, window, pointers: Pointers::default(), cursor: DVec2::ZERO, rotating_from: None, dark: false }
    }

    fn theme(&self) -> Option<&'static str> {
        self.dark.then_some(DARK_THEME)
    }

    /// Shows `style` in the current theme.
    fn show_style(&self, style: MapStyle) {
        self.map.set_style(style);
        self.map.set_theme(self.theme(), false);
    }

    /// Switches between the base palette and the `dark` theme, cross-fading.
    fn toggle_theme(&mut self) {
        self.dark = !self.dark;
        self.map.set_theme(self.theme(), true);
    }

    fn logical(&self, position: winit::dpi::PhysicalPosition<f64>) -> DVec2 {
        let scale = self.window.scale_factor();
        DVec2::new(position.x / scale, position.y / scale)
    }

    fn center(&self) -> DVec2 {
        let size = self.window.inner_size();
        DVec2::new(f64::from(size.width), f64::from(size.height)) / (2.0 * self.window.scale_factor())
    }

    fn handle(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized(size) => {
                self.map.resize(size.width, size.height, self.window.scale_factor() as f32);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let size = self.window.inner_size();
                self.map.resize(size.width, size.height, *scale_factor as f32);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = self.logical(*position);
                self.pointers.moved(&self.map, MOUSE_POINTER, self.cursor);
                if let Some(from) = self.rotating_from {
                    self.rotate(GesturePhase::Changed, from);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointers.up(&self.map, MOUSE_POINTER, self.cursor, false);
                if let Some(from) = self.rotating_from.take() {
                    self.rotate(GesturePhase::Ended, from);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
                ElementState::Pressed => self.pointers.down(&self.map, MOUSE_POINTER, self.cursor),
                ElementState::Released => self.pointers.up(&self.map, MOUSE_POINTER, self.cursor, false),
            },
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } => match state {
                ElementState::Pressed => {
                    self.rotating_from = Some(self.cursor.x);
                    self.rotate(GesturePhase::Began, self.cursor.x);
                }
                ElementState::Released => {
                    if let Some(from) = self.rotating_from.take() {
                        self.rotate(GesturePhase::Ended, from);
                    }
                }
            },
            WindowEvent::MouseWheel { delta, .. } => {
                let (levels, animated) = match *delta {
                    MouseScrollDelta::LineDelta(_, lines) => (f64::from(lines) * WHEEL_NOTCH_ZOOM, true),
                    MouseScrollDelta::PixelDelta(px) => {
                        (px.y / self.window.scale_factor() / TRACKPAD_PX_PER_ZOOM, false)
                    }
                };
                self.map.scroll_zoom(levels, self.cursor.x, self.cursor.y, animated);
            }
            WindowEvent::Touch(touch) => {
                // winit touch ids are u64; fold them below the mouse's id.
                let id = (touch.id % u64::from(MOUSE_POINTER)) as u32;
                let at = self.logical(touch.location);
                match touch.phase {
                    TouchPhase::Started => self.pointers.down(&self.map, id, at),
                    TouchPhase::Moved => self.pointers.moved(&self.map, id, at),
                    TouchPhase::Ended => self.pointers.up(&self.map, id, at, false),
                    TouchPhase::Cancelled => self.pointers.up(&self.map, id, at, true),
                }
            }
            WindowEvent::KeyboardInput {
                event: KeyEvent { logical_key, state: ElementState::Pressed, .. }, ..
            } => {
                self.key(logical_key);
            }
            _ => {}
        }
    }

    /// Right-drag rotation, as a platform rotation gesture around the centre.
    fn rotate(&self, phase: GesturePhase, from: f64) {
        let rotation = ((self.cursor.x - from) * RIGHT_DRAG_DEG_PER_PX).to_radians();
        let gesture = PlatformGesture::Rotate { phase, location: self.center(), rotation, velocity: 0.0 };
        self.map.platform_gesture(gesture, level::clock::now_ns());
    }

    fn key(&mut self, key: &Key) {
        if matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("t")) {
            self.toggle_theme();
            return;
        }
        let camera = self.map.camera();
        let camera = match key {
            Key::Character(c) if c.as_str() == "[" => camera.with_bearing(camera.bearing - 15.0),
            Key::Character(c) if c.as_str() == "]" => camera.with_bearing(camera.bearing + 15.0),
            Key::Character(c) if c.eq_ignore_ascii_case("n") => camera.with_bearing(0.0).with_pitch(0.0),
            Key::Named(NamedKey::PageUp) => camera.with_pitch(camera.pitch + 10.0),
            Key::Named(NamedKey::PageDown) => camera.with_pitch(camera.pitch - 10.0),
            _ => return,
        };
        self.map.jump_to(camera);
    }
}

/// What the engine has reported.
struct Status {
    started: Instant,
    gpu: Option<String>,
    failure: Option<String>,
    first_frame: Option<Duration>,
    /// The style file's problems, when its last save couldn't be shown.
    style_error: Option<String>,
}

/// A style file shown by the viewer, reloaded when it's saved.
struct StyleFile {
    path: PathBuf,
    /// Whether it has been read, and its modification time then.
    read: bool,
    modified: Option<SystemTime>,
}

impl StyleFile {
    fn new(path: PathBuf) -> Self {
        Self { path, read: false, modified: None }
    }

    /// Reads the file if it was saved (or deleted) since it was last read, and on the first call: its style, or what's
    /// wrong with it. `None` when it hasn't changed.
    fn poll(&mut self) -> Option<Result<MapStyle, String>> {
        let modified = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if self.read && modified == self.modified {
            return None;
        }
        self.read = true;
        self.modified = modified;
        Some(load_style(&self.path))
    }
}

/// Reads and parses a style file, logging its warnings.
fn load_style(path: &Path) -> Result<MapStyle, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let style = MapStyle::from_jsonc(&text).map_err(|e| e.to_string())?;
    for warning in style.warnings() {
        log::warn!("{warning}");
    }
    Ok(style)
}

/// The inspector window: egui on its own wgpu device.
struct Inspector {
    window: Arc<Window>,
    gpu: Gpu,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    shown: Option<Camera>,
}

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
}

impl Gpu {
    fn new(window: Arc<Window>) -> Self {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance.create_surface(window.clone()).expect("create surface");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            // The engine's GPU. (Low power picks the iGPU, and Intel's Vulkan driver crashes creating it on hybrid
            // laptops.)
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .expect("no GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("level-viewer inspector"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .expect("request device");
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        surface.configure(&device, &config);
        Self { surface, device, queue, config }
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }
}

impl Inspector {
    fn new(event_loop: &ActiveEventLoop) -> Self {
        let attributes = Window::default_attributes()
            .with_title("Level Inspector")
            .with_inner_size(winit::dpi::LogicalSize::new(300.0, 460.0));
        let window = Arc::new(event_loop.create_window(attributes).expect("create the inspector window"));
        let gpu = Gpu::new(window.clone());
        let egui_ctx = egui::Context::default();
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        let egui_renderer = egui_wgpu::Renderer::new(&gpu.device, gpu.config.format, Default::default());
        Self { window, gpu, egui_ctx, egui_state, egui_renderer, shown: None }
    }

    fn redraw(&mut self, status: &Status, map_view: &mut MapView, style: Option<&Path>) {
        let map = &map_view.map;
        let frame = match self.gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                let size = self.window.inner_size();
                self.gpu.resize(size.width, size.height);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let camera = map.camera();
        self.shown = Some(camera);

        let input = self.egui_state.take_egui_input(&self.window);
        let mut toggle_theme = false;
        let mut output = self.egui_ctx.run_ui(input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                ui.heading(format!("Level {}", level::VERSION));
                match (&status.failure, &status.gpu) {
                    (Some(failure), _) => ui.colored_label(egui::Color32::RED, failure),
                    (None, Some(gpu)) => ui.label(gpu),
                    (None, None) => ui.label("Starting the GPU…"),
                };
                match status.first_frame {
                    Some(t) => ui.label(format!("First complete frame after {} ms", t.as_millis())),
                    None => ui.label("Loading…"),
                };
                ui.separator();
                ui.monospace(format!("lng     {:>11.5}", camera.center.lng));
                ui.monospace(format!("lat     {:>11.5}", camera.center.lat));
                ui.monospace(format!("zoom    {:>11.3}", camera.zoom));
                ui.monospace(format!("bearing {:>11.1}", camera.bearing));
                ui.monospace(format!("pitch   {:>11.1}", camera.pitch));
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    for (name, lng, lat, zoom) in PLACES {
                        if ui.button(name).clicked() {
                            map.jump_to(Camera::new(LngLat::new(lng, lat), zoom));
                        }
                    }
                });
                ui.separator();
                match style {
                    Some(path) => ui.label(format!("Style: {} (reloads on save)", path.display())),
                    None => ui.label("Style: Level Light"),
                };
                if let Some(error) = &status.style_error {
                    ui.colored_label(egui::Color32::RED, "Not shown (the map keeps the last good style):");
                    egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| ui.monospace(error));
                }
                let theme = if map_view.dark { "Theme: dark" } else { "Theme: base palette" };
                if ui.button(theme).on_hover_text("T").clicked() {
                    toggle_theme = true;
                }
                ui.separator();
                ui.label("Drag: pan · wheel: zoom · right-drag: rotate");
                ui.label("[ ]: rotate 15° · PgUp/PgDn: tilt · N: north · T: theme");
            });
        });
        if toggle_theme {
            map_view.toggle_theme();
        }
        self.egui_state.handle_platform_output(&self.window, output.platform_output);
        let pixels_per_point = output.pixels_per_point;
        let jobs = self.egui_ctx.tessellate(output.shapes, pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.gpu.config.width, self.gpu.config.height],
            pixels_per_point,
        };
        // egui asserts that every texture delta gets applied, so drain them instead of iterating.
        let mut textures = std::mem::take(&mut output.textures_delta);
        for (id, deltas) in textures.set.drain() {
            for delta in &deltas {
                self.egui_renderer.update_texture(&self.gpu.device, &self.gpu.queue, id, delta);
            }
        }

        let mut encoder = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let extra = self.egui_renderer.update_buffers(&self.gpu.device, &self.gpu.queue, &mut encoder, &jobs, &screen);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("inspector"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.egui_renderer.render(&mut pass.forget_lifetime(), &jobs, &screen);
        }
        self.gpu.queue.submit(extra.into_iter().chain([encoder.finish()]));
        self.window.pre_present_notify();
        self.gpu.queue.present(frame);
        for id in textures.free.drain() {
            self.egui_renderer.free_texture(&id);
        }
    }
}

/// Engine events are waiting.
#[derive(Debug)]
struct EngineWake;

struct App {
    proxy: EventLoopProxy<EngineWake>,
    start: Camera,
    style_file: Option<StyleFile>,
    // Declared before the engine: maps are dropped first.
    map: Option<MapView>,
    inspector: Option<Inspector>,
    engine: Option<Engine>,
    status: Status,
}

impl App {
    fn engine(&mut self) -> &Engine {
        self.engine.get_or_insert_with(|| {
            let mut config = EngineConfig::new(Arc::new(HttpFetcher::new(8)));
            config.cache_dir = Some(cache_dir());
            // Vulkan, like Android, so the viewer shows what the phone path draws (Metal on macOS).
            config.gpu.backend =
                if cfg!(target_vendor = "apple") { BackendChoice::Metal } else { BackendChoice::Vulkan };
            let proxy = self.proxy.clone();
            config.waker = Some(Arc::new(move || {
                let _ = proxy.send_event(EngineWake);
            }));
            Engine::new(config)
        })
    }

    /// The style file's style (read now), or Level Light.
    fn initial_style(&mut self) -> MapStyle {
        let Some(file) = &mut self.style_file else { return MapStyle::light() };
        match file.poll().expect("the first poll reads the file") {
            Ok(style) => style,
            Err(message) => {
                log::error!("style not shown:\n{message}");
                self.status.style_error = Some(message);
                MapStyle::light()
            }
        }
    }

    /// Shows the style file again if it was saved since it was last read. A style with errors isn't shown.
    fn reload_style(&mut self) {
        let (Some(file), Some(view)) = (&mut self.style_file, &self.map) else { return };
        let Some(loaded) = file.poll() else { return };
        match loaded {
            Ok(style) => {
                log::info!("reloaded {}", file.path.display());
                view.show_style(style);
                self.status.style_error = None;
            }
            Err(message) => {
                log::error!("style not shown:\n{message}");
                self.status.style_error = Some(message);
            }
        }
        if let Some(inspector) = &self.inspector {
            inspector.window.request_redraw();
        }
    }
}

impl ApplicationHandler<EngineWake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.map.is_none() {
            self.inspector = Some(Inspector::new(event_loop));
            let start = self.start;
            let style = self.initial_style();
            let map = MapView::new(event_loop, self.engine(), start, style);
            self.map = Some(map);
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _wake: EngineWake) {
        let Some(engine) = &self.engine else { return };
        for event in engine.poll_events() {
            if !matches!(event, Event::CameraChanged { .. }) {
                log::info!("{event:?}");
            }
            match event {
                Event::GpuReady { backend, adapter, .. } => self.status.gpu = Some(format!("{adapter} ({backend})")),
                Event::Failed { message } => self.status.failure = Some(message),
                // Also after each new style: only the start-up one is timed.
                Event::FirstFrame(_) if self.status.first_frame.is_none() => {
                    let t = self.status.started.elapsed();
                    log::info!("first complete frame after {} ms", t.as_millis());
                    self.status.first_frame = Some(t);
                }
                Event::FirstFrame(_)
                | Event::FrameWanted(_)
                | Event::SourceError { .. }
                | Event::CameraChanged { .. }
                | Event::CameraIdle(_)
                | Event::Click(_)
                | Event::LongPress(_)
                | Event::MarkerClick { .. }
                | Event::AttributionsChanged { .. }
                | Event::AccessibleFeatures { .. } => {}
            }
        }
        if let Some(inspector) = &self.inspector {
            inspector.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
            return;
        }
        if let Some(map) = self.map.as_mut().filter(|m| m.window.id() == id) {
            map.handle(&event);
            return;
        }
        let (Some(inspector), Some(map)) = (self.inspector.as_mut(), self.map.as_mut()) else { return };
        let response = inspector.egui_state.on_window_event(&inspector.window, &event);
        match event {
            WindowEvent::Resized(size) => inspector.gpu.resize(size.width, size.height),
            WindowEvent::RedrawRequested => {
                let style = self.style_file.as_ref().map(|f| f.path.as_path());
                inspector.redraw(&self.status, map, style);
            }
            _ => {}
        }
        if response.repaint {
            inspector.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.reload_style();
        if let (Some(inspector), Some(map)) = (&self.inspector, &self.map)
            && inspector.shown != Some(map.map.camera())
        {
            inspector.window.request_redraw();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + INSPECTOR_REFRESH));
    }
}

/// The per-user cache folder for the viewer's tiles.
fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("Level").join("viewer-cache")
}

/// The command line: `[--style FILE] [lng lat zoom]`.
struct Args {
    style: Option<PathBuf>,
    camera: Camera,
}

fn args() -> Args {
    let mut style = None;
    let mut numbers = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--style" {
            style = args.next().map(PathBuf::from);
        } else if let Some(number) = arg.to_str().and_then(|a| a.parse::<f64>().ok()) {
            numbers.push(number);
        } else {
            log::warn!("ignoring the argument {}", arg.to_string_lossy());
        }
    }
    let camera = match numbers[..] {
        [lng, lat, zoom] => Camera::new(LngLat::new(lng, lat), zoom),
        _ => {
            let (_, lng, lat, zoom) = PLACES[0];
            Camera::new(LngLat::new(lng, lat), zoom)
        }
    };
    Args { style, camera }
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"),
    )
    .init();
    let args = args();
    let event_loop = EventLoop::<EngineWake>::with_user_event().build().expect("event loop");
    let mut app = App {
        proxy: event_loop.create_proxy(),
        start: args.camera,
        style_file: args.style.map(StyleFile::new),
        map: None,
        inspector: None,
        engine: None,
        status: Status { started: Instant::now(), gpu: None, failure: None, first_frame: None, style_error: None },
    };
    event_loop.run_app(&mut app).expect("run");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A style with `layers` background layers.
    fn style(layers: usize) -> String {
        let layer = r##"{ "id": "L", "type": "background", "color": "#808080" }"##;
        let layers: Vec<String> = (0..layers).map(|i| layer.replace('L', &format!("bg{i}"))).collect();
        format!(r#"{{ "version": 1, "layers": [{}] }}"#, layers.join(", "))
    }

    /// Writes `text` to `path`, marking it saved `seconds` from now (so saves are told apart whatever the file system's
    /// timestamp resolution).
    fn save(path: &Path, text: &str, seconds: u64) {
        std::fs::write(path, text).expect("write");
        let file = std::fs::File::options().write(true).open(path).expect("open");
        file.set_modified(SystemTime::now() + Duration::from_secs(seconds)).expect("set the modification time");
    }

    fn layers(loaded: Option<Result<MapStyle, String>>) -> usize {
        loaded.expect("read").expect("valid").document().layers().len()
    }

    #[test]
    fn style_files_reload_when_saved() {
        let dir = std::env::temp_dir().join(format!("level-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp folder");
        let path = dir.join("style.jsonc");
        save(&path, &style(1), 0);

        let mut file = StyleFile::new(path.clone());
        assert_eq!(layers(file.poll()), 1, "the first poll reads the file");
        assert!(file.poll().is_none(), "unchanged");

        save(&path, &style(2), 2);
        assert_eq!(layers(file.poll()), 2, "saved: reloaded");
        assert!(file.poll().is_none());

        // A save with errors reports them once (the viewer keeps showing the last good style) ...
        save(&path, r#"{ "version": 1, "layers": [ { "id": "x", "type": "nonsense" } ] }"#, 4);
        let error = file.poll().expect("read").expect_err("invalid");
        assert!(error.contains("nonsense"), "{error}");
        assert!(file.poll().is_none(), "not re-reported until saved again");
        // ... and the fix shows.
        save(&path, &style(3), 6);
        assert_eq!(layers(file.poll()), 3);

        // A deleted file is reported, and shows again when it's back.
        std::fs::remove_file(&path).expect("delete");
        assert!(file.poll().expect("noticed").expect_err("gone").contains("can't read"));
        save(&path, &style(1), 8);
        assert_eq!(layers(file.poll()), 1);
        std::fs::remove_dir_all(&dir).expect("clean up");
    }
}
