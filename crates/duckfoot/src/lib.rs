//! The winit shell shared by every bootstrap. `main.rs` (desktop) and the
//! `duckfoot-android` crate each build an event loop and a [`Platform`], then call [`run`].
//!
//! Lifecycle, which is what makes this work on Android: the window surface is the only
//! thing that dies on suspend. The wgpu device, the egui renderer and the [`PhotoApp`] —
//! the open photo, its stack, undo history, shelf and selection — all live for the whole
//! run. Android suspends the app on every app switch, on screen-off, and whenever the
//! system file picker opens, so rebuilding the app there would lose the user's work at
//! exactly the moment they chose a file.

#[cfg(not(target_os = "android"))]
mod geometry;
#[cfg(not(target_os = "android"))]
mod monitor;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use photo_app::platform::Platform;
use photo_app::{Gpu, PhotoApp};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

/// Wakes the event loop from another thread.
#[derive(Debug)]
pub enum UserEvent {
    /// egui wants a frame, now or after a delay.
    Repaint(Duration),
    /// Something outside egui changed (a picker answered, say); draw a frame.
    Wake,
    /// A screen reader asked for the interface, or to act on part of it.
    #[cfg(not(target_os = "android"))]
    AccessKit(egui_winit::accesskit_winit::Event),
}

#[cfg(not(target_os = "android"))]
impl From<egui_winit::accesskit_winit::Event> for UserEvent {
    fn from(event: egui_winit::accesskit_winit::Event) -> Self {
        UserEvent::AccessKit(event)
    }
}

/// What a bootstrap hands to [`run`].
pub struct Options {
    /// Shelved once the first window exists, the first opened.
    pub pending_open: Vec<PathBuf>,
    /// Builds the platform for the app. Called once per app, which is normally once per
    /// run (see [`Shell::resumed`] for the exception).
    pub platform: Box<dyn FnMut() -> Box<dyn Platform>>,
    /// Shows why starting failed, where the platform can (Android's own dialog, say). The
    /// desktop's message box and log file are used when this is `None`.
    pub fatal: Option<ShowFatal>,
}

/// Shows the text of a failed start.
pub type ShowFatal = Box<dyn Fn(&str)>;

/// Starting failed for want of a GPU (or a window): say so where the user will see it, a
/// dialog and a log file beside the settings, rather than just exiting (WP5.6).
fn fatal(detail: &str) {
    #[cfg(not(target_os = "android"))]
    {
        let text = fatal_text(detail);
        if let Some(dir) = photo_app::platform::desktop_settings_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("duckfoot.log"), format!("{text}\n"));
        }
        let _ = rfd::MessageDialog::new()
            .set_title("Duckfoot could not start")
            .set_description(&text)
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
    #[cfg(target_os = "android")]
    let _ = detail;
}

/// What a failed start says, on any platform.
pub fn fatal_text(detail: &str) -> String {
    format!(
        "Duckfoot needs a GPU with Vulkan, Metal or DirectX 12, and could not start one.\n\n\
         {detail}\n\nSee Troubleshooting in the README."
    )
}

/// Create the event loop type [`run`] expects.
pub fn event_loop() -> anyhow::Result<EventLoop<UserEvent>> {
    Ok(EventLoop::<UserEvent>::with_user_event().build()?)
}

/// Drive the app until the event loop exits.
pub fn run(event_loop: EventLoop<UserEvent>, options: Options) -> anyhow::Result<()> {
    // Redraw only when something asks for it. A photo editor at rest should use no GPU.
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut shell = Shell::new(event_loop.create_proxy(), options);
    event_loop.run_app(&mut shell)?;
    Ok(())
}

/// The GPU device and everything bound to it. Outlives any one window surface.
struct GpuState {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The swapchain format the renderer's pipelines were built for.
    format: wgpu::TextureFormat,
    renderer: RwLock<egui_wgpu::Renderer>,
}

impl GpuState {
    fn new(instance: &wgpu::Instance, surface: &wgpu::Surface<'_>) -> anyhow::Result<Self> {
        let request = |force_fallback_adapter| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(surface),
                force_fallback_adapter,
                ..Default::default()
            }))
        };
        // No GPU that can draw to the window: a software one (lavapipe, WARP), where the
        // system has one, is slow but beats not starting at all.
        let adapter = match request(false) {
            Ok(adapter) => adapter,
            Err(first) => {
                log::warn!("no hardware adapter ({first}); trying a software one");
                request(true).map_err(|_| first)?
            }
        };
        log::info!("adapter: {:?}", adapter.get_info());

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("duckfoot"),
                required_features: wgpu::Features::empty(),
                // Downlevel defaults, so the same engine runs on mobile-class GPUs unchanged.
                required_limits:
                    wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                ..Default::default()
            }))?;

        // wgpu panics on an error outside an error scope by default, taking the user's
        // unsaved work with it. Report instead, and keep running where that is possible.
        device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| {
            photo_app::gpu_errors::report(e.to_string());
        }));
        device.set_device_lost_callback(|reason, message| {
            photo_app::gpu_errors::report(format!("device lost ({reason:?}): {message}"));
        });

        let format = surface_format(surface, &adapter)?;
        let renderer = RwLock::new(new_renderer(&device, format));
        Ok(Self {
            adapter,
            device,
            queue,
            format,
            renderer,
        })
    }

    fn renderer_write(&self) -> std::sync::RwLockWriteGuard<'_, egui_wgpu::Renderer> {
        self.renderer
            .write()
            .expect("egui renderer lock poisoned by a panic in another thread")
    }

    fn free_textures<'a>(&self, ids: impl IntoIterator<Item = &'a egui::TextureId>) {
        let mut renderer = self.renderer_write();
        for id in ids {
            renderer.free_texture(id);
        }
    }

    fn gpu(&self) -> Gpu<'_> {
        Gpu {
            device: &self.device,
            queue: &self.queue,
            renderer: &self.renderer,
        }
    }
}

fn new_renderer(device: &wgpu::Device, format: wgpu::TextureFormat) -> egui_wgpu::Renderer {
    egui_wgpu::Renderer::new(device, format, egui_wgpu::RendererOptions::default())
}

/// egui writes gamma-encoded colour and wants a non-sRGB surface so the hardware does
/// not encode it a second time. The photo pipeline applies its own transfer function for
/// the same reason — see photo_engine::OUTPUT_FORMAT.
fn surface_format(
    surface: &wgpu::Surface<'_>,
    adapter: &wgpu::Adapter,
) -> anyhow::Result<wgpu::TextureFormat> {
    let caps = surface.get_capabilities(adapter);
    caps.formats
        .iter()
        .copied()
        .find(|f| !f.is_srgb())
        .or(caps.formats.first().copied())
        .ok_or_else(|| anyhow::anyhow!("this adapter cannot present to the window surface"))
}

/// Everything that only exists while there is a live window. On Android this is dropped
/// on suspend and rebuilt on resume; nothing else is.
struct WindowState {
    // Declared before `window` so it drops first; it borrows the window's handle.
    surface: wgpu::Surface<'static>,
    window: Arc<Window>,
    config: wgpu::SurfaceConfiguration,
    egui_winit: egui_winit::State,
    /// The title the window was last given; set again only when it changes.
    title: String,
}

impl WindowState {
    fn resize(&mut self, gpu: &GpuState, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&gpu.device, &self.config);
    }

    fn redraw(&mut self, gpu: &GpuState, egui_ctx: &egui::Context, app: &mut PhotoApp) {
        let input = self.egui_winit.take_egui_input(&self.window);

        let mut output = egui_ctx.run_ui(input, |ui| {
            app.update(ui, &gpu.gpu());
        });
        let title = app.window_title();
        if title != self.title {
            self.window.set_title(&title);
            self.title = title;
        }

        self.egui_winit
            .handle_platform_output(&self.window, output.platform_output);

        let pixels_per_point = egui_ctx.pixels_per_point();
        let primitives = egui_ctx.tessellate(output.shapes, pixels_per_point);

        // `TexturesDelta` panics (debug_assert) if it is dropped with entries still in
        // it, so it is taken out of `output` and emptied here rather than borrowed.
        // Uploads happen before the surface is acquired so that an early return below
        // cannot strand them — the font atlas arrives on the very first frame, and
        // losing it leaves egui drawing against a texture that was never uploaded.
        let mut textures_delta = std::mem::take(&mut output.textures_delta);
        {
            let mut renderer = gpu.renderer_write();
            // One id can carry several deltas in a single frame (a partial font atlas
            // update followed by a full one, for instance).
            for (id, deltas) in &textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(&gpu.device, &gpu.queue, *id, delta);
                }
            }
        }
        // Frees are deferred until after the submit: a texture released this frame may
        // still be referenced by this frame's primitives.
        let to_free = std::mem::take(&mut textures_delta.free);
        textures_delta.clear();

        use wgpu::CurrentSurfaceTexture as Acquired;
        let (frame, suboptimal) = match self.surface.get_current_texture() {
            Acquired::Success(f) => (f, false),
            // Suboptimal still presents; the surface is configured again once it has.
            Acquired::Suboptimal(f) => (f, true),
            Acquired::Outdated | Acquired::Lost => {
                self.surface.configure(&gpu.device, &self.config);
                gpu.free_textures(&to_free);
                // Without this the window can sit blank forever under ControlFlow::Wait,
                // because nothing else is guaranteed to ask for another frame.
                self.window.request_redraw();
                return;
            }
            // Minimised or behind another window: skip the frame, do no GPU work, and
            // do NOT ask for another — that would spin while the window is hidden.
            Acquired::Timeout | Acquired::Occluded => {
                gpu.free_textures(&to_free);
                return;
            }
            other => {
                log::error!("could not acquire a surface texture: {other:?}");
                gpu.free_textures(&to_free);
                return;
            }
        };
        let view = frame.texture.create_view(&Default::default());

        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("egui encoder"),
            });

        let desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point,
        };

        {
            let mut renderer = gpu.renderer_write();

            renderer.update_buffers(&gpu.device, &gpu.queue, &mut encoder, &primitives, &desc);

            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.043,
                                g: 0.043,
                                b: 0.047,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();

            renderer.render(&mut pass, &primitives, &desc);
            drop(pass);
        }

        gpu.queue.submit([encoder.finish()]);
        // Only after the submit: `free_texture` destroys the wgpu texture at once, and a
        // command buffer recorded against it but not yet submitted then fails validation
        // ("texture has been destroyed"). Removing every photo from the shelf frees every
        // thumbnail the same frame last drew.
        gpu.free_textures(&to_free);
        gpu.queue.present(frame);
        if suboptimal {
            self.surface.configure(&gpu.device, &self.config);
        }

        if output
            .viewport_output
            .get(&egui_ctx.viewport_id())
            .map(|v| v.repaint_delay.is_zero())
            .unwrap_or(false)
        {
            self.window.request_redraw();
        }
    }
}

/// egui's context, with the repaint callback that wakes the event loop.
fn new_egui_context(proxy: EventLoopProxy<UserEvent>) -> egui::Context {
    let egui_ctx = egui::Context::default();
    photo_app::theme::apply(&egui_ctx);
    // Under `ControlFlow::Wait` the loop sleeps until the OS has an event for it. A
    // decode or thumbnail finishing on a worker thread is not one: without this its
    // `request_repaint` is recorded and nothing wakes up, so the photo appears only
    // when the mouse next moves. Delayed repaints (tooltips, animations) likewise
    // need the loop told when to wake.
    egui_ctx.set_request_repaint_callback(move |info| {
        let _ = proxy.send_event(UserEvent::Repaint(info.delay));
    });
    egui_ctx
}

struct Shell {
    instance: wgpu::Instance,
    gpu: Option<GpuState>,
    window: Option<WindowState>,
    egui_ctx: egui::Context,
    app: Option<PhotoApp>,
    options: Options,
    proxy: EventLoopProxy<UserEvent>,
    /// The earliest delayed repaint egui has asked for, if any.
    repaint_at: Option<Instant>,
    /// The modifier keys held.
    modifiers: ModifiersState,
    /// The monitor the window is on, and the system's profile for it.
    #[cfg(not(target_os = "android"))]
    monitors: monitor::Watch,
    /// Where the window was when last closed or left, and where it opens.
    #[cfg(not(target_os = "android"))]
    geometry: Option<geometry::Geometry>,
}

impl Shell {
    fn new(proxy: EventLoopProxy<UserEvent>, options: Options) -> Self {
        Self {
            instance: wgpu::Instance::default(),
            gpu: None,
            window: None,
            egui_ctx: new_egui_context(proxy.clone()),
            app: None,
            options,
            proxy,
            repaint_at: None,
            modifiers: ModifiersState::empty(),
            #[cfg(not(target_os = "android"))]
            monitors: monitor::Watch::default(),
            #[cfg(not(target_os = "android"))]
            geometry: photo_app::platform::desktop_settings_dir()
                .and_then(|dir| geometry::Geometry::load(&dir)),
        }
    }

    fn schedule_repaint(&mut self, event_loop: &ActiveEventLoop, delay: Duration) {
        if delay.is_zero() {
            self.request_redraw();
            return;
        }
        // egui uses Duration::MAX for "never"; that does not fit in an Instant.
        let Some(when) = Instant::now().checked_add(delay) else {
            return;
        };
        if self.repaint_at.is_none_or(|t| when < t) {
            self.repaint_at = Some(when);
            event_loop.set_control_flow(ControlFlow::WaitUntil(when));
        }
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.window.request_redraw();
        }
    }

    /// Create the window and surface, and — on the first resume only — the device and
    /// the app.
    fn open_window(&mut self, event_loop: &ActiveEventLoop) -> anyhow::Result<()> {
        #[allow(unused_mut)]
        let mut attributes = Window::default_attributes()
            .with_title("Duckfoot")
            .with_inner_size(winit::dpi::LogicalSize::new(1440.0, 900.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(900.0, 600.0))
            // Shown once AccessKit is attached, which must happen before.
            .with_visible(false);
        #[cfg(not(target_os = "android"))]
        if let Some(saved) = self.geometry {
            let monitors: Vec<geometry::Monitor> = event_loop
                .available_monitors()
                .map(|m| {
                    let (p, s) = (m.position(), m.size());
                    ((p.x, p.y), (s.width, s.height))
                })
                .collect();
            attributes = saved.apply(attributes, &monitors);
        }
        // The desktop file's name, so a Linux desktop pairs the window with its icon.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        {
            use winit::platform::{
                wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11,
            };
            attributes = WindowAttributesExtWayland::with_name(attributes, "duckfoot", "duckfoot");
            attributes = WindowAttributesExtX11::with_name(attributes, "duckfoot", "duckfoot");
        }
        let window = Arc::new(event_loop.create_window(attributes)?);
        let surface = self.instance.create_surface(window.clone())?;

        if self
            .gpu
            .as_ref()
            .is_some_and(|gpu| !gpu.adapter.is_surface_supported(&surface))
        {
            log::warn!("the new surface is not presentable by the old adapter; starting over");
            self.discard_device();
        }
        if self.gpu.is_none() {
            self.gpu = Some(GpuState::new(&self.instance, &surface)?);
        }
        let gpu = self.gpu.as_mut().expect("created above");

        let format = surface_format(&surface, &gpu.adapter)?;
        if format != gpu.format {
            // The renderer's pipelines are built for one format. Replacing the renderer
            // also forgets every texture egui uploaded to it, so the context goes with it
            // (a new one uploads its fonts again) and the app lets go of what it had
            // registered; its photo, edits and roll stay (L-21).
            log::warn!("surface format changed {:?} → {format:?}", gpu.format);
            gpu.renderer = RwLock::new(new_renderer(&gpu.device, format));
            gpu.format = format;
            self.egui_ctx = new_egui_context(self.proxy.clone());
            if let Some(app) = &mut self.app {
                app.renderer_replaced();
            }
        }

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| anyhow::anyhow!("this adapter cannot present to the window surface"))?;
        config.format = format;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        // One frame queued, not two: a drag or a step is on screen a refresh sooner. The
        // frame is short (the demosaic runs in slices), so it still makes every vsync.
        config.desired_maximum_frame_latency = 1;
        surface.configure(&gpu.device, &config);

        #[allow(unused_mut)]
        let mut egui_winit = egui_winit::State::new(
            self.egui_ctx.clone(),
            self.egui_ctx.viewport_id(),
            &window,
            Some(window.scale_factor() as f32),
            None,
            // Left as `None`, egui assumes 2048 and panics on any larger texture (a
            // full-size embedded RAW preview, say), whatever the GPU can actually hold.
            Some(gpu.device.limits().max_texture_dimension_2d as usize),
        );
        // Screen readers see egui's widget tree through AccessKit. egui builds the tree
        // only once one asks (InitialTreeRequested), so it costs nothing otherwise.
        #[cfg(not(target_os = "android"))]
        egui_winit.init_accesskit(event_loop, &window, self.proxy.clone());
        window.set_visible(true);

        if self.app.is_none() {
            let mut app = PhotoApp::with_platform(&gpu.gpu(), (self.options.platform)());
            if gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu {
                app.set_status(
                    "No usable GPU was found: running on a software renderer, which is slow. \
                     See Troubleshooting in the README.",
                );
            }
            let paths = std::mem::take(&mut self.options.pending_open);
            app.open_from_outside(paths);
            self.app = Some(app);
        }

        window.request_redraw();
        #[cfg(not(target_os = "android"))]
        self.monitors.check(&window, &self.proxy);
        self.window = Some(WindowState {
            surface,
            window,
            config,
            egui_winit,
            title: String::new(),
        });
        Ok(())
    }

    /// Drop the device and everything built on it. The app's textures live on the device,
    /// so the app goes too; this is the fallback, not the normal path.
    fn discard_device(&mut self) {
        self.app = None;
        self.gpu = None;
        self.egui_ctx = new_egui_context(self.proxy.clone());
    }
}

impl ApplicationHandler<UserEvent> for Shell {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.repaint_at = None;
            event_loop.set_control_flow(ControlFlow::Wait);
            self.request_redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Repaint(delay) => self.schedule_repaint(event_loop, delay),
            UserEvent::Wake => self.request_redraw(),
            #[cfg(not(target_os = "android"))]
            UserEvent::AccessKit(event) => {
                use egui_winit::accesskit_winit::WindowEvent as A;
                match event.window_event {
                    A::InitialTreeRequested => self.egui_ctx.enable_accesskit(),
                    A::ActionRequested(request) => {
                        if let Some(w) = self.window.as_mut() {
                            w.egui_winit.on_accesskit_action_request(request);
                        }
                    }
                    A::AccessibilityDeactivated => self.egui_ctx.disable_accesskit(),
                }
                self.request_redraw();
            }
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        if let Err(e) = self.open_window(event_loop) {
            log::error!("could not create a window or GPU device: {e:#}");
            match &self.options.fatal {
                Some(show) => show(&fatal_text(&format!("{e:#}"))),
                None => fatal(&format!("{e:#}")),
            }
            event_loop.exit();
        }
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        // Android destroys the native window when the app backgrounds; using a surface
        // built on it afterwards is the classic Android wgpu crash. Only the window side
        // goes — the device and the app, with the user's work, stay.
        self.window = None;
        // …for as long as the system lets them. A backgrounded app is the first thing the
        // low-memory killer takes, with no further warning, so the edits go to disk now.
        if let Some(app) = self.app.as_mut() {
            app.flush();
        }
    }

    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(app) = self.app.as_mut() {
            app.flush();
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(app) = self.app.as_mut() {
            if !app.quitting() {
                app.shutdown();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let (Some(window), Some(gpu), Some(app)) =
            (self.window.as_mut(), self.gpu.as_ref(), self.app.as_mut())
        else {
            return;
        };

        if let WindowEvent::ModifiersChanged(m) = &event {
            self.modifiers = m.state();
        }
        // egui-winit turns Ctrl+C and Ctrl+V into clipboard events, and drops the paste if
        // the clipboard holds no text. Outside a text field they are the app's own keys.
        if !self.egui_ctx.text_edit_focused() {
            if let WindowEvent::KeyboardInput { event: key, .. } = &event {
                if let Some(chord) = clipboard_chord(
                    &key.logical_key,
                    &key.physical_key,
                    key.state.is_pressed(),
                    key.repeat,
                    self.modifiers,
                ) {
                    window.egui_winit.egui_input_mut().events.push(chord);
                    window.window.request_redraw();
                    return;
                }
            }
        }

        let response = window.egui_winit.on_window_event(&window.window, &event);
        // egui-winit asks for a repaint on RedrawRequested too, which is the repaint itself:
        // answering it queues another frame after every frame, and the loop never idles.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            window.window.request_redraw();
        }
        if response.consumed {
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                #[cfg(not(target_os = "android"))]
                save_geometry(&mut self.geometry, &window.window);
                if app.request_close() {
                    event_loop.exit();
                } else {
                    // It asks, in the window, which must be there to be asked in.
                    window.window.set_minimized(false);
                    window.window.focus_window();
                    window.window.request_redraw();
                }
            }
            WindowEvent::Destroyed => event_loop.exit(),
            // Switching away is when work is most often abandoned mid-thought.
            WindowEvent::Focused(false) => {
                #[cfg(not(target_os = "android"))]
                save_geometry(&mut self.geometry, &window.window);
                app.flush();
            }
            WindowEvent::Resized(size) => {
                window.resize(gpu, size.width, size.height);
                window.window.request_redraw();
            }
            WindowEvent::DroppedFile(path) => {
                // One event per file; the app shelves a drop of several together.
                app.drop_file(path);
                window.window.request_redraw();
            }
            // Dragged to another monitor, or that monitor's scale changed with it.
            #[cfg(not(target_os = "android"))]
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.monitors.check(&window.window, &self.proxy);
            }
            WindowEvent::RedrawRequested => {
                #[cfg(not(target_os = "android"))]
                self.monitors.poll(app);
                window.redraw(gpu, &self.egui_ctx, app);
                if app.quitting() {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }
}

/// Remembers where `window` is, and writes it down if that has changed.
#[cfg(not(target_os = "android"))]
fn save_geometry(saved: &mut Option<geometry::Geometry>, window: &Window) {
    let now = geometry::Geometry::of(window, *saved);
    if *saved != Some(now) {
        if let Some(dir) = photo_app::platform::desktop_settings_dir() {
            now.save(&dir);
        }
        *saved = Some(now);
    }
}

/// Ctrl+C or Ctrl+V (⌘ on a Mac), with whatever else is held, as the key press it is.
fn clipboard_chord(
    logical: &Key,
    physical: &PhysicalKey,
    pressed: bool,
    repeat: bool,
    held: ModifiersState,
) -> Option<egui::Event> {
    let mac = cfg!(target_os = "macos");
    let modifiers = egui::Modifiers {
        alt: held.alt_key(),
        ctrl: held.control_key(),
        shift: held.shift_key(),
        mac_cmd: mac && held.super_key(),
        command: if mac {
            held.super_key()
        } else {
            held.control_key()
        },
    };
    if !pressed || !modifiers.command {
        return None;
    }
    let key = match (logical, physical) {
        (Key::Character(c), _) if c.eq_ignore_ascii_case("c") => egui::Key::C,
        (Key::Character(c), _) if c.eq_ignore_ascii_case("v") => egui::Key::V,
        // A layout without Latin letters: by where they are, as other shortcuts go.
        (Key::Character(c), _) if c.is_ascii() => return None,
        (_, PhysicalKey::Code(KeyCode::KeyC)) => egui::Key::C,
        (_, PhysicalKey::Code(KeyCode::KeyV)) => egui::Key::V,
        _ => return None,
    };
    Some(egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat,
        modifiers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Copy and paste of adjustments reach the app as keys, with every modifier they carry,
    /// and nothing else is taken from egui.
    #[test]
    fn copy_and_paste_are_the_apps_own_keys() {
        let main = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let code = |c| PhysicalKey::Code(c);
        let typed = |s: &str| Key::Character(s.into());
        let chord = |l: &Key, p, held| clipboard_chord(l, &code(p), true, false, held);
        let is = |e: Option<egui::Event>, want: egui::Key, shift: bool, alt: bool| {
            let Some(egui::Event::Key { key, modifiers, .. }) = e else {
                panic!("{e:?}");
            };
            assert_eq!((key, modifiers.shift, modifiers.alt), (want, shift, alt));
            assert!(modifiers.command);
        };
        is(
            chord(&typed("c"), KeyCode::KeyC, main),
            egui::Key::C,
            false,
            false,
        );
        is(
            chord(&typed("v"), KeyCode::KeyV, main),
            egui::Key::V,
            false,
            false,
        );
        let shift = main | ModifiersState::SHIFT;
        is(
            chord(&typed("V"), KeyCode::KeyV, shift),
            egui::Key::V,
            true,
            false,
        );
        let alt = main | ModifiersState::ALT;
        is(
            chord(&typed("v"), KeyCode::KeyV, alt),
            egui::Key::V,
            false,
            true,
        );
        // Cyrillic С and М are on C and V.
        is(
            chord(&typed("с"), KeyCode::KeyC, main),
            egui::Key::C,
            false,
            false,
        );
        is(
            chord(&typed("м"), KeyCode::KeyV, main),
            egui::Key::V,
            false,
            false,
        );
        // Dvorak's J is where C is.
        assert_eq!(chord(&typed("j"), KeyCode::KeyC, main), None);
        assert_eq!(
            chord(&typed("c"), KeyCode::KeyC, ModifiersState::empty()),
            None
        );
        assert_eq!(
            clipboard_chord(&typed("c"), &code(KeyCode::KeyC), false, false, main),
            None
        );
    }
}
