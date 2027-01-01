//! The GPU: an OpenGL context on the window, and what Shine does with it.
//!
//! ## What runs where
//!
//! Shine draws a frame on the CPU, into the screen [`crate::raster::Surface`],
//! and the GPU puts it on the window: the frame is uploaded into a texture
//! and drawn over the whole window, then the buffers are swapped. That
//! replaces the X server copying every pixel down its socket (`XPutImage`,
//! or the shared-memory put in `state/shm.rs`) and minifb's own resampling
//! pass, and it lets the driver pace the swap.
//!
//! Drawing itself moves onto the GPU a part at a time (`docs/gpu.md` in this
//! repository has the plan); the CPU renderer stays, as the reference every
//! GPU path is tested against and as the fallback where there is no GPU.
//!
//! ## Which OpenGL
//!
//! OpenGL ES 2.0, or desktop OpenGL 2.1 where ES isn't offered (Windows'
//! WGL, macOS). It is the newest every target has: the netbook Saule Linux
//! is built for has an Intel GMA 3150, which stops at ES 2.0, so anything
//! newer — and wgpu, which needs ES 3.0 — would leave it on the CPU. Both
//! dialects share one set of shaders (see [`Program::new`]).
//!
//! ## Where a context comes from
//!
//! glutin, on the raw window handle minifb exposes: EGL then GLX on X11,
//! WGL then EGL (ANGLE) on Windows, CGL on macOS. The GL entry points are
//! looked up at run time (glow), so nothing links against a GL library:
//! where none can be found, [`Presenter::new`] says so and the window keeps
//! presenting the way it did without a GPU.
//!
//! `SHINE_GPU=0` keeps the GPU out of it, for comparing or for a driver that
//! misbehaves. `SHINE_TRACE_PRESENT=1` reports which way frames go.

mod atlas;
pub(crate) mod batch;
mod device;
pub(crate) use device::{CUT, bytes_of, hand_over, small_ones_lock_up, stream};
#[cfg(target_os = "linux")]
pub(crate) mod dmabuf;
#[cfg(target_os = "linux")]
pub(crate) mod libraries;
mod present;
mod program;
pub(crate) mod shader;
mod texture;
#[cfg(target_os = "linux")]
pub(crate) mod trial;

use glow::HasContext;

pub(crate) use atlas::GlyphKey;
pub(crate) use device::Device;
#[cfg(target_os = "linux")]
pub(crate) use device::end_display;
pub(crate) use present::{show, Presenter};
#[cfg(target_os = "linux")]
pub(crate) use present::{OtherSurface, Part, Parts};
pub(crate) use texture::Texture;

use crate::geom::Transform;
use crate::raster::{BlendMode, Gradient, GradientKind};
use program::{BlitKey, GlyphProgram, GlyphSampling, ShapeKey, TextKey, shader_mode};

/// Whether drawing itself goes to the GPU, not only presenting: yes,
/// unless `SHINE_GPU_DRAW=0` (or `SHINE_GPU=0`) says not. Everything Shine
/// draws has a GPU path now but the replace blend mode and pixel-by-pixel
/// image edits, which the CPU does on its copy (see `docs/gpu.md`).
/// What the screen is being drawn by: the graphics chip's own name for
/// itself (OpenGL's renderer string), or nothing while the processor
/// draws. Said by whichever backend decides.
static RENDERER: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Why the bare screen is not drawn by a GPU, when it is not.
static PROBLEM: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// The screen is drawn by the CPU, because of `reason`: kept for
/// [`graphics_get_renderer_problem`], and said on stderr, where a display
/// server's log has it. Said the same way by every backend: a problem on a
/// desktop is one too, and a program running there is how most of them are
/// found.
pub(crate) fn set_problem(reason: &str) {
    eprintln!("shine: drawing on the CPU: {reason}");
    *PROBLEM.lock().unwrap_or_else(|e| e.into_inner()) = reason.to_string();
}

/// `Graphics.getRendererProblem()` — why the screen is drawn by the
/// processor and not a graphics chip: what the driver said, which step of
/// starting OpenGL failed, or the setting that turned the GPU off
/// ([`turned_off`]). "" when a chip draws, on the bare screen and in a
/// window on a desktop alike.
#[saule_sdk::saule_export(class = "Graphics", name = "getRendererProblem")]
fn graphics_get_renderer_problem() -> String {
    PROBLEM.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn set_renderer(description: &str) {
    *RENDERER.lock().unwrap_or_else(|e| e.into_inner()) = description.to_string();
}

/// `Graphics.getRenderer()` — the graphics chip this window is drawn by,
/// as it names itself ("OpenGL ES 3.2 Mesa · Mesa Intel(R) HD Graphics
/// 530 (SKL GT2)"), or "" when the processor does the drawing: there is
/// no chip, no driver for it, only a software OpenGL, or a chip that
/// cannot run Shine's shaders. A program that can do without something
/// costly (a blur that moves, a picture resized every frame) asks this.
#[saule_sdk::saule_export(class = "Graphics", name = "getRenderer")]
fn graphics_get_renderer() -> String {
    // What the renderer is drawing on now; before there is a window to
    // ask, what the bare screen said as it opened.
    match crate::state::draw(|gfx| gfx.gpu.as_ref().map(|gpu| gpu.dev.description.clone())) {
        Ok(drawn) => drawn.unwrap_or_default(),
        Err(_) => RENDERER.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

pub(crate) fn drawing_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| wanted() && std::env::var_os("SHINE_GPU_DRAW").is_none_or(|v| v != "0"))
}

/// Whether drawing on the GPU was asked for outright (`SHINE_GPU_DRAW=1`),
/// whatever the GPU turns out to be.
pub(crate) fn drawing_forced() -> bool {
    std::env::var_os("SHINE_GPU_DRAW").is_some_and(|v| v == "1")
}

/// Intel's graphics chips up to the third generation (the 8xx, 915, 945,
/// G33 and Atom "Pineview" families: GMA 900 to 3150), by PCI device id.
/// Their OpenGL stops at ES 2 with a few dozen instructions a shader, and
/// its driver is the least exercised Mesa has. Apps draw on one on trial
/// ([`trial`]): on a GMA 3150, the one such chip tried, no app stayed
/// open the first time the GPU was their default.
const OLD_INTEL: [u16; 21] = [
    0x3577, 0x2562, 0x3582, 0x358e, 0x2572, 0x2582, 0x258a, 0x2592, 0x2772, 0x27a2, 0x27ae,
    0x29b2, 0x29c2, 0x29d2, 0xa001, 0xa011, 0x2776, 0x27a6, 0x2782, 0x2792, 0xa002,
];

/// Whether small pictures are drawn among the shapes of a batch, from the
/// atlas of pictures (`Renderer::gpu_blit_batched`), or each in a draw of
/// its own. Not on Intel's third generation (Mesa's `i915`): there a
/// picture drawn so for the first time into a canvas (a window manager's
/// Dock, as it slides in) came out black, and stayed black wherever it was
/// drawn after, which nothing on another chip has shown. `SHINE_GPU_PICTURES`
/// `0` or `1` says which, on any chip.
pub(crate) fn batches_pictures(dev: &Device) -> bool {
    match std::env::var("SHINE_GPU_PICTURES").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => !dev.description.contains(" i915 "),
    }
}

/// Whether rounded rectangles in a flat colour are drawn among the shapes
/// of a batch, their measures carried by its vertices, or each in a draw of
/// its own. On WSL's D3D12 driver, where a draw that ends a batch costs a
/// third of a millisecond: a hundred buttons were 30 ms, and are one draw.
/// On Mesa's software renderer it is under half the time too. Not elsewhere,
/// where it has not been measured: a draw is cheap on a chip with its own
/// driver, and a run's plain rectangles pay for the longer shader.
/// `SHINE_GPU_ROUNDS` `0` or `1` says which, on any chip.
pub(crate) fn batches_rounds(description: &str) -> bool {
    match std::env::var("SHINE_GPU_ROUNDS").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => description.contains("D3D12") || software_renderer(description),
    }
}

/// Whether a chip with these PCI ids is one of [`OLD_INTEL`].
pub(crate) fn old_intel(vendor: u16, device: u16) -> bool {
    vendor == 0x8086 && OLD_INTEL.contains(&device)
}

/// Whether an app inside a display server draws on the GPU on trial
/// ([`trial`]): on a machine whose graphics chip is an old Intel one (see
/// [`OLD_INTEL`]), or when `SHINE_GPU_TRIAL=1` says so of any chip, which
/// is how the trial itself is tried. `SHINE_GPU_DRAW=1` asks for the GPU
/// outright, with no trial.
#[cfg(target_os = "linux")]
pub(crate) fn headless_on_trial() -> bool {
    if drawing_forced() {
        return false;
    }
    if std::env::var_os("SHINE_GPU_TRIAL").is_some_and(|v| v == "1") {
        return true;
    }
    let Ok(devices) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return false;
    };
    let hex = |text: String| u16::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok();
    for entry in devices.flatten() {
        let read = |file: &str| std::fs::read_to_string(entry.path().join(file)).unwrap_or_default();
        if !read("class").trim().starts_with("0x03") {
            continue;
        }
        if let (Some(vendor), Some(device)) = (hex(read("vendor")), hex(read("device")))
            && old_intel(vendor, device)
        {
            return true;
        }
    }
    false
}

/// Whether the programs a display server shows were told to draw on the
/// CPU while it draws on the GPU itself (`SHINE_APP_GPU=0`): the way out
/// for a chip whose driver runs the desktop and not what is in it.
#[cfg(target_os = "linux")]
pub(crate) fn apps_kept_off() -> bool {
    std::env::var_os("SHINE_APP_GPU").is_some_and(|v| v == "0")
}

/// Have the programs this one starts draw on the CPU: what a display
/// server says when it has no GPU to draw on itself, so that each app
/// does not go looking for one (and find Mesa's software renderer, or a
/// driver that does not work). An environment that already says which
/// way to draw is left as it is.
#[cfg(target_os = "linux")]
pub(crate) fn children_draw_on_cpu() {
    if std::env::var_os("SHINE_GPU_DRAW").is_none() {
        // SAFETY: set as the console opens, on the thread that draws,
        // before the program has started anything of its own; nothing
        // else in Shine writes the environment then.
        unsafe { std::env::set_var("SHINE_GPU_DRAW", "0") };
    }
}

/// Hand back to the system what a GPU that was tried and let go of (see
/// `end_display`) leaves free in this program's heap. The C library keeps
/// freed memory for later: after Mesa's software renderer was refused,
/// some 60 MB of it, in a program that may never allocate that much again.
#[cfg(target_os = "linux")]
pub(crate) fn give_back_memory() {
    // SAFETY: a plain glibc call; it only returns pages that are free.
    unsafe { libc::malloc_trim(0) };
}

/// Whether the OpenGL a device described as `description` gives is Mesa
/// drawing on the CPU (softpipe, llvmpipe), which is what a machine gets
/// whose chip has no driver. It runs every shader a pixel at a time and is
/// far slower than Shine's own CPU drawing: a blur across the screen takes
/// seconds, not milliseconds.
pub(crate) fn software_renderer(description: &str) -> bool {
    let name = description.to_ascii_lowercase();
    ["softpipe", "llvmpipe", "swrast", "software rasterizer"]
        .iter()
        .any(|software| name.contains(software))
}

/// Whether the OpenGL a device described as `description` gives is Mesa's
/// D3D12 driver: WSL's way to a Windows machine's GPU. It draws a window
/// on a Windows desktop, but a program drawing for a display server (with
/// no window of its own) hangs in it for good, inside a drawing call,
/// waiting on its driver thread: Task Manager in a nested window manager
/// never showed its first frame, on an AMD Radeon RX 6700 XT.
pub(crate) fn hangs_without_window(description: &str) -> bool {
    description.contains("D3D12")
}

/// A pixel rectangle `x0..x1` × `y0..y1` of a target, rows counted from the
/// top as the CPU counts them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clip {
    pub(crate) x0: usize,
    pub(crate) y0: usize,
    pub(crate) x1: usize,
    pub(crate) y1: usize,
}

impl Clip {
    pub(crate) fn apply(&self, gl: &glow::Context) {
        // SAFETY: GL calls on the current context. Target textures aren't
        // flipped, so the scissor's rows are the CPU's.
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                self.x0 as i32,
                self.y0 as i32,
                self.x1.saturating_sub(self.x0) as i32,
                self.y1.saturating_sub(self.y0) as i32,
            );
        }
    }
}

/// One image region drawn onto a target, as `raster::blit_surface_sub` draws
/// it with the alpha blend mode.
pub(crate) struct Blit {
    /// The region of the source: its corner and its size, in pixels.
    pub(crate) sub: (f64, f64, f64, f64),
    /// Region space to the target's pixels.
    pub(crate) xform: Transform,
    /// The paint colour, straight RGBA: the image is multiplied by it.
    pub(crate) tint: [f32; 4],
    pub(crate) corner_radius: f64,
    pub(crate) linear: bool,
    pub(crate) clip: Clip,
    /// Whether the shader decides which pixels are inside the region: not
    /// when `clip` already holds exactly those (see `render::mirror`).
    pub(crate) check_inside: bool,
    /// The source's alpha bytes mean nothing: a window's frame, uploaded
    /// as it came (see `Renderer::upload_opaque`). Read as opaque.
    pub(crate) opaque: bool,
    pub(crate) blend: BlendMode,
}

/// Whether `blend` can be drawn on the GPU. All of them can, but replace
/// only where every pixel is fully covered: its partial cover (a rounded
/// corner) is a mix the blend stage has no factor for.
pub(crate) fn can_blend(blend: BlendMode, corner_radius: f64) -> bool {
    blend != BlendMode::Replace || corner_radius <= 0.0
}

/// The blend stage for one of the CPU's blend modes (`Surface::blend`), with
/// what the blit shader outputs for it:
///
/// - alpha: `s·a + d·(1 − a)`, and alpha `a + da·(1 − a)`;
/// - add, subtract: `d ± s·a`, alpha unchanged;
/// - multiply: `d · (s·a + 1 − a)` for colour and alpha alike, the shader
///   giving the factor;
/// - screen: `s·a + d·(1 − s·a)`, the shader giving `s·a`;
/// - replace: the source as it is, no blending.
fn blend_state(gl: &glow::Context, blend: BlendMode) {
    // SAFETY: GL calls on the current context.
    unsafe {
        if blend == BlendMode::Replace {
            gl.disable(glow::BLEND);
            return;
        }
        gl.enable(glow::BLEND);
        let (rgb_eq, rgb_src, rgb_dst, a_src, a_dst) = match blend {
            BlendMode::Alpha => (
                glow::FUNC_ADD,
                glow::SRC_ALPHA,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            ),
            BlendMode::Add => (glow::FUNC_ADD, glow::SRC_ALPHA, glow::ONE, glow::ZERO, glow::ONE),
            BlendMode::Subtract => (
                glow::FUNC_REVERSE_SUBTRACT,
                glow::SRC_ALPHA,
                glow::ONE,
                glow::ZERO,
                glow::ONE,
            ),
            BlendMode::Multiply => {
                (glow::FUNC_ADD, glow::ZERO, glow::SRC_COLOR, glow::ZERO, glow::SRC_ALPHA)
            }
            BlendMode::Screen => (
                glow::FUNC_ADD,
                glow::ONE,
                glow::ONE_MINUS_SRC_COLOR,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            ),
            BlendMode::Premultiplied => (
                glow::FUNC_ADD,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            ),
            // Destination-out: what is there, kept as much as the paint is
            // see-through.
            BlendMode::Erase => (
                glow::FUNC_ADD,
                glow::ZERO,
                glow::ONE_MINUS_SRC_ALPHA,
                glow::ZERO,
                glow::ONE_MINUS_SRC_ALPHA,
            ),
            BlendMode::Replace => unreachable!("handled above"),
        };
        gl.blend_equation_separate(rgb_eq, glow::FUNC_ADD);
        gl.blend_func_separate(rgb_src, rgb_dst, a_src, a_dst);
    }
}

/// Draw `blit` of `src` onto `dst`, blending over what is there. `false`,
/// with nothing drawn, on a GPU that cannot run the shader this one needs.
///
/// An image with rounded corners, square to the target, is drawn in
/// pieces: its four corners by the shader that works out how much of each
/// pixel the curve leaves, the rest (nearly all of a window) by one that
/// does not. That shader is 38 instructions a pixel on Intel's third
/// generation, which runs them all, and a window manager draws every
/// window with it on every frame.
pub(crate) fn blit(dst: &Texture, src: &Texture, blit: &Blit) -> bool {
    let (sx, sy, sw, sh) = blit.sub;
    let t = &blit.xform;
    let radius = blit.corner_radius.min(sw / 2.0).min(sh / 2.0).max(0.0);
    let square = !blit.check_inside && t.b == 0.0 && t.c == 0.0;
    // Read where nothing has to keep it inside the region (see
    // `BlitKey::simple`): the whole image, smoothly, where the texture's own
    // clamping does; or any part of one at its own size on whole pixels,
    // where every pixel reads the middle of a texel of the region. That is
    // how a window manager draws a window: a part of the buffer the app
    // drew it in, which is larger than the window.
    let whole = sx == 0.0 && sy == 0.0 && sw == src.w as f64 && sh == src.h as f64;
    let at_its_size = t.a == 1.0
        && t.d == 1.0
        && t.tx.fract() == 0.0
        && t.ty.fract() == 0.0
        && sx.fract() == 0.0
        && sy.fract() == 0.0;
    let simple = square && ((whole && blit.linear) || at_its_size);
    if radius > 0.0
        && square
        && t.a > 0.0
        && t.d > 0.0
        && let Some(pieces) = rounded_pieces(t, sw, sh, radius, blit.clip)
    {
        for (clip, corner) in pieces {
            if !blit_part(dst, src, blit, clip, corner, simple && !corner) {
                return false;
            }
        }
        return true;
    }
    blit_part(dst, src, blit, blit.clip, radius > 0.0, simple && radius <= 0.0)
}

/// The pixels of a region drawn square to the target through `t` (`w` ×
/// `h` of it), with corners of `radius`, in the pieces [`blit`] draws:
/// each piece's pixels within `clip`, and whether it is a corner. `None`
/// when the corners meet, and it is drawn whole.
///
/// A pixel outside the corners has its middle past the curve on one side
/// at least, and the rounded shader covers it whole: so the pieces between
/// the corners are the same pixels drawn the same, without the curve.
fn rounded_pieces(t: &Transform, w: f64, h: f64, radius: f64, clip: Clip) -> Option<Vec<(Clip, bool)>> {
    let (left, top) = (t.tx, t.ty);
    let (right, bottom) = (t.tx + t.a * w, t.ty + t.d * h);
    let (across, down) = (radius * t.a, radius * t.d);
    let (x0, y0, x1, y1) = (left.floor(), top.floor(), right.ceil(), bottom.ceil());
    let (l, r) = ((left + across).ceil(), (right - across).floor());
    let (tp, b) = ((top + down).ceil(), (bottom - down).floor());
    if !(x0 <= l && l <= r && r <= x1 && y0 <= tp && tp <= b && b <= y1) {
        return None;
    }
    let part = |px0: f64, py0: f64, px1: f64, py1: f64| -> Option<Clip> {
        let fit = |v: f64, lo: usize, hi: usize| (v.max(0.0) as usize).clamp(lo, hi);
        let piece = Clip {
            x0: fit(px0, clip.x0, clip.x1),
            y0: fit(py0, clip.y0, clip.y1),
            x1: fit(px1, clip.x0, clip.x1),
            y1: fit(py1, clip.y0, clip.y1),
        };
        (piece.x0 < piece.x1 && piece.y0 < piece.y1).then_some(piece)
    };
    let pieces = [
        (part(l, y0, r, y1), false),
        (part(x0, tp, l, b), false),
        (part(r, tp, x1, b), false),
        (part(x0, y0, l, tp), true),
        (part(r, y0, x1, tp), true),
        (part(x0, b, l, y1), true),
        (part(r, b, x1, y1), true),
    ];
    Some(pieces.into_iter().filter_map(|(piece, corner)| Some((piece?, corner))).collect())
}

/// Draw the pixels `clip` holds of `blit`, its corners rounded or not, with
/// the plain shader or the general one.
fn blit_part(dst: &Texture, src: &Texture, blit: &Blit, clip: Clip, rounded: bool, simple: bool) -> bool {
    let dev = &dst.dev;
    let gl = &dev.gl;
    let (sx, sy, sw, sh) = blit.sub;
    let t = &blit.xform;
    let radius = blit.corner_radius.min(sw / 2.0).min(sh / 2.0).max(0.0);
    let Some(p) = dev.blit_program(BlitKey {
        mode: shader_mode(blit.blend),
        check_inside: blit.check_inside,
        rounded,
        nearest: !blit.linear && !simple,
        opaque: blit.opaque,
        simple,
    }) else {
        return false;
    };
    dst.bind_target();
    clip.apply(gl);
    blend_state(gl, blit.blend);
    // SAFETY: GL calls on the device's current context.
    unsafe {
        gl.use_program(Some(p.program));
        gl.uniform_2_f32(p.target.as_ref(), dst.w as f32, dst.h as f32);
        gl.uniform_2_f32(p.size.as_ref(), sw as f32, sh as f32);
        // A device pixel in region units, along the region's shorter-scaled
        // axis: what the quad is grown by (see `BlitProgram`).
        let scale = t.a.hypot(t.b).min(t.c.hypot(t.d));
        let pad = if scale > 1e-9 { (1.0 / scale).min(1e6) } else { 0.0 };
        gl.uniform_1_f32(p.pad.as_ref(), pad as f32 + 0.5);
        gl.uniform_3_f32(p.row0.as_ref(), t.a as f32, t.c as f32, t.tx as f32);
        gl.uniform_3_f32(p.row1.as_ref(), t.b as f32, t.d as f32, t.ty as f32);
        gl.uniform_2_f32(p.texture_size.as_ref(), src.w as f32, src.h as f32);
        gl.uniform_4_f32(p.sub.as_ref(), sx as f32, sy as f32, sw as f32, sh as f32);
        gl.uniform_4_f32(
            p.uv_map.as_ref(),
            sx as f32,
            sy as f32,
            1.0 / src.w as f32,
            1.0 / src.h as f32,
        );
        // Red and blue swapped, as the textures hold them (see `program`).
        let [r, g, b, a] = blit.tint;
        gl.uniform_4_f32(p.tint.as_ref(), b, g, r, a);
        gl.uniform_1_f32(p.radius.as_ref(), radius as f32);
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(src.texture));
        dev.bind_quad();
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
    }
    true
}

/// The mode a shape or glyph shader is compiled with: what an image's is
/// (`program::shader_mode`), but a colour has nothing weighed in it
/// already, so replace and premultiplied are given the same as screen:
/// the colour times how much of it.
fn fill_mode(blend: BlendMode) -> u8 {
    match shader_mode(blend) {
        0 => 0,
        3 => 3,
        _ => 4,
    }
}

/// Where a shape's coverage comes from (see `ShapeProgram`).
pub(crate) enum Cover<'a> {
    /// An axis-aligned rectangle, already cut to the scissor, in device
    /// pixels: `(x0, y0, x1, y1)`.
    Rect(f64, f64, f64, f64),
    /// The CPU's coverage, one byte a pixel, for the box at `origin` of
    /// `size` pixels.
    Mask {
        origin: (usize, usize),
        size: (usize, usize),
        bytes: &'a [u8],
    },
    /// Coverage kept in the shape atlas, at `corner` there, for the box at
    /// `origin` (see [`keep_shape`]), which may lie partly off the target:
    /// the area filled is what cuts it.
    Kept {
        origin: (i64, i64),
        corner: (usize, usize),
    },
    /// A rectangle with rounded corners, its coverage worked out by the
    /// GPU from its measures as the CPU works it out (`raster::fill_round`).
    Round(crate::raster::Round),
    /// Any outline, its coverage worked out by the GPU from its edges as
    /// the CPU's filler works it out: `edges` from the pixel `origin`, each
    /// (x at its top, top, across a pixel down, height, less than 0 going
    /// up), `Device::most_edges` at most; `clip` the scissor's left and
    /// right, from `origin` too.
    Edges {
        edges: &'a [[f32; 4]],
        origin: (f32, f32),
        clip: (f32, f32),
    },
}

/// The middle of the first texel of the shape atlas's row of every
/// coverage, nothing to all (256 texels, `n` covering `n` of 255), in
/// texels: what each piece of a rectangle reads its coverage from (see
/// [`fill`]). Kept there like any shape, and put back when the atlas is
/// made anew.
fn coverage_row(dev: &Device) -> Option<(f32, f32)> {
    const ROW: GlyphKey = (u64::MAX, '\u{0}');
    let (x, y) = match kept_shape(dev, ROW) {
        Some(at) => at,
        None => {
            let levels: Vec<u8> = (0..=255).collect();
            keep_shape(dev, ROW, &levels, 256, 1)?
        }
    };
    Some((x as f32 + 0.5, y as f32 + 0.5))
}

/// An axis-aligned rectangle (`rect`, in device pixels, already cut to
/// the scissor) cut into the pieces of `area` (its pixel box) that are each
/// covered by the same amount, as `fill_axis_aligned_rect` covers them:
/// the part across a pixel that is inside, times how many of four rows
/// down the pixel are inside. That is whole for all but the columns and
/// rows its edges cross, so a rectangle on whole pixels is one piece, and
/// one with every edge between pixels is nine. Without `antialias` a pixel
/// is in or out by half. Each piece is pushed as its box and its cover.
pub(crate) fn rect_pieces(
    rect: (f64, f64, f64, f64),
    area: Clip,
    antialias: bool,
    out: &mut Vec<(usize, usize, usize, usize, f32)>,
) {
    let (rx0, ry0, rx1, ry1) = rect;
    let across = |px: f64| (px + 1.0).min(rx1) - px.max(rx0);
    let across = |px: f64| across(px).clamp(0.0, 1.0);
    let down = |py: f64| {
        (0..4).filter(|s| {
            let at = py + (f64::from(*s) + 0.5) / 4.0;
            at >= ry0 && at < ry1
        })
        .count() as f64
            / 4.0
    };
    let columns = runs(area.x0, area.x1, rx0, rx1, across);
    let rows = runs(area.y0, area.y1, ry0, ry1, down);
    for &(y0, y1, vertical) in &rows {
        for &(x0, x1, horizontal) in &columns {
            let mut cover = horizontal * vertical;
            if !antialias {
                cover = if cover >= 0.5 { 1.0 } else { 0.0 };
            }
            if cover > 0.0 {
                out.push((x0, y0, x1, y1, cover as f32));
            }
        }
    }
}

/// The pixels `lo..hi` of a row or a column a shape from `r0` to `r1`
/// crosses, in runs of the same `value`: one pixel for each edge, and
/// whatever lies between them and around them.
fn runs(lo: usize, hi: usize, r0: f64, r1: f64, value: impl Fn(f64) -> f64) -> Vec<(usize, usize, f64)> {
    let (a, b) = (r0.floor(), r1.floor());
    let mut at: Vec<usize> = [lo as f64, a, a + 1.0, b, b + 1.0, hi as f64]
        .iter()
        .map(|&v| v.clamp(lo as f64, hi as f64) as usize)
        .collect();
    at.sort_unstable();
    at.dedup();
    at.windows(2).map(|w| (w[0], w[1], value(w[0] as f64))).filter(|r| r.2 > 0.0).collect()
}

/// Where the shape atlas holds `key`'s coverage, if it does.
pub(crate) fn kept_shape(dev: &Device, key: GlyphKey) -> Option<(usize, usize)> {
    dev.shapes.borrow().get(key)
}

/// Keep a shape's coverage (`w` × `h` bytes) in the shape atlas under
/// `key`; where it went, or `None` for one too large to keep.
pub(crate) fn keep_shape(
    dev: &Device,
    key: GlyphKey,
    mask: &[u8],
    w: usize,
    h: usize,
) -> Option<(usize, usize)> {
    // Shapes waiting in the batch point into the shape atlas: if it has to
    // be made anew for this one, they are drawn first. Otherwise this one
    // goes in beside them, and they wait on.
    if !dev.shapes.borrow().has_room(w, h) {
        batch::flush(dev);
    }
    dev.shapes
        .borrow_mut()
        .place(&dev.gl, key, mask, w, h)
        .map(|(at, _)| at)
}

/// Where the atlas of pictures holds `key`'s, if it does.
pub(crate) fn kept_picture(dev: &Device, key: GlyphKey) -> Option<(usize, usize)> {
    dev.pictures.borrow().get(key)
}

/// Keep a picture (`w` × `h` texels, four bytes each, as a texture holds
/// them) in the atlas of pictures under `key`; where it went, or `None`
/// for one too large to keep. As [`keep_shape`]: pictures waiting in the
/// batch are drawn first if the atlas has to be made anew for this one.
pub(crate) fn keep_picture(
    dev: &Device,
    key: GlyphKey,
    texels: &[u8],
    w: usize,
    h: usize,
) -> Option<(usize, usize)> {
    if !dev.pictures.borrow().has_room(w, h) {
        batch::flush(dev);
    }
    dev.pictures
        .borrow_mut()
        .place(&dev.gl, key, texels, w, h)
        .map(|(at, _)| at)
}

/// Add a picture already in the atlas of pictures to the batch: the
/// pixels `area` of `dst`, each reading the atlas at `u + (x - x0) · du`
/// (likewise down), tinted with `tint`, blended as alpha.
pub(crate) fn picture(dst: &Texture, area: Clip, tint: [f32; 4], u: f32, v: f32, du: f32, dv: f32) -> bool {
    let quad = batch::Quad {
        area: (area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32),
        colour: tint,
        texels: batch::Texels::Picture { u, v, du, dv },
        hard: None,
    };
    batch::add(dst, BlendMode::Alpha, &quad)
}

/// A shape filled onto a target, as `raster::fill_paths_with` fills it.
pub(crate) struct Fill {
    /// Straight RGBA, when there is no gradient.
    pub(crate) colour: [f32; 4],
    pub(crate) gradient: Option<Gradient>,
    pub(crate) antialias: bool,
    pub(crate) blend: BlendMode,
    /// The pixels to fill: the shape's box, within the scissor.
    pub(crate) area: Clip,
}

/// Whether a fill in `blend` can be drawn on the GPU: every mode but
/// replace, whose partial cover is a mix the blend stage has no factor for.
pub(crate) fn can_fill(blend: BlendMode) -> bool {
    blend != BlendMode::Replace
}

/// Fill `cover` onto `dst` with `fill`'s paint. A rectangle or a kept
/// shape in a flat colour joins the batch (see `batch`), and a rounded one
/// where that is the quicker way ([`batches_rounds`]); the rest are drawn
/// at once. `false`, with nothing drawn, on a GPU that cannot run the
/// shader this one needs.
pub(crate) fn fill(dst: &Texture, fill: &Fill, cover: Cover) -> bool {
    if fill.gradient.is_none() {
        let Clip { x0, y0, x1, y1 } = fill.area;
        match &cover {
            // In pieces, each of one coverage (see `rect_pieces`), which is
            // read from the atlas's row of every coverage there is.
            Cover::Rect(rx0, ry0, rx1, ry1) => {
                let Some((u, v)) = coverage_row(&dst.dev) else {
                    return false;
                };
                let mut pieces = Vec::new();
                rect_pieces((*rx0, *ry0, *rx1, *ry1), fill.area, fill.antialias, &mut pieces);
                for (px0, py0, px1, py1, cover) in pieces {
                    let level = crate::raster::cov8(cover);
                    let quad = batch::Quad {
                        area: (px0 as f32, py0 as f32, px1 as f32, py1 as f32),
                        colour: fill.colour,
                        texels: batch::Texels::One(u + level as f32, v),
                        // Read hard, a whole texel is all of it still; a
                        // part of one would be none.
                        hard: (level < 255).then_some(false),
                    };
                    if !batch::add(dst, fill.blend, &quad) {
                        return false;
                    }
                }
                return true;
            }
            Cover::Kept { origin, corner } => {
                let quad = batch::Quad {
                    area: (x0 as f32, y0 as f32, x1 as f32, y1 as f32),
                    colour: fill.colour,
                    texels: batch::Texels::From(
                        corner.0 as f32 + (x0 as i64 - origin.0) as f32,
                        corner.1 as f32 + (y0 as i64 - origin.1) as f32,
                    ),
                    hard: Some(!fill.antialias),
                };
                return batch::add(dst, fill.blend, &quad);
            }
            Cover::Mask { .. } | Cover::Round(_) | Cover::Edges { .. } => {}
        }
    }
    let dev = &dst.dev;
    let gl = &dev.gl;
    if let (Cover::Round(round), None, true) = (&cover, &fill.gradient, dev.batch_rounds) {
        let Clip { x0, y0, x1, y1 } = fill.area;
        let quad = batch::Quad {
            area: (x0 as f32, y0 as f32, x1 as f32, y1 as f32),
            colour: fill.colour,
            texels: batch::Texels::Round(round_edges(round)),
            hard: Some(!fill.antialias),
        };
        if batch::add(dst, fill.blend, &quad) {
            return true;
        }
    }
    let Some(p) = dev.shape_program(ShapeKey {
        mode: fill_mode(fill.blend),
        from_mask: !matches!(cover, Cover::Rect(..) | Cover::Round(_) | Cover::Edges { .. }),
        hard: !fill.antialias,
        round: match cover {
            Cover::Round(round) if round.line > 0.0 => 2,
            Cover::Round(_) => 1,
            _ => 0,
        },
        gradient: match fill.gradient.as_ref().map(|gradient| gradient.kind) {
            None => 0,
            Some(GradientKind::Linear { .. }) => 1,
            Some(GradientKind::Radial { .. }) => 2,
        },
        edges: matches!(cover, Cover::Edges { .. }),
    }) else {
        return false;
    };
    dst.bind_target();
    fill.area.apply(gl);
    blend_state(gl, fill.blend);
    // SAFETY: GL calls on the device's current context.
    unsafe {
        gl.use_program(Some(p.program));
        gl.uniform_2_f32(p.target.as_ref(), dst.w as f32, dst.h as f32);
        let Clip { x0, y0, x1, y1 } = fill.area;
        gl.uniform_4_f32(p.area.as_ref(), x0 as f32, y0 as f32, x1 as f32, y1 as f32);
        let swap = |c: [f32; 4]| [c[2], c[1], c[0], c[3]];
        let [r, g, b, a] = swap(fill.colour);
        gl.uniform_4_f32(p.colour.as_ref(), r, g, b, a);
        if let Some(gradient) = &fill.gradient {
            // Where along it a pixel is, with the dividing done here (see
            // the shader): nowhere along a line with no length, at the
            // end of a circle with no radius, as the CPU has them.
            let ramp = match gradient.kind {
                GradientKind::Linear { x0, y0, x1, y1 } => {
                    let (ax, ay) = (x1 - x0, y1 - y0);
                    let length2 = ax * ax + ay * ay;
                    if length2 <= 1e-12 {
                        [0.0; 4]
                    } else {
                        let (gx, gy) = (ax / length2, ay / length2);
                        [gx, gy, -(x0 * gx + y0 * gy), 0.0]
                    }
                }
                GradientKind::Radial { cx, cy, radius } if radius.abs() <= 1e-12 => {
                    [cx, cy, 0.0, 1.0]
                }
                GradientKind::Radial { cx, cy, radius } => [cx, cy, 1.0 / radius, 0.0],
            };
            let [a, b, c, d] = ramp.map(|v| v as f32);
            gl.uniform_4_f32(p.ramp.as_ref(), a, b, c, d);
            // Eight stops, the last one there is standing in for the ones
            // there are not; and for each, one over how far it is from
            // the stop before: all of the way at once for two stops in
            // one place, none of it for a stop that is not there.
            let stops = gradient.stops();
            let mut colours = [0.0f32; 32];
            let mut at = [0.0f32; 8];
            let mut scale = [0.0f32; 8];
            for i in 0..8 {
                let stop = &stops[i.min(stops.len().saturating_sub(1))];
                colours[i * 4..i * 4 + 4].copy_from_slice(&swap(stop.color));
                at[i] = stop.at;
                if i >= 1 && i < stops.len() {
                    let span = at[i] - at[i - 1];
                    scale[i] = if span <= 1.192_092_9e-7 { 1e9 } else { 1.0 / span };
                }
            }
            gl.uniform_4_f32_slice(p.stop_colour.as_ref(), &colours);
            gl.uniform_1_f32_slice(p.stop_at.as_ref(), &at);
            gl.uniform_1_f32_slice(p.stop_scale.as_ref(), &scale);
        }
        match cover {
            Cover::Rect(rx0, ry0, rx1, ry1) => {
                gl.uniform_4_f32(p.rect.as_ref(), rx0 as f32, ry0 as f32, rx1 as f32, ry1 as f32);
            }
            Cover::Mask {
                origin,
                size,
                bytes,
            } => {
                let (cw, ch) = upload_mask(dev, size, bytes);
                gl.uniform_2_f32(p.mask_origin.as_ref(), origin.0 as f32, origin.1 as f32);
                gl.uniform_2_f32(p.mask_corner.as_ref(), 0.0, 0.0);
                gl.uniform_2_f32(p.mask_scale.as_ref(), 1.0 / cw as f32, 1.0 / ch as f32);
            }
            Cover::Round(round) => {
                let u = round_uniforms(&round);
                gl.uniform_4_f32_slice(p.round_rows.as_ref(), &u[0]);
                gl.uniform_4_f32_slice(p.round_across.as_ref(), &u[1]);
                gl.uniform_4_f32_slice(p.round_outer.as_ref(), &u[2]);
                gl.uniform_4_f32_slice(p.round_inner.as_ref(), &u[3]);
            }
            Cover::Edges { edges, origin, clip } => {
                let flat: &[f32] = edges.as_flattened();
                gl.uniform_4_f32_slice(p.edges.as_ref(), flat);
                gl.uniform_1_i32(p.edge_count.as_ref(), edges.len() as i32);
                gl.uniform_2_f32(p.edge_origin.as_ref(), origin.0, origin.1);
                gl.uniform_2_f32(p.edge_clip.as_ref(), clip.0, clip.1);
            }
            Cover::Kept { origin, corner } => {
                dev.shapes.borrow_mut().commit(gl);
                let shapes = dev.shapes.borrow();
                gl.active_texture(glow::TEXTURE1);
                gl.bind_texture(glow::TEXTURE_2D, Some(shapes.texture));
                let size = shapes.size as f32;
                gl.uniform_2_f32(p.mask_origin.as_ref(), origin.0 as f32, origin.1 as f32);
                gl.uniform_2_f32(p.mask_corner.as_ref(), corner.0 as f32, corner.1 as f32);
                gl.uniform_2_f32(p.mask_scale.as_ref(), 1.0 / size, 1.0 / size);
            }
        }
        dev.bind_quad();
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        if dev.wait_on_fills {
            gl.finish();
        }
        gl.active_texture(glow::TEXTURE0);
    }
    true
}

/// A rounded rectangle's two edges, as the shaders take them (see
/// `ShapeProgram`'s `across`): everything about the shape that does not
/// change from pixel to pixel, worked out once.
#[derive(Clone, Copy)]
pub(crate) struct RoundEdges {
    pub(crate) centre: (f64, f64),
    /// How far down from the centre each edge reaches: below 0 where there
    /// is no inner one.
    pub(crate) outer_down: f32,
    pub(crate) inner_down: f32,
    pub(crate) outer: [f32; 4],
    pub(crate) inner: [f32; 4],
}

fn round_edges(round: &crate::raster::Round) -> RoundEdges {
    let grow = round.line * 0.5;
    // An edge grown by `grow` all round: how far down it reaches (below 0
    // where it has no size), and across, as `raster::Round::reach` has it.
    let edge = |grow: f64| {
        let (hx, hy) = (round.half.0 + grow, round.half.1 + grow);
        if hx <= 1e-4 || hy <= 1e-4 {
            return (-1.0, [0.0; 4]);
        }
        let rx = (round.radii.0 + grow).clamp(0.0, hx);
        let ry = (round.radii.1 + grow).clamp(0.0, hy);
        let into = 1.0 / ry.max(1e-4);
        (hy as f32, [(hx - rx) as f32, rx as f32, into as f32, ((hy - ry) * into) as f32])
    };
    let (outer_down, outer) = edge(grow);
    let (inner_down, inner) = if round.line > 0.0 { edge(-grow) } else { (-1.0, [0.0; 4]) };
    RoundEdges { centre: round.centre, outer_down, inner_down, outer, inner }
}

/// The shape shader's uniforms for `round`: the sub-rows and the pixel's
/// middle from the centre, how far down each edge reaches, and each edge's
/// measures.
fn round_uniforms(round: &crate::raster::Round) -> [[f32; 4]; 4] {
    let RoundEdges { centre: (cx, cy), outer_down, inner_down, outer, inner } = round_edges(round);
    let rows = [0.125, 0.375, 0.625, 0.875].map(|s: f64| (s - cy) as f32);
    [rows, [(0.5 - cx) as f32, outer_down, inner_down, 0.0], outer, inner]
}

/// Put a coverage mask in the device's mask texture, at its corner, and
/// leave it bound on unit 1. Returns the texture's size, which only grows
/// (to the next power of two), so a frame of shapes reuses one texture.
fn upload_mask(dev: &Device, (w, h): (usize, usize), bytes: &[u8]) -> (usize, usize) {
    let gl = &dev.gl;
    // SAFETY: GL calls on the device's current context; `bytes` holds
    // `w * h` coverage values (`raster::coverage_mask` sized it).
    unsafe {
        gl.active_texture(glow::TEXTURE1);
        let (texture, cw, ch) = match dev.mask.get() {
            Some((texture, cw, ch)) if cw >= w && ch >= h => (texture, cw, ch),
            old => {
                if let Some((texture, _, _)) = old {
                    gl.delete_texture(texture);
                }
                let (cw, ch) = (
                    w.next_power_of_two().max(old.map_or(0, |o| o.1)),
                    h.next_power_of_two().max(old.map_or(0, |o| o.2)),
                );
                let texture = gl.create_texture().expect("a texture is always available");
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                for (name, value) in [
                    (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                    (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                    (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                    (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                ] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
                }
                let (internal, format) = one_channel(gl);
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    internal,
                    cw as i32,
                    ch as i32,
                    0,
                    format,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(None),
                );
                spread_red(gl);
                dev.mask.set(Some((texture, cw, ch)));
                (texture, cw, ch)
            }
        };
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        // Fresh storage for every mask ("orphaning"): the last shape's draw
        // may not have run yet, and writing into the storage it reads would
        // make the driver wait for it. Given new storage, it doesn't.
        let (internal, format) = one_channel(gl);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal,
            cw as i32,
            ch as i32,
            0,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        hand_over(gl, w * h);
        // Rows of single bytes aren't four-aligned.
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            0,
            0,
            w as i32,
            h as i32,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&bytes[..w * h])),
        );
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        (cw, ch)
    }
}

/// One glyph to draw: which it is, its coverage (`w` × `h` bytes), and where
/// its pixels go on the target.
pub(crate) struct GlyphDraw<'a> {
    pub(crate) key: GlyphKey,
    pub(crate) mask: &'a [u8],
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) xform: Transform,
}

/// How a run of text is painted.
pub(crate) struct TextPaint {
    /// Straight RGBA.
    pub(crate) colour: [f32; 4],
    pub(crate) blend: BlendMode,
    pub(crate) linear: bool,
    pub(crate) clip: Clip,
}

/// Draw `glyphs` onto `dst`, as `raster::blit_mask` draws each: those at a
/// whole-pixel place (nearly all text) in one draw, any scaled or turned
/// one on its own, kept to the pixels the CPU would visit. `false`, having
/// drawn nothing, when a glyph is too large for the atlas.
pub(crate) fn draw_glyphs(dst: &Texture, paint: &TextPaint, glyphs: &[GlyphDraw]) -> bool {
    let dev = &dst.dev;
    let gl = &dev.gl;

    // Every glyph's place first: making room can empty the atlas, and then
    // the places taken before are gone, so the run is placed again.
    let mut places = Vec::with_capacity(glyphs.len());
    'placing: for _ in 0..2 {
        places.clear();
        let mut atlas = dev.atlas.borrow_mut();
        for g in glyphs {
            match atlas.place(gl, g.key, g.mask, g.w, g.h) {
                None => return false,
                Some((_, true)) if !places.is_empty() => continue 'placing,
                Some((at, _)) => places.push(at),
            }
        }
        break;
    }
    if places.len() != glyphs.len() {
        return false;
    }
    dev.atlas.borrow_mut().commit(gl);
    let atlas_size = dev.atlas.borrow().size as f32;
    let atlas_texture = dev.atlas.borrow().texture;

    // The shaders the run needs, before anything is changed: one for
    // glyphs at whole-pixel places, one for the scaled and turned.
    let mode = fill_mode(paint.blend);
    let Some(exact_program) = dev.glyph_program(TextKey { mode, sampling: GlyphSampling::Exact })
    else {
        return false;
    };
    let sampling = if paint.linear { GlyphSampling::Filtered } else { GlyphSampling::Nearest };
    let any_turned = glyphs.iter().any(|g| crate::raster::axis_aligned_offset(&g.xform).is_none());
    let turned_program = match any_turned {
        true => match dev.glyph_program(TextKey { mode, sampling }) {
            Some(program) => Some(program),
            None => return false,
        },
        false => None,
    };
    dst.bind_target();
    blend_state(gl, paint.blend);
    // SAFETY: GL calls on the device's current context.
    unsafe {
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(atlas_texture));
        gl.active_texture(glow::TEXTURE0);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(dev.stream));
        for (location, size, offset) in [(0, 2, 0), (1, 2, 8), (2, 4, 16)] {
            gl.enable_vertex_attrib_array(location);
            gl.vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, 32, offset);
        }
    }
    let begin = |p: &GlyphProgram| {
        // SAFETY: as above.
        unsafe {
            gl.use_program(Some(p.program));
            gl.uniform_2_f32(p.target.as_ref(), dst.w as f32, dst.h as f32);
            gl.uniform_1_f32(p.atlas_scale.as_ref(), 1.0 / atlas_size);
            let [r, g, b, a] = paint.colour;
            gl.uniform_4_f32(p.colour.as_ref(), b, g, r, a);
        }
    };

    // Whole-pixel glyphs: two triangles each, all in one draw.
    let mut exact: Vec<f32> = Vec::new();
    let mut turned = Vec::new();
    for (g, &(ax, ay)) in glyphs.iter().zip(&places) {
        let cell = [ax as f32, ay as f32, g.w as f32, g.h as f32];
        match crate::raster::axis_aligned_offset(&g.xform) {
            Some((ox, oy)) => {
                let (x0, y0) = (ox as f32, oy as f32);
                let (x1, y1) = (x0 + g.w as f32, y0 + g.h as f32);
                push_quad(
                    &mut exact,
                    [(x0, y0), (x1, y0), (x0, y1), (x1, y1)],
                    [(0.0, 0.0), (g.w as f32, 0.0), (0.0, g.h as f32), (g.w as f32, g.h as f32)],
                    cell,
                );
            }
            None => turned.push((g, cell)),
        }
    }
    if !exact.is_empty() {
        paint.clip.apply(gl);
        begin(&exact_program);
        // SAFETY: as above.
        unsafe {
            stream(gl, glow::ARRAY_BUFFER, device::bytes_of(&exact));
            gl.draw_arrays(glow::TRIANGLES, 0, (exact.len() / 8) as i32);
        }
    }

    // A scaled or turned glyph: the pixels the CPU visits are those of its
    // box on the target, so that is the scissor, and the square drawn is
    // grown past the glyph by a pixel so none of them is missed.
    if let Some(program) = &turned_program {
        begin(program);
    }
    for (g, cell) in turned {
        let t = &g.xform;
        let bounds = crate::raster::transformed_bounds(t, g.w as f64, g.h as f64);
        let (bx0, by0, bx1, by1) = bounds.pixel_bounds(dst.w, dst.h);
        let clip = Clip {
            x0: bx0.max(paint.clip.x0),
            y0: by0.max(paint.clip.y0),
            x1: bx1.min(paint.clip.x1),
            y1: by1.min(paint.clip.y1),
        };
        if clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
            continue;
        }
        let scale = t.a.hypot(t.b).min(t.c.hypot(t.d));
        let pad = if scale > 1e-9 { (1.0 / scale).min(1e6) } else { 0.0 } + 0.5;
        let (lx0, ly0, lx1, ly1) = (-pad, -pad, g.w as f64 + pad, g.h as f64 + pad);
        let corner = |x: f64, y: f64| {
            let (dx, dy) = t.apply(x, y);
            (dx as f32, dy as f32)
        };
        let mut quad = Vec::with_capacity(48);
        push_quad(
            &mut quad,
            [corner(lx0, ly0), corner(lx1, ly0), corner(lx0, ly1), corner(lx1, ly1)],
            [
                (lx0 as f32, ly0 as f32),
                (lx1 as f32, ly0 as f32),
                (lx0 as f32, ly1 as f32),
                (lx1 as f32, ly1 as f32),
            ],
            cell,
        );
        clip.apply(gl);
        // SAFETY: as above.
        unsafe {
            stream(gl, glow::ARRAY_BUFFER, device::bytes_of(&quad));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }
    }
    // SAFETY: as above. Attributes 1 and 2 are the glyph program's alone.
    unsafe {
        gl.disable_vertex_attrib_array(1);
        gl.disable_vertex_attrib_array(2);
    }
    true
}

/// Two triangles of a quad, corners in the order top-left, top-right,
/// bottom-left, bottom-right, each vertex its place, its glyph place and
/// the glyph's cell.
fn push_quad(out: &mut Vec<f32>, at: [(f32, f32); 4], local: [(f32, f32); 4], cell: [f32; 4]) {
    for i in [0, 1, 2, 2, 1, 3] {
        out.extend_from_slice(&[at[i].0, at[i].1, local[i].0, local[i].1]);
        out.extend_from_slice(&cell);
    }
}

/// Overwrite `clip` of `dst` with a straight RGBA colour: `Graphics.clear`.
pub(crate) fn clear(dst: &Texture, color: [f32; 4], clip: Clip) {
    let gl = &dst.dev.gl;
    dst.bind_target();
    clip.apply(gl);
    // SAFETY: GL calls on the current context.
    unsafe {
        gl.disable(glow::BLEND);
        let [r, g, b, a] = color.map(|c| c.clamp(0.0, 1.0));
        gl.clear_color(b, g, r, a);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
}

/// Whether `gl` is a core profile: OpenGL 3.2 or later with what 2.1 had
/// taken out of it, which is what macOS gives every program (glutin asks it
/// for 4.1 and nothing older). Three things differ there: shaders are GLSL
/// 1.50 (`program::header`), a texture of one channel is `RED` where 2.1 and
/// ES have `LUMINANCE` ([`one_channel`]), and nothing draws without a vertex
/// array object bound (`Device::finish`). A compatibility context — what
/// Linux's and Windows' drivers give for 2.1 — and ES have none of that, and
/// are left as they were.
pub(crate) fn core_profile(gl: &glow::Context) -> bool {
    let version = gl.version();
    if version.is_embedded || (version.major, version.minor) < (3, 2) {
        return false;
    }
    // SAFETY: a query on the caller's current context, which is 3.2 or
    // later, where the profile mask exists.
    let mask = unsafe { gl.get_parameter_i32(glow::CONTEXT_PROFILE_MASK) };
    mask & glow::CONTEXT_CORE_PROFILE_BIT as i32 != 0
}

/// A texture of one channel, a byte a pixel (glyphs, a shape's coverage):
/// its internal format and its format. `LUMINANCE`, which reads as that
/// byte in all three colours and opaque; in a core profile, which has
/// none, `RED`, made to read the same way by [`spread_red`].
pub(crate) fn one_channel(gl: &glow::Context) -> (i32, u32) {
    if core_profile(gl) {
        (glow::R8 as i32, glow::RED)
    } else {
        (glow::LUMINANCE as i32, glow::LUMINANCE)
    }
}

/// Have the one-channel texture bound to `TEXTURE_2D` read as
/// `LUMINANCE` does, in a core profile: its red in all three colours, and
/// opaque. So no shader reads it differently on macOS. Elsewhere it already
/// does.
///
/// # Safety
///
/// `gl` is current, with the texture bound.
pub(crate) unsafe fn spread_red(gl: &glow::Context) {
    if !core_profile(gl) {
        return;
    }
    // SAFETY: the caller's.
    unsafe {
        for (channel, from) in [
            (glow::TEXTURE_SWIZZLE_G, glow::RED),
            (glow::TEXTURE_SWIZZLE_B, glow::RED),
            (glow::TEXTURE_SWIZZLE_A, glow::ONE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, channel, from as i32);
        }
    }
}

/// Whether the GPU may be used at all: not when `SHINE_GPU=0`.
pub(crate) fn wanted() -> bool {
    std::env::var_os("SHINE_GPU").is_none_or(|v| v != "0")
}

/// Why the processor draws when somebody chose that it should: the
/// setting that says so, as a reason for [`set_problem`]. `None` when
/// nothing turned the GPU off.
pub(crate) fn turned_off() -> Option<&'static str> {
    if !wanted() {
        Some("the GPU is turned off (SHINE_GPU=0)")
    } else if !drawing_wanted() {
        Some("drawing on the GPU is turned off (SHINE_GPU_DRAW=0)")
    } else {
        None
    }
}

/// Whether to say which way frames are presented.
pub(crate) fn tracing() -> bool {
    std::env::var_os("SHINE_TRACE_PRESENT").is_some()
}

#[cfg(test)]
mod software_tests {
    use super::{old_intel, software_renderer};

    #[test]
    fn old_intel_chips_are_known_by_their_ids() {
        // The netbook's GMA 3150, and a 945GM.
        assert!(old_intel(0x8086, 0xa011));
        assert!(old_intel(0x8086, 0x27a2));
        // Skylake's HD Graphics 530; an NVIDIA card with a like id.
        assert!(!old_intel(0x8086, 0x191b));
        assert!(!old_intel(0x10de, 0xa011));
    }

    #[test]
    fn mesa_on_the_cpu_is_told_from_a_gpu() {
        for description in [
            "OpenGL ES 3.1 Mesa 26.0.8 · softpipe",
            "OpenGL ES 3.2 Mesa 25.2.1 · llvmpipe (LLVM 20.1.2, 256 bits)",
            "2.1 Mesa 10.5.4 · Software Rasterizer",
        ] {
            assert!(software_renderer(description), "{description}");
        }
        for description in [
            "OpenGL ES 2.0 Mesa 26.0.8 · i915 (chipset: Pineview M)",
            "OpenGL ES 3.2 Mesa 26.0.8 · virgl (AMD Radeon RX 6700 XT)",
            "4.6 Mesa 25.0 · D3D12 (AMD Radeon RX 6700 XT)",
        ] {
            assert!(!software_renderer(description), "{description}");
        }
    }
}
