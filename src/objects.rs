//! The drawable objects, as Love2D has them: `Image`, `Canvas`, `Font` and
//! `Quad`, and the `Graphics.*` functions that make, select and draw them.
//!
//! Each object owns its slot in the renderer's registries. When the last
//! Saule value holding one goes away its `Drop` queues the slot to be freed at
//! the next `Graphics.present` (see [`state::release_later`]), so nothing is
//! freed while a draw call is using it, and nothing has to be released by
//! hand.
//!
//! The objects a program *binds* — the canvas being drawn into, the selected
//! font — are also held here, so a binding keeps its object alive however
//! the program's own references come and go. That is Love2D's rule too.

use std::cell::RefCell;

use saule_sdk::prelude::*;
use saule_sdk::saule_export;

use crate::batch::SpriteBatch;
use crate::particles::ParticleSystem;
use crate::raster::Rect;
use crate::state::{self, Res};

thread_local! {
    /// What `Graphics.setCanvas` bound, so `getCanvas` hands back the same
    /// object and the binding keeps it alive.
    static CANVAS: RefCell<Option<SObject<Canvas>>> = const { RefCell::new(None) };
    /// What `Graphics.setFont` selected; `None` is the default face.
    static FONT: RefCell<Option<SObject<Font>>> = const { RefCell::new(None) };
}

/// Forget every binding: a new window starts with fresh registries, and an
/// object of the old window's names a slot that no longer exists.
pub(crate) fn reset_bindings() {
    let _ = CANVAS.try_with(|c| c.borrow_mut().take());
    let _ = FONT.try_with(|f| f.borrow_mut().take());
}

// ---------------------------------------------------------------------------
// Image
// ---------------------------------------------------------------------------

/// A picture loaded from a PNG, drawn with `Graphics.draw(image, …)`.
#[saule_class(implements(Drawable))]
pub struct Image {
    pub(crate) handle: i64,
    w: i64,
    h: i64,
}

impl Drop for Image {
    fn drop(&mut self) {
        state::release_later(Res::Surface(self.handle));
    }
}

impl Image {
    /// An image the renderer already holds under `handle`.
    pub(crate) fn from_handle(handle: i64) -> Result<Self, String> {
        let (w, h) = state::draw(|gfx| gfx.image_size(handle))??;
        Ok(Image { handle, w, h })
    }
}

#[saule_methods]
impl Image {
    /// Width in pixels.
    pub fn get_width(&self) -> i64 {
        self.w
    }

    /// Height in pixels.
    pub fn get_height(&self) -> i64 {
        self.h
    }

    /// `local w, h = image.getDimensions()`.
    pub fn get_dimensions(&self) -> (i64, i64) {
        (self.w, self.h)
    }

    /// Write the image to `path` as a PNG.
    pub fn save(&self, path: &str) -> Result<(), String> {
        state::draw(|gfx| gfx.save_image(self.handle, path))?
    }

    // --- Pixels -------------------------------------------------------------
    //
    // Colours are packed `0xAARRGGBB`, straight alpha. Every write *replaces*
    // the pixel, alpha included — painting `0` erases. Coordinates outside
    // the image are ignored rather than an error, so a brush can run off the
    // edge.

    /// The colour at `x, y`, or `0` (transparent) outside the image.
    pub fn get_pixel(&self, x: i64, y: i64) -> Result<i64, String> {
        Ok(state::draw(|gfx| gfx.get_pixel(self.handle, x, y))?? as i64)
    }

    /// Set the pixel at `x, y` to `argb`.
    pub fn set_pixel(&self, x: i64, y: i64, argb: i64) -> Result<(), String> {
        state::draw(|gfx| gfx.set_pixel(self.handle, x, y, argb as u32))?
    }

    /// Fill a `w × h` rectangle at `x, y` with `argb`. A negative size runs
    /// back from `x, y`.
    pub fn fill_rect(&self, x: i64, y: i64, w: i64, h: i64, argb: i64) -> Result<(), String> {
        state::draw(|gfx| gfx.fill_rect(self.handle, x, y, w, h, argb as u32))?
    }

    /// A one-pixel line between two pixels, both ends included.
    pub fn draw_line(&self, x0: i64, y0: i64, x1: i64, y1: i64, argb: i64) -> Result<(), String> {
        state::draw(|gfx| gfx.line_pixels(self.handle, x0, y0, x1, y1, argb as u32))?
    }

    /// Repaint the connected area of the colour at `x, y` with `argb`, and
    /// say how many pixels changed.
    pub fn flood_fill(&self, x: i64, y: i64, argb: i64) -> Result<i64, String> {
        state::draw(|gfx| gfx.flood_fill(self.handle, x, y, argb as u32))?
    }

    /// A new image with a copy of these pixels.
    pub fn copy(&self) -> Result<Image, String> {
        let handle = state::draw(|gfx| gfx.copy_image(self.handle))??;
        Image::from_handle(handle)
    }

    /// A new image of the `w × h` region at `x, y`.
    pub fn crop(&self, x: i64, y: i64, w: i64, h: i64) -> Result<Image, String> {
        let handle = state::draw(|gfx| gfx.crop_image(self.handle, x, y, w, h))??;
        Image::from_handle(handle)
    }

    /// Overwrite these pixels with `other`'s, which must be the same size.
    pub fn replace_pixels(&self, other: &Image) -> Result<(), String> {
        state::draw(|gfx| gfx.replace_pixels(self.handle, other.handle))?
    }

    /// Replace every pixel at once with `bytes`, rows from the top:
    /// `"gray"`, `"rgb"` or `"rgba"`, one, three or four bytes a pixel, and
    /// exactly as many as the image has. For a picture the program works
    /// out itself every frame.
    pub fn set_bytes(&self, bytes: SBytes, format: &str) -> Result<(), String> {
        state::draw(|gfx| gfx.set_bytes(self.handle, bytes.as_slice(), format, "Image.setBytes"))?
    }

    /// Every pixel at once, as `setBytes` takes them.
    pub fn get_bytes(&self, format: &str) -> Result<SBytes, String> {
        state::draw(|gfx| gfx.get_bytes(self.handle, format, "Image.getBytes"))?.map(SBytes::new)
    }

    // --- Pixels kept outside ------------------------------------------------

    /// Copy the `w × h` rectangle at `x, y` again from the memory the
    /// image was made from (`Graphics.newImageFromMemory`): what its
    /// holder changed there.
    pub fn reload(&self, x: i64, y: i64, w: i64, h: i64) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        return state::draw(|gfx| gfx.reload_pixels(self.handle, x, y, w, h))?;
        #[cfg(not(target_os = "linux"))]
        return Err(format!("image.reload({x}, {y}, {w}, {h}): only on Linux"));
    }

    /// Show buffer `index` (from 1) of the ones the image was made from
    /// (`Graphics.newImageFromBuffers`).
    pub fn show_buffer(&self, index: i64) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        return state::draw(|gfx| gfx.show_buffer(self.handle, index - 1))?;
        #[cfg(not(target_os = "linux"))]
        return Err(format!("image.showBuffer({index}): only on Linux"));
    }
}

// ---------------------------------------------------------------------------
// Canvas
// ---------------------------------------------------------------------------

/// An offscreen surface to draw into — bind it with `Graphics.setCanvas`, or
/// fill it with `canvas.renderTo(fn)` — and then draw like an image.
#[saule_class(implements(Drawable))]
pub struct Canvas {
    pub(crate) handle: i64,
    w: i64,
    h: i64,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        state::release_later(Res::Surface(self.handle));
    }
}

#[saule_methods]
impl Canvas {
    /// Width in pixels.
    pub fn get_width(&self) -> i64 {
        self.w
    }

    /// Height in pixels.
    pub fn get_height(&self) -> i64 {
        self.h
    }

    /// `local w, h = canvas.getDimensions()`.
    pub fn get_dimensions(&self) -> (i64, i64) {
        (self.w, self.h)
    }

    /// Draw into this canvas for the length of `f`, then go back to whatever
    /// target was bound before.
    #[saule(sig(f = "fn() -> nil"))]
    pub fn render_to(&self, f: SFunction) -> Result<(), String> {
        let previous = state::draw(|gfx| gfx.get_canvas())?;
        state::draw(|gfx| gfx.set_canvas(Some(self.handle)))??;
        // The engine is not borrowed while `f` runs, so it may draw freely.
        let outcome = f.call(&[]);
        state::draw(|gfx| gfx.set_canvas(Some(previous)))??;
        outcome.map(|_| ())
    }

    /// Every pixel at once, rows from the top: `"gray"`, `"rgb"` or
    /// `"rgba"`, one, three or four bytes a pixel.
    pub fn get_bytes(&self, format: &str) -> Result<SBytes, String> {
        state::draw(|gfx| gfx.get_bytes(self.handle, format, "Canvas.getBytes"))?.map(SBytes::new)
    }

    /// Write the canvas's pixels to `path` as a PNG.
    pub fn save(&self, path: &str) -> Result<(), String> {
        state::draw(|gfx| gfx.save_image(self.handle, path))?
    }
}

// ---------------------------------------------------------------------------
// Font
// ---------------------------------------------------------------------------

/// A typeface at one size. `Graphics.setFont(font)` selects it for `print`.
#[saule_class]
pub struct Font {
    pub(crate) handle: i64,
    size: f64,
}

impl Drop for Font {
    fn drop(&mut self) {
        // Handle 0 is the default face, which nothing allocated.
        if self.handle != 0 {
            state::release_later(Res::Font(self.handle));
        }
    }
}

#[saule_methods]
impl Font {
    /// Baseline-to-baseline line height in pixels.
    pub fn get_height(&self) -> Result<f64, String> {
        state::draw(|gfx| gfx.with_font(self.handle, |f| f.height()))?
    }

    /// The width `text` would take, in pixels — the longest line if it has
    /// several.
    pub fn get_width(&self, text: &str) -> Result<f64, String> {
        state::draw(|gfx| gfx.with_font(self.handle, |f| f.measure(text)))?
    }

    /// The size it was loaded at.
    pub fn get_size(&self) -> f64 {
        self.size
    }

    /// Draw its text with these OpenType features of the face, as CSS
    /// writes them, separated by commas or spaces: "tnum" for figures all
    /// as wide as each other (a table's numbers), "smcp" for small
    /// capitals, "liga=0" for no ligatures. Unknown ones are left out, and
    /// a face without one draws as it did; "" for none again. Every line
    /// is shaped while it has any, which costs more than plain text.
    pub fn set_features(&self, features: &str) -> Result<(), String> {
        state::draw(|gfx| gfx.with_font(self.handle, |f| f.set_features(features)))?
    }
}

// ---------------------------------------------------------------------------
// Shader
// ---------------------------------------------------------------------------

/// An effect of the program's own, run by the graphics chip for every
/// pixel an image is drawn to while it is set (`Graphics.setShader`). See
/// `Graphics.newShader`.
#[saule_class]
pub struct Shader {
    pub(crate) handle: i64,
}

impl Drop for Shader {
    fn drop(&mut self) {
        state::release_later(Res::Shader(self.handle));
    }
}

#[saule_methods]
impl Shader {
    /// Set the shader's `uniform` called `name`: a `float`, or a `vec2`,
    /// `vec3` or `vec4` with that many numbers.
    pub fn send(
        &self,
        name: &str,
        x: f64,
        y: Option<f64>,
        z: Option<f64>,
        w: Option<f64>,
    ) -> Result<(), String> {
        let value: Vec<f32> =
            [Some(x), y, z, w].into_iter().map_while(|v| v).map(|v| v as f32).collect();
        state::draw(|gfx| gfx.shader_send(self.handle, name, &value))?
    }
}

// ---------------------------------------------------------------------------
// Quad
// ---------------------------------------------------------------------------

/// A rectangle of a texture — one cell of a sprite sheet or a tile set —
/// drawn with `Graphics.drawq` or added to a `SpriteBatch`.
#[saule_class]
#[derive(Clone, Copy)]
pub struct Quad {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
    sw: f64,
    sh: f64,
}

impl Quad {
    pub(crate) fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }
}

#[saule_methods]
impl Quad {
    /// `Quad(x, y, width, height, sw, sh)`: the rectangle `x, y, width,
    /// height` of a `sw` × `sh` texture.
    pub fn new(x: f64, y: f64, width: f64, height: f64, sw: f64, sh: f64) -> Result<Self, String> {
        if width <= 0.0 || height <= 0.0 {
            return Err("Quad: width and height must be positive".into());
        }
        Ok(Quad {
            x,
            y,
            w: width,
            h: height,
            sw,
            sh,
        })
    }

    /// Move or resize the rectangle.
    pub fn set_viewport(&mut self, x: f64, y: f64, width: f64, height: f64) {
        self.x = x;
        self.y = y;
        self.w = width;
        self.h = height;
    }

    /// `local x, y, w, h = quad.getViewport()`.
    pub fn get_viewport(&self) -> (f64, f64, f64, f64) {
        (self.x, self.y, self.w, self.h)
    }

    /// The texture size the quad was made for.
    pub fn get_texture_dimensions(&self) -> (f64, f64) {
        (self.sw, self.sh)
    }
}

// ---------------------------------------------------------------------------
// Making them
// ---------------------------------------------------------------------------

/// `Graphics.newImage(path)` — load a PNG.
#[saule_export(class = "Graphics", name = "newImage")]
fn graphics_new_image(path: String) -> Result<Image, String> {
    let handle = state::draw(|gfx| gfx.new_image(&path))??;
    Image::from_handle(handle)
}

/// `Graphics.newBlankImage(width, height)` — a fully transparent image, to
/// paint on with the `Image` pixel methods.
#[saule_export(class = "Graphics", name = "newBlankImage")]
fn graphics_new_blank_image(width: i64, height: i64) -> Result<Image, String> {
    let handle = state::draw(|gfx| gfx.new_blank_image(width, height))??;
    Image::from_handle(handle)
}

/// `Graphics.loadImage(path)` — `newImage`, with `nil` for a file that cannot
/// be loaded instead of an error.
#[saule_export(class = "Graphics", name = "loadImage")]
fn graphics_load_image(path: String) -> Result<Option<Image>, String> {
    match state::draw(|gfx| gfx.try_new_image(&path))? {
        Some(handle) => Image::from_handle(handle).map(Some),
        None => Ok(None),
    }
}

/// `Graphics.newImageFromMemory(fd, width, height, stride)` — an image of
/// the `width × height` pixels another holder keeps in shared memory (a
/// file descriptor), `0xAARRGGBB` each, rows `stride` bytes apart. A copy,
/// made again where `image.reload` says. The descriptor stays the
/// caller's.
#[saule_export(class = "Graphics", name = "newImageFromMemory")]
fn graphics_new_image_from_memory(fd: i64, width: i64, height: i64, stride: i64) -> Result<Image, String> {
    #[cfg(target_os = "linux")]
    {
        let handle = state::draw(|gfx| gfx.new_image_from_memory(fd, width, height, stride))??;
        Image::from_handle(handle)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (fd, stride);
        Err(format!("Graphics.newImageFromMemory: a {width}x{height} image from shared memory, only on Linux"))
    }
}

/// `Graphics.newImageFromBuffers(width, height, buffers)` — an image shown
/// straight from GPU buffers another holder draws (dma-bufs), each a
/// whole `width × height` frame: `{fd, fourcc, stride, offset, modifier}`,
/// the format a DRM fourcc. The first is shown until `image.showBuffer`
/// says another. `nil` where drawing is not on the GPU or the driver
/// won't take them; `Graphics.getBufferProblem` says why. The
/// descriptors stay the caller's.
#[saule_export(class = "Graphics", name = "newImageFromBuffers")]
fn graphics_new_image_from_buffers(width: i64, height: i64, buffers: Vec<Vec<i64>>) -> Result<Option<Image>, String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (width, height, buffers);
        BUFFER_PROBLEM.with(|p| *p.borrow_mut() = "GPU buffers are shared only on Linux".into());
        Ok(None)
    }
    #[cfg(target_os = "linux")]
    {
        let mut list = Vec::with_capacity(buffers.len());
        for b in &buffers {
            let [fd, fourcc, stride, offset, modifier] = b[..] else {
                return Err("Graphics.newImageFromBuffers: each buffer is {fd, fourcc, stride, offset, modifier}".into());
            };
            list.push([fd, fourcc, stride, offset, modifier]);
        }
        match state::draw(|gfx| gfx.new_image_from_buffers(width, height, &list))? {
            Ok(handle) => {
                BUFFER_PROBLEM.with(|p| p.borrow_mut().clear());
                Image::from_handle(handle).map(Some)
            }
            Err(why) => {
                BUFFER_PROBLEM.with(|p| *p.borrow_mut() = why);
                Ok(None)
            }
        }
    }
}

thread_local! {
    /// Why the last `Graphics.newImageFromBuffers` gave nothing.
    static BUFFER_PROBLEM: RefCell<String> = const { RefCell::new(String::new()) };
}

/// `Graphics.getBufferProblem()` — why the last `newImageFromBuffers`
/// returned `nil`; "" when it did not.
#[saule_export(class = "Graphics", name = "getBufferProblem")]
fn graphics_get_buffer_problem() -> String {
    BUFFER_PROBLEM.with(|p| p.borrow().clone())
}

/// `Graphics.newImageFromBase64(data)` — decode a base64 PNG, for an asset
/// embedded in the source.
#[saule_export(class = "Graphics", name = "newImageFromBase64")]
fn graphics_new_image_from_base64(data: String) -> Result<Image, String> {
    let handle = state::draw(|gfx| gfx.new_image_from_base64(&data))??;
    Image::from_handle(handle)
}

/// `Graphics.newCanvas(width, height)` — a transparent offscreen surface.
#[saule_export(class = "Graphics", name = "newCanvas")]
fn graphics_new_canvas(width: i64, height: i64) -> Result<Canvas, String> {
    let handle = state::draw(|gfx| gfx.new_canvas(width, height))??;
    Ok(Canvas {
        handle,
        w: width,
        h: height,
    })
}

thread_local! {
    /// Why the last `Graphics.newShader` gave nothing.
    static SHADER_PROBLEM: RefCell<String> = const { RefCell::new(String::new()) };
    /// The shader images are drawn through, kept while it is.
    static SHADER: RefCell<Option<SObject<Shader>>> = const { RefCell::new(None) };
}

/// `Graphics.newShader(source)` — an effect written in GLSL ES 1.00, as
/// one function:
///
/// ```glsl
/// vec4 effect(vec4 colour, sampler2D image, vec2 uv, vec2 pixel)
/// ```
///
/// called for every pixel an image is drawn to while the shader is set:
/// `colour` the paint colour, `image` the image, `uv` where in it the
/// pixel reads (0 to 1) and `pixel` the same in its own pixels. It
/// returns the pixel's colour, blended as the image's would be.
/// `Texel(image, uv)` reads the image, `texel` is one of its pixels in
/// `uv`, and uniforms it declares are set with `Shader.send`.
///
/// `nil` where there is no shader to be had, and `getShaderProblem` says
/// why: the processor is drawing, or the graphics chip turned the source
/// down (its complaint, with the source's line numbers). A program that
/// asks for an effect draws without it then.
#[saule_export(class = "Graphics", name = "newShader")]
fn graphics_new_shader(source: String) -> Result<Option<Shader>, String> {
    match state::draw(|gfx| gfx.new_shader(&source))? {
        Ok(handle) => {
            SHADER_PROBLEM.with(|p| p.borrow_mut().clear());
            Ok(Some(Shader { handle }))
        }
        Err(why) => {
            SHADER_PROBLEM.with(|p| *p.borrow_mut() = why);
            Ok(None)
        }
    }
}

/// `Graphics.getShaderProblem()` — why the last `newShader` returned
/// `nil`; "" when it did not.
#[saule_export(class = "Graphics", name = "getShaderProblem")]
fn graphics_get_shader_problem() -> String {
    SHADER_PROBLEM.with(|p| p.borrow().clone())
}

/// `Graphics.setShader([shader])` — draw images through `shader` from now
/// on; with no argument, as they are. Shapes and text are not changed by
/// it, and it is not part of what `push("all")` saves.
#[saule_export(class = "Graphics", name = "setShader")]
fn graphics_set_shader(shader: Option<SObject<Shader>>) -> Result<(), String> {
    let handle = match &shader {
        Some(s) => Some(s.borrow()?.handle),
        None => None,
    };
    state::draw(|gfx| gfx.set_shader(handle))??;
    SHADER.with(|s| *s.borrow_mut() = shader);
    Ok(())
}

/// `Graphics.capture(canvas, x, y, width, height)` — copy what is on the
/// target (the screen, or the canvas being drawn into) under that
/// rectangle into `canvas`, made to fit it: into a smaller canvas, each
/// pixel is a mix of the ones it stands for. What an effect over what is
/// already drawn starts from: a frosted panel captures what is behind it,
/// blurs that, and draws it back.
#[saule_export(class = "Graphics", name = "capture")]
fn graphics_capture(canvas: SObject<Canvas>, x: f64, y: f64, width: f64, height: f64) -> Result<(), String> {
    let handle = canvas.borrow()?.handle;
    state::draw(|gfx| gfx.capture(handle, x, y, width, height))?
}

/// `Graphics.newFont(size [, path])` — a TrueType face at `size`. Without a
/// path, the system's UI face.
#[saule_export(class = "Graphics", name = "newFont")]
fn graphics_new_font(size: f64, path: Option<String>) -> Result<Font, String> {
    let handle = state::draw(|gfx| gfx.new_font(size, path.as_deref()))?
        .map_err(|e| format!("Graphics.newFont: {e}"))?;
    Ok(Font { handle, size })
}

/// `Graphics.isMonospaced(path)` — whether every character of the face in
/// `path` is as wide as every other, found from the file's tables without
/// loading it as `newFont` does: quick enough to ask of every font there is.
#[saule_export(class = "Graphics", name = "isMonospaced")]
fn graphics_is_monospaced(path: String) -> Result<bool, String> {
    crate::font::is_monospaced(&path).map_err(|e| format!("Graphics.isMonospaced: {e}"))
}

/// `Graphics.loadFont(size [, path])` — `newFont`, with `nil` instead of an
/// error for a face that cannot be loaded.
#[saule_export(class = "Graphics", name = "loadFont")]
fn graphics_load_font(size: f64, path: Option<String>) -> Result<Option<Font>, String> {
    Ok(state::draw(|gfx| gfx.try_new_font(size, path.as_deref()))?
        .map(|handle| Font { handle, size }))
}

/// `Graphics.newQuad(x, y, width, height, sw, sh)` — the same as
/// `Quad(…)`, under Love2D's name.
#[saule_export(class = "Graphics", name = "newQuad")]
fn graphics_new_quad(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    sw: f64,
    sh: f64,
) -> Result<Quad, String> {
    Quad::new(x, y, width, height, sw, sh)
}

// ---------------------------------------------------------------------------
// Binding them
// ---------------------------------------------------------------------------

/// `Graphics.setCanvas([canvas])` — draw into `canvas` from now on; no
/// argument goes back to the screen.
#[saule_export(class = "Graphics", name = "setCanvas")]
fn graphics_set_canvas(canvas: Option<SObject<Canvas>>) -> Result<(), String> {
    let handle = match &canvas {
        Some(c) => Some(c.borrow()?.handle),
        None => None,
    };
    state::draw(|gfx| gfx.set_canvas(handle))??;
    CANVAS.with(|c| *c.borrow_mut() = canvas);
    Ok(())
}

/// `Graphics.getCanvas()` — the canvas being drawn into, or `nil` for the
/// screen.
#[saule_export(class = "Graphics", name = "getCanvas")]
fn graphics_get_canvas() -> Option<SObject<Canvas>> {
    CANVAS.with(|c| c.borrow().clone())
}

/// `Graphics.setFont([font])` — the face `print` and `printf` use. No
/// argument goes back to the default face.
#[saule_export(class = "Graphics", name = "setFont")]
fn graphics_set_font(font: Option<SObject<Font>>) -> Result<(), String> {
    let handle = match &font {
        Some(f) => f.borrow()?.handle,
        None => 0,
    };
    state::draw(|gfx| gfx.set_font(handle))??;
    FONT.with(|f| *f.borrow_mut() = font);
    Ok(())
}

/// `Graphics.setNewFont(size [, path])` — `newFont` and `setFont` in one.
#[saule_export(class = "Graphics", name = "setNewFont")]
fn graphics_set_new_font(size: f64, path: Option<String>) -> Result<SObject<Font>, String> {
    let font = SObject::new(graphics_new_font(size, path)?);
    graphics_set_font(Some(font.clone()))?;
    Ok(font)
}

/// `Graphics.getFont()` — the selected face.
#[saule_export(class = "Graphics", name = "getFont")]
fn graphics_get_font() -> SObject<Font> {
    FONT.with(|f| {
        f.borrow_mut()
            .get_or_insert_with(|| {
                SObject::new(Font {
                    handle: 0,
                    size: crate::font::DEFAULT_SIZE,
                })
            })
            .clone()
    })
}

// ---------------------------------------------------------------------------
// Drawing them
// ---------------------------------------------------------------------------

/// The registry handle behind an `Image` or a `Canvas`, which are the two
/// textures.
pub(crate) fn texture_handle(value: &SValue, func: &str) -> Result<i64, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| format!("{func}: expected an Image or a Canvas"))?;
    if let Some(img) = obj.downcast::<Image>() {
        return Ok(img.borrow()?.handle);
    }
    if let Some(canvas) = obj.downcast::<Canvas>() {
        return Ok(canvas.borrow()?.handle);
    }
    Err(format!(
        "{func}: expected an Image or a Canvas, got a {}",
        obj.class_name()
    ))
}

/// Where and how to draw: Love2D's `x, y, r, sx, sy, ox, oy`.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub x: f64,
    pub y: f64,
    pub r: f64,
    pub sx: f64,
    pub sy: f64,
    pub ox: f64,
    pub oy: f64,
}

impl Place {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        x: Option<f64>,
        y: Option<f64>,
        r: Option<f64>,
        sx: Option<f64>,
        sy: Option<f64>,
        ox: Option<f64>,
        oy: Option<f64>,
    ) -> Self {
        let sx = sx.unwrap_or(1.0);
        Place {
            x: x.unwrap_or(0.0),
            y: y.unwrap_or(0.0),
            r: r.unwrap_or(0.0),
            sx,
            sy: sy.unwrap_or(sx),
            ox: ox.unwrap_or(0.0),
            oy: oy.unwrap_or(0.0),
        }
    }
}

/// `Graphics.draw(drawable [, x, y, r, sx, sy, ox, oy])` — draw anything
/// `Drawable` (an `Image`, `Canvas`, `SpriteBatch` or `ParticleSystem`),
/// tinted by the current colour.
/// `r` is a rotation in radians, `sx, sy` a scale (`sy` defaults to `sx`),
/// and `ox, oy` the origin within the drawable that lands on `x, y`.
#[allow(clippy::too_many_arguments)]
#[saule_export(class = "Graphics", name = "draw", sig(drawable = "Drawable"))]
fn graphics_draw(
    drawable: SValue,
    x: Option<f64>,
    y: Option<f64>,
    r: Option<f64>,
    sx: Option<f64>,
    sy: Option<f64>,
    ox: Option<f64>,
    oy: Option<f64>,
) -> Result<(), String> {
    let at = Place::new(x, y, r, sx, sy, ox, oy);
    let obj = drawable
        .as_object()
        .ok_or("Graphics.draw: expected an Image, Canvas, SpriteBatch or ParticleSystem")?;
    if let Some(batch) = obj.downcast::<SpriteBatch>() {
        return batch.borrow()?.draw(at);
    }
    if let Some(ps) = obj.downcast::<ParticleSystem>() {
        return ps.borrow()?.draw(at);
    }
    let handle = texture_handle(&drawable, "Graphics.draw")?;
    state::draw(|gfx| gfx.draw_canvas(handle, at.x, at.y, at.r, at.sx, at.sy, at.ox, at.oy))?
}

/// `Graphics.drawRounded(texture, x, y, radius)` — draw an `Image` or
/// `Canvas` at `x, y` with its corners rounded off to `radius` pixels. What
/// is behind shows through outside the curves, and the edge is smooth.
///
/// ```text
/// Graphics.drawRounded(window, 20.0, 40.0, 8.0)
/// ```
///
/// A window manager draws app windows this way: the corners come off the
/// image itself, so whatever is behind — a wallpaper, another window — is
/// left as it was.
///
/// `width` and `height`, when given, draw only that much of the image from
/// its top left, with the corners of that part rounded: for an image
/// bigger than the place it goes (an app's frame from before its window
/// shrank). `left` and `top`, when given, start that part that far into
/// the image instead (the part of an app's picture under a bar it draws
/// beneath, left out), its corners rounded all the same.
#[saule_export(class = "Graphics", name = "drawRounded", sig(texture = "Drawable"))]
fn graphics_draw_rounded(
    texture: SValue,
    x: f64,
    y: f64,
    radius: f64,
    width: Option<f64>,
    height: Option<f64>,
    left: Option<f64>,
    top: Option<f64>,
) -> Result<(), String> {
    let handle = texture_handle(&texture, "Graphics.drawRounded")?;
    let from = (left.unwrap_or(0.0), top.unwrap_or(0.0));
    state::draw(|gfx| gfx.draw_rounded(handle, x, y, radius, width, height, from))?
}

/// `Graphics.drawq(texture, quad [, x, y, r, sx, sy, ox, oy])` — draw the
/// part of an `Image` or `Canvas` that `quad` selects. Love2D 11 spells this
/// `draw(texture, quad, …)`; Saule has no overloading, so it keeps Love2D
/// 0.8's name.
#[allow(clippy::too_many_arguments)]
#[saule_export(class = "Graphics", name = "drawq")]
fn graphics_drawq(
    texture: SValue,
    quad: &Quad,
    x: Option<f64>,
    y: Option<f64>,
    r: Option<f64>,
    sx: Option<f64>,
    sy: Option<f64>,
    ox: Option<f64>,
    oy: Option<f64>,
) -> Result<(), String> {
    let at = Place::new(x, y, r, sx, sy, ox, oy);
    let handle = texture_handle(&texture, "Graphics.drawq")?;
    state::draw(|gfx| {
        gfx.draw_frame(
            handle,
            quad.rect(),
            at.x,
            at.y,
            at.r,
            at.sx,
            at.sy,
            at.ox,
            at.oy,
        )
    })?
}

/// `Graphics.captureScreenshot(path [, x, y, width, height])` — write what
/// is on screen to `path` as a PNG: all of it, or the part from (`x`, `y`)
/// `width` by `height` screen pixels, kept inside the screen.
#[saule_export(class = "Graphics", name = "captureScreenshot")]
fn graphics_capture_screenshot(
    path: String,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), String> {
    match (x, y, width, height) {
        (Some(x), Some(y), Some(w), Some(h)) => state::draw(|gfx| {
            gfx.save_screen_region(
                &path,
                x.max(0.0) as usize,
                y.max(0.0) as usize,
                w.max(1.0) as usize,
                h.max(1.0) as usize,
            )
        })?,
        _ => state::draw(|gfx| gfx.save_image(0, &path))?,
    }
}
