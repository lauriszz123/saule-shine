//! The GPU itself: one OpenGL context, the window surface it shows on, and
//! the shader programs Shine draws with. Shared (`Rc`) by the presenter and
//! by every texture, so the context outlives everything made on it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::cell::{Cell, RefCell};
use std::num::NonZeroU32;

use glow::HasContext;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, GlContext, NotCurrentContext, NotCurrentGlContext,
    PossiblyCurrentContext, PossiblyCurrentGlContext, Version,
};
use glutin::display::{Display, DisplayApiPreference, GlDisplay};
use glutin::surface::{GlSurface, Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use super::atlas::Atlas;
use super::program::{
    BatchKey, BlitKey, BlitProgram, FillBatchProgram, TextKey, GlyphProgram, GlyphSampling,
    PresentProgram, ShapeKey, ShapeProgram, Variants,
};

pub(crate) struct Device {
    pub(crate) gl: glow::Context,
    pub(crate) present: PresentProgram,
    /// The shaders that come in variants, each made when a draw first
    /// needs it (see `program::link_variant`).
    blit_programs: Variants<BlitKey, BlitProgram>,
    shape_programs: Variants<ShapeKey, ShapeProgram>,
    glyph_programs: Variants<TextKey, GlyphProgram>,
    fill_batches: Variants<BatchKey, FillBatchProgram>,
    /// OpenGL ES, not desktop OpenGL: which header the shaders get.
    es: bool,
    /// Shapes gathered to be drawn together (see `gpu::batch`).
    pub(crate) batch: super::batch::Pending,
    /// Every glyph drawn so far (see `gpu::atlas`).
    pub(crate) atlas: RefCell<Atlas>,
    /// The coverage of shapes drawn before, kept the same way: a UI draws
    /// the same buttons and cards every frame (see `render::mirror`).
    pub(crate) shapes: RefCell<Atlas>,
    /// Small pictures drawn before, in colour, so that drawing one is a
    /// square in the batch (see `Renderer::gpu_blit_batched`).
    pub(crate) pictures: RefCell<Atlas>,
    /// Vertices made per draw (a line of glyphs) go up through this.
    pub(crate) stream: glow::Buffer,
    /// Which corners make the two triangles of each square of a batch
    /// (`batch::MOST` of them), so that a square is four corners sent
    /// and not six.
    pub(crate) squares: glow::Buffer,
    /// Sharing textures with other processes, where EGL can (see
    /// `gpu::dmabuf`).
    #[cfg(target_os = "linux")]
    pub(crate) egl: Option<super::dmabuf::Egl>,
    /// Coverage masks for shapes go up into this one texture, grown when a
    /// shape needs more room (see `gpu::fill`).
    pub(crate) mask: Cell<Option<(glow::Texture, usize, usize)>>,
    /// A unit square (0,0)–(1,1) as a triangle strip: every quad drawn is
    /// this, placed by a vertex shader.
    pub(crate) quad: glow::Buffer,
    /// In a core profile, the vertex array object every draw's attributes
    /// are kept in: there is no drawing without one bound (see
    /// `gpu::core_profile`). Bound once, as the device is made; none
    /// elsewhere.
    vertex_array: Option<glow::VertexArray>,
    /// The window surface's size in pixels, as it was last told.
    surface_size: Cell<(u32, u32)>,
    // Last, so they are dropped after the GL objects above are deleted.
    context: PossiblyCurrentContext,
    /// The window drawn on; none for a device that only draws into
    /// textures (the tests').
    surface: Option<Surface<WindowSurface>>,
    display: Display,
    /// "OpenGL ES 3.1 Mesa … · D3D12 (AMD Radeon RX 6700 XT)".
    pub(crate) description: String,
    /// Whether each shape filled on its own (`gpu::fill`) is waited for
    /// before the next: on WSL's D3D12 driver while it runs on a thread of
    /// its own (Mesa's threaded context). There, enough of them queued with
    /// what follows and the two threads end up waiting for each other, and
    /// the next wait for the chip (an upload into the shape atlas,
    /// `glFinish`) never returns, freezing the program. Shine has the driver
    /// run on the program's thread instead ([`prefer_host_gpu`]), where the
    /// same work always finishes and nothing is waited for: so this is only
    /// where `GALLIUM_THREAD` was already set to have the thread. The wait
    /// is about 1.4 ms a shape. No other driver needs it.
    pub(crate) wait_on_fills: bool,
    /// Whether rounded shapes join the batch (see `gpu::batches_rounds`).
    pub(crate) batch_rounds: bool,
    /// The most edges an outline can have for the GPU to cover it from
    /// them (see `ShapeKey::edges`): one uniform each, as many as the chip
    /// has less those the rest of the shader takes, a thousand at most.
    /// At least 176 on any OpenGL ES 3 chip; 0 where it has too few.
    pub(crate) most_edges: usize,
    /// Drawing on a chip the screen is not on (a laptop's second one,
    /// asked for with `SHINE_APP_GPU=discrete`): its buffers are laid out
    /// for it, and are not handed to a display server drawing on the
    /// other chip, but read back (`state::client`).
    pub(crate) apart: bool,
}

/// The plainest variant of each shader: an image as it is, a rectangle in
/// one colour, text at a whole-pixel place, all blended over what is there.
/// The batch shader every device is tried with: alpha blending, smooth.
const PLAIN_BATCH: BatchKey = BatchKey { mode: 0, hard: false, pictures: false, rounds: false };

const PLAIN_BLIT: BlitKey =
    BlitKey { mode: 0, check_inside: false, rounded: false, nearest: false, opaque: false, simple: false };
const PLAIN_SHAPE: ShapeKey = ShapeKey { mode: 0, from_mask: false, hard: false, round: 0, gradient: 0, edges: false };
const PLAIN_GLYPH: TextKey = TextKey { mode: 0, sampling: GlyphSampling::Exact };

impl Device {
    /// A context on `window`, `width` × `height` drawable pixels; an error
    /// names what is missing when there is no usable GPU.
    pub(crate) fn new(
        window: &(impl HasWindowHandle + HasDisplayHandle),
        width: usize,
        height: usize,
    ) -> Result<Device, String> {
        let raw_display = window
            .display_handle()
            .map_err(|e| format!("no display handle: {e}"))?
            .as_raw();
        let raw_window = window
            .window_handle()
            .map_err(|e| format!("no window handle: {e}"))?
            .as_raw();
        prefer_host_gpu();
        // SAFETY: both handles come from minifb's live window, which
        // outlives the device (the engine lets go of the GPU first).
        unsafe {
            Device::on(raw_display, raw_window, preference(raw_window), true, true, width, height)
        }
    }

    /// A context drawing on the bare screen through GBM: `gbm_device` and
    /// `gbm_surface` are the GBM objects the console backend made on the
    /// DRM device (see `state::console::gpu`), `width` × `height` pixels.
    ///
    /// # Safety
    ///
    /// Both pointers are live GBM objects, and outlive the device.
    #[cfg(target_os = "linux")]
    pub(crate) unsafe fn on_gbm(
        gbm_device: std::ptr::NonNull<std::ffi::c_void>,
        gbm_surface: std::ptr::NonNull<std::ffi::c_void>,
        width: usize,
        height: usize,
    ) -> Result<Device, String> {
        use raw_window_handle::{GbmDisplayHandle, GbmWindowHandle, RawDisplayHandle, RawWindowHandle};
        let display = RawDisplayHandle::Gbm(GbmDisplayHandle::new(gbm_device));
        let window = RawWindowHandle::Gbm(GbmWindowHandle::new(gbm_surface));
        // SAFETY: the caller's.
        unsafe { Device::on(display, window, DisplayApiPreference::Egl, false, false, width, height) }
    }

    /// A context on a native window, its surface `width` × `height`. The
    /// framebuffer has an alpha channel only when `alpha`: a GBM surface's
    /// format (XRGB) has none, and its configuration must match it.
    /// `window_last` keeps the window out of it until the GPU is known to
    /// draw: for a window on a desktop, which falls back to being drawn
    /// without a GPU (see below).
    unsafe fn on(
        raw_display: raw_window_handle::RawDisplayHandle,
        raw_window: raw_window_handle::RawWindowHandle,
        preference: DisplayApiPreference,
        alpha: bool,
        window_last: bool,
        width: usize,
        height: usize,
    ) -> Result<Device, String> {
        // SAFETY: the caller's: both handles are live.
        let display = unsafe { Display::new(raw_display, preference) }
            .map_err(|e| format!("no OpenGL display: {e}"))?;

        let mut template = ConfigTemplateBuilder::new().compatible_with_native_window(raw_window);
        if !alpha {
            template = template.with_alpha_size(0);
        }
        let template = template.build();
        // SAFETY: the template names the live window.
        let config = unsafe { display.find_configs(template) }
            .map_err(|e| format!("no OpenGL configuration: {e}"))?
            // On GBM the configuration's pixel format must be the surface's
            // (XRGB8888), or making the surface fails.
            .filter(|config| alpha || matches_xrgb(config))
            .reduce(|best, next| {
                // Fewest samples: Shine antialiases itself, so multisampling
                // would only cost memory.
                if next.num_samples() < best.num_samples() {
                    next
                } else {
                    best
                }
            })
            .ok_or("no OpenGL configuration for this window")?;

        let (w, h) = nonzero(width, height);

        // Whether the GPU can draw at all is found out before the window is
        // touched. Giving a window an OpenGL surface changes it for good:
        // on macOS the view is made layer-backed and the context attached
        // to it, and a context that then turned out unable to run Shine's
        // shaders left the window blank, the frames the processor drew
        // after it never shown. So the shaders are made on a context
        // current on nothing, and the window is given to OpenGL only once
        // they all work. Where a context can't be current on nothing, the
        // window comes first, as it must.
        if window_last {
            let unattached = unsafe { Device::create_context(&display, &config, raw_window) }?;
            if let Ok(context) = current_on_nothing(unattached) {
                let mut device =
                    Device::finish(display.clone(), context, None, (w.get(), h.get()))?;
                // SAFETY: the caller's: the window is live.
                unsafe { device.attach(&display, &config, raw_window, w, h) }?;
                return Ok(device);
            }
        }

        let not_current = unsafe { Device::create_context(&display, &config, raw_window) }?;
        let attributes =
            SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, w, h);
        // SAFETY: the window is live, and the configuration is compatible
        // with it (the template asked for that).
        let surface = unsafe { display.create_window_surface(&config, &attributes) }
            .map_err(|e| format!("no OpenGL surface: {e}"))?;
        let context = not_current
            .make_current(&surface)
            .map_err(|e| format!("cannot use the OpenGL context: {e}"))?;
        // Shine paces its own frames; waiting for the display here as well
        // would halve the rate of a loop that just misses one.
        let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
        Device::finish(display, context, Some(surface), (w.get(), h.get()))
    }

    /// A context for `config`, not yet current: OpenGL ES 2.0 first,
    /// desktop OpenGL 2.1 where ES isn't offered.
    ///
    /// # Safety
    ///
    /// `raw_window` is live, and `config` came from `display`.
    unsafe fn create_context(
        display: &Display,
        config: &glutin::config::Config,
        raw_window: raw_window_handle::RawWindowHandle,
    ) -> Result<glutin::context::NotCurrentContext, String> {
        let mut last_error = String::new();
        for api in [
            ContextApi::Gles(Some(Version::new(2, 0))),
            ContextApi::OpenGl(Some(Version::new(2, 1))),
        ] {
            let attributes = ContextAttributesBuilder::new()
                .with_context_api(api)
                .build(Some(raw_window));
            // SAFETY: the caller's: the configuration came from this display.
            match unsafe { display.create_context(config, &attributes) } {
                Ok(context) => return Ok(context),
                Err(e) => last_error = e.to_string(),
            }
        }
        Err(format!("no OpenGL context: {last_error}"))
    }

    /// Draw into `raw_window` from now on: a device made with no window
    /// (see [`Device::on`]) given one, its surface `w` × `h` pixels.
    ///
    /// # Safety
    ///
    /// `raw_window` is live, and `config` came from `display`, the device's
    /// display.
    unsafe fn attach(
        &mut self,
        display: &Display,
        config: &glutin::config::Config,
        raw_window: raw_window_handle::RawWindowHandle,
        w: NonZeroU32,
        h: NonZeroU32,
    ) -> Result<(), String> {
        let attributes =
            SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, w, h);
        // SAFETY: the caller's.
        let surface = unsafe { display.create_window_surface(config, &attributes) }
            .map_err(|e| format!("no OpenGL surface: {e}"))?;
        self.context
            .make_current(&surface)
            .map_err(|e| format!("cannot use the OpenGL context: {e}"))?;
        // Shine paces its own frames; waiting for the display here as well
        // would halve the rate of a loop that just misses one.
        let _ = surface.set_swap_interval(&self.context, SwapInterval::DontWait);
        self.surface = Some(surface);
        self.surface_size.set((w.get(), h.get()));
        Ok(())
    }

    /// A device with no window, drawing only into textures: the first EGL
    /// device the system lists that will start (the GPU, or Mesa's software
    /// renderer where there is none), with a context current on no surface.
    ///
    /// What an app inside a Saule display server draws with: it has no
    /// window of its own, only frames it hands over (see `state::client`).
    /// The tests use it too, to compare the GPU's pixels with the CPU's.
    #[cfg(target_os = "linux")]
    pub(crate) fn headless() -> Result<Device, String> {
        // The system's own Mesa for its chips, where it keeps one apart
        // (`SHINE_GL_DIR`).
        super::libraries::with_own(Device::headless_start)
    }

    #[cfg(target_os = "linux")]
    fn headless_start() -> Result<Device, String> {
        use glutin::api::egl;
        use glutin::config::ConfigSurfaceTypes;

        prefer_host_gpu();

        // The first device that will start, best first (`rank`): some
        // listed ones (a GPU the driver can't open in this environment)
        // refuse to.
        let discrete = std::env::var_os("SHINE_APP_GPU").is_some_and(|v| v == "discrete");
        let mut devices: Vec<(u8, bool, egl::device::Device)> = egl::device::Device::query_devices()
            .map_err(|e| format!("no EGL devices: {e}"))?
            .map(|device| {
                let on_screen = on_screen(device.drm_device_node_path());
                (rank(on_screen, discrete), on_screen == Some(false), device)
            })
            .collect();
        devices.sort_by_key(|(rank, _, _)| *rank);
        let mut errors = Vec::new();
        let mut display = None;
        let mut apart = false;
        for (_, elsewhere, device) in &devices {
            // SAFETY: a device EGL listed, and no native display.
            match unsafe { egl::display::Display::with_device(device, None) } {
                Ok(found) => {
                    display = Some(found);
                    apart = *elsewhere;
                    break;
                }
                Err(e) => errors.push(format!("{:?}: {e}", device.drm_device_node_path())),
            }
        }
        let display =
            display.ok_or_else(|| format!("no EGL device starts ({})", errors.join("; ")))?;
        let template = ConfigTemplateBuilder::new()
            .with_surface_type(ConfigSurfaceTypes::empty())
            .build();
        // SAFETY: the template asks for nothing native.
        let config = unsafe { display.find_configs(template) }
            .map_err(|e| format!("no EGL configuration: {e}"))?
            .next()
            .ok_or("no EGL configuration")?;
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(2, 0))))
            .build(None);
        // SAFETY: the configuration came from this display.
        let context = unsafe { display.create_context(&config, &attributes) }
            .map_err(|e| format!("no EGL context: {e}"))?
            .make_current_surfaceless()
            .map_err(|e| format!("cannot use the EGL context: {e}"))?;
        let mut device = Device::finish(
            Display::Egl(display),
            PossiblyCurrentContext::Egl(context),
            None,
            (1, 1),
        )?;
        device.apart = apart;
        Ok(device)
    }

    /// OpenGL ES, not desktop OpenGL: which header a shader gets.
    pub(crate) fn es(&self) -> bool {
        self.es
    }

    /// The blit shader for `key`: none where the GPU cannot run that
    /// one, and the draw is the CPU's.
    pub(crate) fn blit_program(&self, key: BlitKey) -> Option<std::rc::Rc<BlitProgram>> {
        // SAFETY: GL calls on this device's current context.
        self.blit_programs.get(key, || unsafe { BlitProgram::new(&self.gl, self.es, key) })
    }

    /// The batch shader for `key`, likewise.
    pub(crate) fn fill_batch_program(&self, key: BatchKey) -> Option<std::rc::Rc<FillBatchProgram>> {
        // SAFETY: as above.
        self.fill_batches.get(key, || unsafe { FillBatchProgram::new(&self.gl, self.es, key) })
    }

    /// The shape shader for `key`, likewise.
    pub(crate) fn shape_program(&self, key: ShapeKey) -> Option<std::rc::Rc<ShapeProgram>> {
        // SAFETY: as above.
        self.shape_programs.get(key, || unsafe { ShapeProgram::new(&self.gl, self.es, key, self.most_edges) })
    }

    /// The glyph shader for `key`, likewise.
    pub(crate) fn glyph_program(&self, key: TextKey) -> Option<std::rc::Rc<GlyphProgram>> {
        // SAFETY: as above.
        self.glyph_programs.get(key, || unsafe { GlyphProgram::new(&self.gl, self.es, key) })
    }

    /// The programs and buffers every device has, on a current context.
    fn finish(
        display: Display,
        context: PossiblyCurrentContext,
        surface: Option<Surface<WindowSurface>>,
        size: (u32, u32),
    ) -> Result<Device, String> {
        // SAFETY: the context is current on this thread, and the loader
        // returns its entry points.
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name))
        };
        let es = matches!(context.context_api(), ContextApi::Gles(_));
        #[cfg(target_os = "linux")]
        let egl = super::dmabuf::Egl::load(&display, &context);
        #[cfg(target_os = "linux")]
        keep_driver_loaded();

        // SAFETY: GL calls on the current context.
        unsafe {
            // Every program is tried before any failure is reported: a
            // chip that cannot run one usually cannot run several, and
            // which ones, and how far over its limits each is (the driver
            // says), is what there is to go on when no such chip is at
            // hand.
            //
            // The three that come in variants are tried in their plainest
            // one: a GPU that cannot run that cannot draw a window. The
            // rest are made as draws need them.
            let present = PresentProgram::new(&gl, es);
            let blit = BlitProgram::new(&gl, es, PLAIN_BLIT);
            let shape = ShapeProgram::new(&gl, es, PLAIN_SHAPE, 1);
            let glyph = GlyphProgram::new(&gl, es, PLAIN_GLYPH);
            let fill_batch = FillBatchProgram::new(&gl, es, PLAIN_BATCH);
            let failed: Vec<String> = [
                ("present", present.as_ref().err()),
                ("blit", blit.as_ref().err()),
                ("shape", shape.as_ref().err()),
                ("glyph", glyph.as_ref().err()),
                ("fill", fill_batch.as_ref().err()),
            ]
            .into_iter()
            .filter_map(|(name, error)| error.map(|e| format!("{name}: {}", e.trim())))
            .collect();
            if !failed.is_empty() {
                return Err(format!(
                    "{} cannot run {} of Shine's 5 shaders ({})",
                    gl.get_parameter_string(glow::RENDERER),
                    failed.len(),
                    failed.join("; ")
                ));
            }
            let (present, fill_batch) = (present?, fill_batch?);
            let blit_programs = Variants::new();
            let shape_programs = Variants::new();
            let glyph_programs = Variants::new();
            let fill_batches = Variants::new();
            fill_batches.get(PLAIN_BATCH, || Ok(fill_batch));
            blit_programs.get(PLAIN_BLIT, || blit);
            shape_programs.get(PLAIN_SHAPE, || shape);
            glyph_programs.get(PLAIN_GLYPH, || glyph);
            let vertex_array = if super::core_profile(&gl) {
                let array = gl.create_vertex_array().map_err(|e| format!("GL vertex array: {e}"))?;
                gl.bind_vertex_array(Some(array));
                Some(array)
            } else {
                None
            };
            let atlas = RefCell::new(Atlas::new(&gl)?);
            let shapes = RefCell::new(Atlas::new(&gl)?);
            let pictures = RefCell::new(Atlas::of_colour(&gl)?);
            let stream = gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?;
            let squares = gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?;
            let corners: Vec<u16> = (0..super::batch::MOST as u16)
                .flat_map(|square| [0, 1, 2, 2, 1, 3].map(|corner| square * 4 + corner))
                .collect();
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(squares));
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytes_of(&corners), glow::STATIC_DRAW);
            let quad = gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad));
            let corners: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes_of(&corners), glow::STATIC_DRAW);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            let description = format!(
                "{} · {}",
                gl.get_parameter_string(glow::VERSION),
                gl.get_parameter_string(glow::RENDERER)
            );
            let wait_on_fills = description.contains("D3D12") && driver_threaded();
            LOCKS_UP.store(description.contains("D3D12"), Ordering::Relaxed);
            let batch_rounds = super::batches_rounds(&description);
            let vectors = if es {
                gl.get_parameter_i32(glow::MAX_FRAGMENT_UNIFORM_VECTORS)
            } else {
                gl.get_parameter_i32(glow::MAX_FRAGMENT_UNIFORM_COMPONENTS) / 4
            };
            let most_edges = (vectors - 48).clamp(0, 1024) as usize;
            Ok(Device {
                gl,
                present,
                blit_programs,
                shape_programs,
                glyph_programs,
                fill_batches,
                es,
                batch: Default::default(),
                atlas,
                shapes,
                pictures,
                stream,
                squares,
                #[cfg(target_os = "linux")]
                egl,
                mask: Cell::new(None),
                quad,
                vertex_array,
                surface_size: Cell::new(size),
                context,
                surface,
                display,
                description,
                wait_on_fills,
                batch_rounds,
                most_edges,
                apart: false,
            })
        }
    }

    /// Draw into the window from here on: the default framebuffer, sized
    /// `win_w` × `win_h` pixels.
    pub(crate) fn bind_window(&self, win_w: usize, win_h: usize) {
        super::batch::flush(self);
        let (w, h) = nonzero(win_w, win_h);
        if let Some(surface) = &self.surface
            && (w.get(), h.get()) != self.surface_size.get()
        {
            surface.resize(&self.context, w, h);
            self.surface_size.set((w.get(), h.get()));
        }
        // The window's buffers as they really are: while a window is being
        // resized the system may have grown them before the size the window
        // reports catches up, and a viewport of the old size would leave the
        // frame in a corner of the new buffer, with black beside it. Over
        // the whole buffer, it is stretched for that frame instead.
        let (vw, vh) = self
            .surface
            .as_ref()
            .and_then(|s| s.width().zip(s.height()))
            .filter(|&(sw, sh)| sw > 0 && sh > 0)
            .unwrap_or((w.get(), h.get()));
        // SAFETY: GL calls on this device's current context.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, vw as i32, vh as i32);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.disable(glow::BLEND);
        }
    }

    /// Make this the device GL calls go to: only ever needed where there is
    /// another (`scene::draw` has one of its own when Shine draws on the
    /// processor). A failure is left for the next call to report.
    pub(crate) fn make_current(&self) {
        let _ = match (&self.surface, &self.context) {
            (Some(surface), context) => context.make_current(surface),
            #[cfg(target_os = "macos")]
            (None, PossiblyCurrentContext::Cgl(c)) => c.make_current_surfaceless(),
            #[cfg(not(target_os = "macos"))]
            (None, PossiblyCurrentContext::Egl(c)) => c.make_current_surfaceless(),
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
            (None, PossiblyCurrentContext::Glx(c)) => c.make_current_surfaceless(),
            #[cfg(windows)]
            (None, PossiblyCurrentContext::Wgl(c)) => c.make_current_surfaceless(),
        };
    }

    /// Bind the vertex array Shine's own draws use, after some other.
    pub(crate) fn bind_own_vertex_array(&self) {
        // SAFETY: a GL call on the current context; only made where there
        // are such arrays, which is where one was bound.
        unsafe { self.gl.bind_vertex_array(self.vertex_array) };
    }

    /// Show what has been drawn into the window.
    pub(crate) fn swap(&self) -> Result<(), String> {
        // SAFETY: a GL query on the current context.
        let error = unsafe { self.gl.get_error() };
        if error != glow::NO_ERROR {
            return Err(format!("OpenGL error 0x{error:x}"));
        }
        match &self.surface {
            Some(surface) => surface
                .swap_buffers(&self.context)
                .map_err(|e| format!("cannot show the frame: {e}")),
            None => Ok(()),
        }
    }

    /// Bind the unit square to attribute 0, for a program to draw.
    pub(crate) fn bind_quad(&self) {
        // SAFETY: GL calls on the current context.
        unsafe {
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.quad));
            self.gl.enable_vertex_attrib_array(0);
            self.gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
        }
    }
}

impl Device {
    /// The EGL display this device draws through: for [`end_display`],
    /// once the device is gone.
    #[cfg(target_os = "linux")]
    pub(crate) fn display(&self) -> Display {
        self.display.clone()
    }
}

/// A window surface beside the one a device was made on: another display's.
#[cfg(target_os = "linux")]
pub(crate) struct OtherSurface(Surface<WindowSurface>);

/// Several displays on one chip: their surfaces, drawn on in turn with the
/// device's one context.
#[cfg(target_os = "linux")]
impl Device {
    /// A surface over the GBM surface `gbm`, `width` × `height`, of the kind
    /// the device's own is.
    ///
    /// # Safety
    ///
    /// `gbm` is a live GBM surface on the device's GBM device, and outlives
    /// what this returns.
    pub(crate) unsafe fn another_surface(
        &self,
        gbm: std::ptr::NonNull<std::ffi::c_void>,
        width: usize,
        height: usize,
    ) -> Result<OtherSurface, String> {
        use glutin::config::GetGlConfig;
        let window = raw_window_handle::RawWindowHandle::Gbm(raw_window_handle::GbmWindowHandle::new(gbm));
        let (w, h) = nonzero(width, height);
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(window, w, h);
        // SAFETY: the caller's: the window is live.
        unsafe { self.display.create_window_surface(&self.context.config(), &attributes) }
            .map(OtherSurface)
            .map_err(|e| format!("no OpenGL surface: {e}"))
    }

    /// Have `draw` draw on the screen, or on `other`, and show it. The
    /// device's own surface is the one drawn on afterwards, as before.
    pub(crate) fn draw_on(
        &self,
        other: Option<&OtherSurface>,
        draw: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        super::batch::flush(self);
        if let Some(OtherSurface(surface)) = other {
            self.context.make_current(surface).map_err(|e| format!("cannot draw on the display: {e}"))?;
            // Shine paces its own frames.
            let _ = surface.set_swap_interval(&self.context, SwapInterval::DontWait);
        }
        // SAFETY: a GL call on the current context.
        unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
        let drawn = draw();
        let Some(OtherSurface(surface)) = other else {
            return drawn.and_then(|()| self.swap());
        };
        // SAFETY: a GL query on the current context.
        let error = unsafe { self.gl.get_error() };
        let shown = drawn.and_then(|()| match error {
            glow::NO_ERROR => {
                surface.swap_buffers(&self.context).map_err(|e| format!("cannot show the frame: {e}"))
            }
            error => Err(format!("OpenGL error 0x{error:x}")),
        });
        if let Some(own) = &self.surface {
            let _ = self.context.make_current(own);
        }
        shown
    }
}

/// End `display` (`eglTerminate`), and the driver's state with it. glutin
/// never does (an EGL display is shared by everything in the process that
/// asks for the same one), so a GPU tried and refused would keep Mesa's
/// whole driver for the life of the program (its software renderer's
/// memory among it: freed only once this has run, and handed back to the
/// system by `gpu::give_back_memory`).
///
/// # Safety
///
/// Nothing may use the display afterwards: no device, context or surface
/// made on it, and no other display for the same device.
#[cfg(target_os = "linux")]
pub(crate) unsafe fn end_display(display: Display) {
    #[allow(irrefutable_let_patterns)]
    if let Display::Egl(display) = display {
        // SAFETY: the caller's. A context still current on this thread is
        // only marked for destruction, and the display with it: EGL frees
        // neither until the thread lets go of it, which it never would.
        unsafe {
            display.egl().ReleaseThread();
            display.terminate();
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the objects were made on this context, still current.
        unsafe {
            self.gl.delete_buffer(self.quad);
            self.gl.delete_program(self.present.program);
            for program in self.blit_programs.programs() {
                self.gl.delete_program(program.program);
            }
            for program in self.shape_programs.programs() {
                self.gl.delete_program(program.program);
            }
            for program in self.glyph_programs.programs() {
                self.gl.delete_program(program.program);
            }
            for program in self.fill_batches.programs() {
                self.gl.delete_program(program.program);
            }
            self.gl.delete_buffer(self.stream);
            self.gl.delete_buffer(self.squares);
            self.atlas.borrow().delete(&self.gl);
            self.pictures.borrow().delete(&self.gl);
            self.shapes.borrow().delete(&self.gl);
            if let Some((mask, _, _)) = self.mask.take() {
                self.gl.delete_texture(mask);
            }
            if let Some(array) = self.vertex_array {
                self.gl.delete_vertex_array(array);
            }
        }
    }
}

/// `context` made current on no surface, where its window-system
/// interface allows that: shaders and textures can be made on it, and
/// nothing is drawn anywhere. Each interface offers it under its own type,
/// present where glutin builds that interface.
fn current_on_nothing(context: NotCurrentContext) -> glutin::error::Result<PossiblyCurrentContext> {
    match context {
        #[cfg(target_os = "macos")]
        NotCurrentContext::Cgl(c) => c.make_current_surfaceless().map(PossiblyCurrentContext::Cgl),
        #[cfg(not(target_os = "macos"))]
        NotCurrentContext::Egl(c) => c.make_current_surfaceless().map(PossiblyCurrentContext::Egl),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        NotCurrentContext::Glx(c) => c.make_current_surfaceless().map(PossiblyCurrentContext::Glx),
        #[cfg(windows)]
        NotCurrentContext::Wgl(c) => c.make_current_surfaceless().map(PossiblyCurrentContext::Wgl),
    }
}

/// Whether the screen is on the chip of the DRM device at `node`
/// (`/dev/dri/renderD129`), as the firmware chose it (`boot_vga`); `None`
/// for a device with no node (Mesa's software renderer), or one the
/// system says nothing of.
#[cfg(target_os = "linux")]
fn on_screen(node: Option<&std::path::Path>) -> Option<bool> {
    let name = node?.file_name()?;
    let said = std::fs::read_to_string(std::path::Path::new("/sys/class/drm").join(name).join("device/boot_vga")).ok()?;
    Some(said.trim() == "1")
}

/// The order EGL's devices are tried in, lowest first: the chip the
/// screen is on, then any other, then those of no chip (Mesa's software
/// renderer). Another chip is a laptop's second one, which is powered off
/// while nothing draws on it: a program that took it without asking
/// would keep it on. `discrete` (`SHINE_APP_GPU=discrete`) asks for it:
/// another chip first.
#[cfg(target_os = "linux")]
fn rank(on_screen: Option<bool>, discrete: bool) -> u8 {
    match (on_screen, discrete) {
        (Some(true), false) | (Some(false), true) => 0,
        (Some(_), _) => 1,
        (None, _) => 2,
    }
}

/// Under WSL the GPU is Windows', reached through Mesa's D3D12 driver
/// (`/dev/dxg`), but Mesa doesn't pick that driver by itself on WSLg's X
/// server and draws on the CPU instead (llvmpipe), which is slower than not
/// using OpenGL at all. Asking for it by name, before Mesa loads, gets the
/// real card. A `GALLIUM_DRIVER` already set is left as it is.
///
/// That driver is also kept to the program's own thread (`GALLIUM_THREAD=0`,
/// unless it is set already): on a thread of its own it stops for good once
/// enough is queued (see `Device::wait_on_fills`).
fn prefer_host_gpu() {
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/dev/dxg").exists() {
        let driver = std::env::var_os("GALLIUM_DRIVER");
        // SAFETY: set once, on the thread that draws, before any GL library
        // is loaded; nothing else in Shine reads or writes the environment
        // while a window opens.
        unsafe {
            if driver.is_none() {
                std::env::set_var("GALLIUM_DRIVER", "d3d12");
            }
            if driver.is_none_or(|driver| driver == "d3d12") && std::env::var_os("GALLIUM_THREAD").is_none() {
                std::env::set_var("GALLIUM_THREAD", "0");
            }
        }
    }
}

/// Whether Mesa's driver runs on a thread of its own: it does unless
/// `GALLIUM_THREAD` says not, in one of the words Mesa takes for no.
fn driver_threaded() -> bool {
    !std::env::var("GALLIUM_THREAD")
        .is_ok_and(|v| ["0", "n", "no", "f", "false"].contains(&v.to_ascii_lowercase().as_str()))
}

/// Which window-system interfaces to try, best first, for this platform.
#[allow(unused_variables)]
fn preference(window: raw_window_handle::RawWindowHandle) -> DisplayApiPreference {
    #[cfg(target_os = "macos")]
    return DisplayApiPreference::Cgl;
    #[cfg(target_os = "windows")]
    return DisplayApiPreference::WglThenEgl(Some(window));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    // GLX first: under WSLg, EGL on X11 can't reach the GPU ("DRI3 error")
    // where GLX can. GLX reports errors through Xlib's process-wide
    // handler; glutin's is only needed for GLX calls that fail, which a
    // failed context creation reports through its result anyway.
    return DisplayApiPreference::GlxThenEgl(Box::new(|_| ()));
}

/// A size for glutin, which has no zero-sized surfaces.
pub(crate) fn nonzero(w: usize, h: usize) -> (NonZeroU32, NonZeroU32) {
    let clamp = |v: usize| NonZeroU32::new(v.clamp(1, u32::MAX as usize) as u32).unwrap();
    (clamp(w), clamp(h))
}

/// A slice of plain numbers as its bytes.
pub(crate) fn bytes_of<T: Copy>(items: &[T]) -> &[u8] {
    // SAFETY: `T` is a plain number type here (u32, f32): every byte of it
    // is initialised, and u8 has no alignment requirement.
    unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items)) }
}

/// The same, writable: what `glReadPixels` fills.
pub(crate) fn bytes_of_mut(items: &mut [u32]) -> &mut [u8] {
    // SAFETY: every bit pattern is a valid u32, so writing bytes into one is
    // sound, and u8 has no alignment requirement.
    unsafe {
        std::slice::from_raw_parts_mut(items.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(items))
    }
}

/// Whether a configuration's pixels are XRGB8888, the format of the GBM
/// surface the console draws on.
fn matches_xrgb(config: &glutin::config::Config) -> bool {
    #[cfg(target_os = "linux")]
    if let glutin::config::Config::Egl(config) = config {
        return config.native_visual() == u32::from_le_bytes(*b"XR24");
    }
    let _ = config;
    true
}

/// Keep every library loaded so far — the driver the context just brought
/// in among them — loaded until the process ends.
///
/// Some drivers unload part of themselves when their last context goes, and
/// leave behind a destructor for each thread they ran on: the thread that
/// drew then crashes as it ends, inside code no longer there. WSL's D3D12
/// driver does this (`libd3d12core.so` and the GPU maker's own library), so
/// a Saule program drawing on the GPU under WSL died at its end with a
/// segmentation fault. Pinned, the libraries stay, and their destructors
/// find their code. They would be in memory to the end anyway, nearly
/// always; this only takes away the unloading.
#[cfg(target_os = "linux")]
fn keep_driver_loaded() {
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    for path in maps.lines().filter_map(|line| line.split_whitespace().nth(5)) {
        if !path.starts_with('/') || !path.contains(".so") || !seen.insert(path) {
            continue;
        }
        let Ok(name) = std::ffi::CString::new(path) else {
            continue;
        };
        // SAFETY: RTLD_NOLOAD only finds a library already loaded (nothing
        // new runs), and RTLD_NODELETE marks it never to be unloaded; the
        // handle is dropped at once, the mark stays.
        unsafe {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD | libc::RTLD_NODELETE);
            if !handle.is_null() {
                libc::dlclose(handle);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::rank;

    /// A laptop: Intel's chip with the screen, a GeForce beside it, and
    /// Mesa's software renderer. A program takes Intel's, which leaves
    /// the GeForce off, unless it asks for the other.
    #[test]
    fn the_screens_chip_first_unless_the_other_is_asked_for() {
        let devices = [(Some(false), "geforce"), (None, "software"), (Some(true), "intel")];
        let order = |discrete: bool| {
            let mut sorted: Vec<_> = devices.iter().map(|(on, name)| (rank(*on, discrete), *name)).collect();
            sorted.sort();
            sorted.into_iter().map(|(_, name)| name).collect::<Vec<_>>()
        };
        assert_eq!(order(false), ["intel", "geforce", "software"]);
        assert_eq!(order(true), ["geforce", "intel", "software"]);
    }
}

/// Whether the driver is Mesa's for D3D12 (WSL), which can stop for good as it
/// makes a small buffer.
///
/// It cuts buffers of up to 64 KB from larger ones, under a lock. Out of
/// those, it makes another with the lock held, and as it does lets go of
/// whatever the chip has finished with; where a small buffer is among that,
/// it waits for the lock it holds itself (`pb_slab_manager_create_buffer`,
/// `d3d12_bo_new`, `pb_slab_buffer_destroy`; Mesa 26.2). The program is then
/// frozen. So Shine asks for no small buffers there ([`stream`]), and where
/// the driver makes them itself, to send a few pixels with, has it let go of
/// everything first ([`hand_over`]).
static LOCKS_UP: AtomicBool = AtomicBool::new(false);
/// The largest buffer that driver cuts from another, in bytes.
pub(crate) const CUT: usize = 64 * 1024;

/// Whether that is the driver in use.
pub(crate) fn small_ones_lock_up() -> bool {
    LOCKS_UP.load(Ordering::Relaxed)
}

/// Called before `bytes` bytes at a time are sent into a texture or a buffer
/// that is kept: see [`LOCKS_UP`].
pub(crate) fn hand_over(gl: &glow::Context, bytes: usize) {
    if bytes > CUT || !LOCKS_UP.load(Ordering::Relaxed) {
        return;
    }
    // Everything asked for so far is waited for. The driver lets go of it as
    // it hands over the next work, whatever that is: here a single pixel,
    // drawn nowhere.
    // SAFETY: GL calls on the current context, on objects made here; what was
    // bound is bound again.
    unsafe {
        gl.finish();
        let (Ok(texture), Ok(framebuffer)) = (gl.create_texture(), gl.create_framebuffer()) else { return };
        let had_texture = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        let had_framebuffer = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
        let scissor = gl.is_enabled(glow::SCISSOR_TEST);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        let none = glow::PixelUnpackData::Slice(None);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, 1, 1, 0, glow::RGBA, glow::UNSIGNED_BYTE, none);
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::DRAW_FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        gl.disable(glow::SCISSOR_TEST);
        gl.clear_buffer_f32_slice(glow::COLOR, 0, &[0.0; 4]);
        gl.flush();
        if scissor {
            gl.enable(glow::SCISSOR_TEST);
        }
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, had_framebuffer);
        gl.bind_texture(glow::TEXTURE_2D, had_texture);
        gl.delete_framebuffer(framebuffer);
        gl.delete_texture(texture);
    }
}

/// Fill the buffer bound to `target` with what the next draw takes from it,
/// in storage of its own (see [`LOCKS_UP`] for how much).
///
/// # Safety
/// The device's context is current, with a buffer bound to `target`.
pub(crate) unsafe fn stream(gl: &glow::Context, target: u32, bytes: &[u8]) {
    // SAFETY: the caller's.
    unsafe {
        if bytes.len() <= CUT && LOCKS_UP.load(Ordering::Relaxed) {
            gl.buffer_data_size(target, CUT as i32 + 256, glow::STREAM_DRAW);
            gl.buffer_sub_data_u8_slice(target, 0, bytes);
        } else {
            gl.buffer_data_u8_slice(target, bytes, glow::STREAM_DRAW);
        }
    }
}
