//! Batching: shapes drawn one after another onto the same target in the
//! same blend mode — rectangles and shapes from the shape atlas, the bulk of
//! a UI — are gathered and drawn together, one draw for the run.
//!
//! A shape adds its quad to the batch ([`add`]); anything else the GPU is
//! asked to do first draws what has gathered ([`flush`]): every other
//! drawing call, every upload, read-back and copy, putting a frame on the
//! screen, and anything that changes the shape atlas the batch samples. So
//! the order things land in is always the order they were asked for.

use std::cell::RefCell;

use glow::HasContext;

use super::device::{bytes_of, Device};
use super::program::BatchKey;
use super::texture::Texture;
use crate::raster::BlendMode;

/// Floats in one vertex: place in clip space (2), colour (4), where in an
/// atlas its coverage or its picture is, in the atlas's own units (2), and
/// which atlas (1: the pictures').
const FLOATS: usize = 9;

/// The most squares in one draw: their corners are numbered in sixteen
/// bits (`Device::squares`). A run longer than this is drawn in parts.
///
/// A square is its four corners, and which three of them make each of its
/// triangles is said once, for every square there will ever be. Sent as
/// two triangles of three corners each, a third of what went to the chip
/// was said twice; and on a chip that leaves each corner to the processor
/// (see `Renderer::gpu_text_kept`) a third of a frame's drawing was that.
pub(crate) const MOST: usize = 8192;

#[derive(Default)]
pub(crate) struct Batch {
    /// Where the run draws: the target's framebuffer and size.
    target: Option<(glow::Framebuffer, usize, usize)>,
    blend: Option<BlendMode>,
    /// Whether the run's kept shapes are drawn without antialiasing; `None`
    /// while nothing in it has said.
    hard: Option<bool>,
    /// Whether there are pictures in the run.
    pictures: bool,
    vertices: Vec<f32>,
}

pub(crate) type Pending = RefCell<Batch>;

/// Where a square's coverage is read in the shape atlas, in texels.
#[derive(Clone, Copy)]
pub(crate) enum Texels {
    /// The same texel for every pixel: a piece of a rectangle, all of which
    /// is covered as much as its colour's alpha says.
    One(f32, f32),
    /// A kept shape: the texel for the square's first pixel, the rest
    /// following it.
    From(f32, f32),
    /// A picture in the atlas of them: where in it the square's corner
    /// reads, and how far each pixel along and down moves that (one texel
    /// at its own size, none along a side stretched from one row).
    Picture { u: f32, v: f32, du: f32, dv: f32 },
}

/// One square for the batch: the pixels it covers, its colour (straight
/// RGBA), where its coverage is, and whether that is read hard (`Some`) or
/// does not care (`None`: a rectangle's piece, whose coverage is all or
/// nothing in the texel it reads).
pub(crate) struct Quad {
    pub(crate) area: (f32, f32, f32, f32),
    pub(crate) colour: [f32; 4],
    pub(crate) texels: Texels,
    pub(crate) hard: Option<bool>,
}

/// Add `quad`, drawn onto `dst` in `blend`, to the run; a run onto another
/// target, in another mode or read otherwise is drawn first. `false`, with
/// nothing added, on a GPU that cannot run the shader the run needs.
pub(crate) fn add(dst: &Texture, blend: BlendMode, quad: &Quad) -> bool {
    let dev = &dst.dev;
    let framebuffer = dst.framebuffer();
    // The target by its framebuffer and its size: a texture made after
    // another was deleted (the screen's, when the window is resized) can be
    // given the same framebuffer name, and must not be drawn on at the old
    // one's size.
    let (same, hard) = {
        let batch = dev.batch.borrow();
        let same_target = batch.target == Some((framebuffer, dst.w, dst.h)) && batch.blend == Some(blend);
        let hard = match (batch.hard, quad.hard) {
            (Some(was), Some(now)) if was != now => None,
            (was, now) => Some(now.or(was)),
        };
        (same_target && hard.is_some() && !batch.vertices.is_empty(), hard.flatten())
    };
    let hard = if same { hard } else { quad.hard };
    let picture = matches!(quad.texels, Texels::Picture { .. });
    let pictures = picture || (same && dev.batch.borrow().pictures);
    let key = BatchKey { mode: super::fill_mode(blend), hard: hard.unwrap_or(false), pictures };
    if dev.fill_batch_program(key).is_none() {
        return false;
    }
    let full = dev.batch.borrow().vertices.len() >= MOST * 4 * FLOATS;
    if !same || full {
        flush(dev);
        let mut batch = dev.batch.borrow_mut();
        batch.target = Some((framebuffer, dst.w, dst.h));
        batch.blend = Some(blend);
    }
    // The atlas is not made anew while shapes wait in the batch (a shape
    // that needs it so draws them first: `keep_shape`), so its size now is
    // its size when they are drawn.
    let texel = 1.0
        / if picture { dev.pictures.borrow().size } else { dev.shapes.borrow().size } as f32;
    let (sx, sy) = (2.0 / dst.w as f32, 2.0 / dst.h as f32);
    let mut batch = dev.batch.borrow_mut();
    batch.hard = hard;
    batch.pictures = pictures;
    let (x0, y0, x1, y1) = quad.area;
    let [r, g, b, a] = quad.colour;
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        let (u, v) = match quad.texels {
            Texels::One(u, v) => (u, v),
            Texels::From(u, v) => (u + (x - x0), v + (y - y0)),
            Texels::Picture { u, v, du, dv } => (u + (x - x0) * du, v + (y - y0) * dv),
        };
        // Red and blue swapped, as the textures hold them.
        batch.vertices.extend_from_slice(&[
            x * sx - 1.0,
            y * sy - 1.0,
            b,
            g,
            r,
            a,
            u * texel,
            v * texel,
            if picture { 1.0 } else { 0.0 },
        ]);
    }
    true
}

/// Draw what has gathered, if anything.
pub(crate) fn flush(dev: &Device) {
    let mut batch = dev.batch.borrow_mut();
    // Drawn or not, the run ends here: the next shape starts a new one,
    // whatever its target is now.
    let (target, blend, hard) = (batch.target.take(), batch.blend.take(), batch.hard.take());
    let pictures = std::mem::take(&mut batch.pictures);
    if batch.vertices.is_empty() {
        return;
    }
    let (Some((framebuffer, w, h)), Some(blend)) = (target, blend) else {
        batch.vertices.clear();
        return;
    };
    let gl = &dev.gl;
    let key = BatchKey { mode: super::fill_mode(blend), hard: hard.unwrap_or(false), pictures };
    // Made when the run was begun (`add`), which said so if it couldn't be.
    let Some(p) = dev.fill_batch_program(key) else {
        batch.vertices.clear();
        return;
    };
    // What the run's shapes and pictures were placed in the atlases as,
    // sent now.
    dev.shapes.borrow_mut().commit(gl);
    if pictures {
        dev.pictures.borrow_mut().commit(gl);
    }
    let shapes = dev.shapes.borrow();
    // SAFETY: GL calls on the device's current context; the framebuffer is
    // the target's, which can't be gone (a texture flushes before it goes).
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.viewport(0, 0, w as i32, h as i32);
        gl.disable(glow::SCISSOR_TEST);
        super::blend_state(gl, blend);
        gl.use_program(Some(p.program));
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(shapes.texture));
        if pictures {
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(dev.pictures.borrow().texture));
        }
        gl.active_texture(glow::TEXTURE0);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(dev.stream));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes_of(&batch.vertices), glow::STREAM_DRAW);
        let stride = (FLOATS * 4) as i32;
        for (location, size, offset) in [(0, 2, 0), (1, 4, 2), (2, 3, 6)] {
            gl.enable_vertex_attrib_array(location);
            gl.vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, stride, offset * 4);
        }
        let squares = batch.vertices.len() / FLOATS / 4;
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(dev.squares));
        gl.draw_elements(glow::TRIANGLES, (squares * 6) as i32, glow::UNSIGNED_SHORT, 0);
        for location in 1..3 {
            gl.disable_vertex_attrib_array(location);
        }
    }
    crate::trace::batched((batch.vertices.len() / FLOATS / 4) as u32);
    batch.vertices.clear();
}
