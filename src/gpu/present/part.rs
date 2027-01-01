//! Putting a part of a frame on a display: one of several, each showing its
//! part of one frame (see `state::console::spread`).
//!
//! Apart from [`super::show`], which puts all of a frame over all of the one
//! screen there nearly always is, and whose shader stays as short as it is
//! for that.

use std::rc::Rc;

use glow::HasContext;

use crate::gpu::device::{Device, OtherSurface};
use crate::gpu::program::{link_variant, uniform};
use crate::gpu::texture::Texture;
use crate::displays::View;

/// A part of a frame, and where it goes.
pub(crate) struct Part {
    /// The part, in the frame's pixels.
    pub(crate) from: View,
    /// Where on the panel, and the panel's size: black round it.
    pub(crate) to: View,
    pub(crate) panel: (usize, usize),
    /// Quarter turns clockwise it is turned there.
    pub(crate) turns: u8,
}

struct Program {
    program: glow::Program,
    from: Option<glow::UniformLocation>,
    within: Option<glow::UniformLocation>,
    turns: Option<glow::UniformLocation>,
    apart: Option<glow::UniformLocation>,
    colours: Option<glow::UniformLocation>,
}

/// What parts are shown with: made with the first one, so that a machine
/// with one display never has it.
#[derive(Default)]
pub(crate) struct Parts {
    program: Option<Program>,
    /// Where the last part read back was drawn: made again only when its
    /// size is another.
    drawn: Option<Texture>,
}

impl Program {
    /// # Safety
    ///
    /// The device's context is current.
    unsafe fn new(gl: &glow::Context, es: bool) -> Result<Program, String> {
        let vertex = "
            attribute vec2 corner;
            uniform vec4 from;
            uniform float turns;
            varying vec2 uv;
            void main() {
                // Where in the part this corner of the panel shows: the
                // turn undone. A corner is a corner, so what lies between
                // follows.
                vec2 at = corner;
                if (turns > 2.5) {
                    at = vec2(1.0 - corner.y, corner.x);
                } else if (turns > 1.5) {
                    at = vec2(1.0 - corner.x, 1.0 - corner.y);
                } else if (turns > 0.5) {
                    at = vec2(corner.y, 1.0 - corner.x);
                }
                uv = from.xy + at * from.zw;
                gl_Position = vec4(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
            }";
        // `within` keeps every read inside the part: at its edge, smoothing
        // would take in the display beside it. `apart` is half a pixel of
        // the panel in the frame, where the part is drawn smaller than it
        // is: four reads, each a mix of four pixels, so none is passed over.
        let fragment = "
            uniform sampler2D frame;
            uniform vec4 within;
            uniform vec2 apart;
            uniform float colours;
            varying vec2 uv;
            vec3 seen(vec2 at) {
                return texture2D(frame, clamp(at, within.xy, within.zw)).rgb;
            }
            void main() {
                vec3 c;
                if (apart.x > 0.0) {
                    c = (seen(uv + apart) + seen(uv - apart)
                        + seen(uv + vec2(apart.x, -apart.y)) + seen(uv + vec2(-apart.x, apart.y))) * 0.25;
                } else {
                    c = seen(uv);
                }
                shineColour = vec4(colours > 0.5 ? c.bgr : c, 1.0);
            }";
        // SAFETY: the caller's.
        unsafe {
            let program = link_variant(gl, es, "", vertex, fragment, &["corner"])?;
            gl.use_program(Some(program));
            gl.uniform_1_i32(uniform(gl, program, "frame").as_ref(), 0);
            Ok(Program {
                program,
                from: uniform(gl, program, "from"),
                within: uniform(gl, program, "within"),
                turns: uniform(gl, program, "turns"),
                apart: uniform(gl, program, "apart"),
                colours: uniform(gl, program, "colours"),
            })
        }
    }
}

/// Draw `part` of `texture` into the framebuffer bound, a panel's; its
/// first row at the top of a window, and red and blue as a window has them,
/// where `window`, and else as Shine's own textures have both.
fn draw(program: &mut Option<Program>, dev: &Device, texture: &Texture, part: &Part, window: bool) -> Result<(), String> {
    let gl = &dev.gl;
    if program.is_none() {
        // SAFETY: GL calls on the device's current context.
        *program = Some(unsafe { Program::new(gl, dev.es()) }?);
    }
    let p = program.as_ref().expect("made above");
    let (fw, fh) = (texture.w.max(1) as f32, texture.h.max(1) as f32);
    let Part { from, to, panel, turns } = part;
    // Drawn smaller than it is by more than a little: see the shader.
    let wide = if turns % 2 == 1 { to.h } else { to.w };
    let by = from.w as f32 / wide.max(1) as f32;
    let apart = if by > 1.02 { 0.25 * by } else { 0.0 };
    // SAFETY: as above.
    unsafe {
        gl.disable(glow::BLEND);
        gl.disable(glow::SCISSOR_TEST);
        if (to.w, to.h) != *panel {
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        // OpenGL counts a window's rows from its foot.
        let foot = if window { panel.1 - to.y - to.h } else { to.y };
        gl.viewport(to.x as i32, foot as i32, to.w as i32, to.h as i32);
        gl.use_program(Some(p.program));
        let (x, y, w, h) = (from.x as f32, from.y as f32, from.w as f32, from.h as f32);
        if window {
            gl.uniform_4_f32(p.from.as_ref(), x / fw, y / fh, w / fw, h / fh);
        } else {
            // A texture's first row is its foot: the part upside down.
            gl.uniform_4_f32(p.from.as_ref(), x / fw, (y + h) / fh, w / fw, -h / fh);
        }
        gl.uniform_4_f32(
            p.within.as_ref(),
            (x + 0.5) / fw,
            (y + 0.5) / fh,
            (x + w - 0.5) / fw,
            (y + h - 0.5) / fh,
        );
        gl.uniform_1_f32(p.turns.as_ref(), f32::from(turns % 4));
        gl.uniform_2_f32(p.apart.as_ref(), apart / fw, apart / fh);
        gl.uniform_1_f32(p.colours.as_ref(), if window { 1.0 } else { 0.0 });
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture.texture));
        dev.bind_quad();
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
    }
    Ok(())
}

impl Parts {
    /// Put `part` of `texture` on the screen the device was made on, or on
    /// `other`, another surface of its (`Device::another_surface`).
    pub(crate) fn show(
        &mut self,
        dev: &Device,
        other: Option<&OtherSurface>,
        texture: &Texture,
        part: &Part,
    ) -> Result<(), String> {
        dev.draw_on(other, || draw(&mut self.program, dev, texture, part, true))
    }

    /// Read `part` of `texture` back into `into`, a pixel after another, the
    /// size of its panel.
    pub(crate) fn read(
        &mut self,
        dev: &Rc<Device>,
        texture: &Texture,
        part: &Part,
        into: &mut Vec<u32>,
    ) -> Result<(), String> {
        let (w, h) = part.panel;
        if !self.drawn.as_ref().is_some_and(|t| (t.w, t.h) == (w, h)) {
            self.drawn = Some(Texture::new(dev, w, h)?);
        }
        let target = self.drawn.as_ref().expect("made above");
        target.bind_target();
        draw(&mut self.program, dev, texture, part, false)?;
        into.resize(w * h, 0);
        target.read(into);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two displays' parts of one frame, read back: each its own, the right
    /// way up, and nothing of the one beside it at the edge between them.
    #[test]
    fn a_part_read_back_is_that_part_and_no_other() {
        let Ok(dev) = Device::headless() else {
            eprintln!("no GPU here: not checked");
            return;
        };
        let dev = Rc::new(dev);
        let (w, h) = (12, 6);
        // Red at the left, green at the right, a white row at its top.
        let frame: Vec<u32> = (0..w * h)
            .map(|n| match (n % w, n / w) {
                (6.., 0) => 0xFFFF_FFFF,
                (6.., _) => 0xFF00_FF00,
                _ => 0xFFFF_0000,
            })
            .collect();
        let texture = Texture::new(&dev, w, h).unwrap();
        texture.upload(&frame);
        let mut parts = Parts::default();
        let mut out = Vec::new();
        let from = View { x: 6, y: 0, w: 6, h: 6 };
        parts.read(&dev, &texture, &Part { from, to: View::whole((6, 6)), panel: (6, 6), turns: 0 }, &mut out).unwrap();
        let expected: Vec<u32> = (0..36).map(|n| if n < 6 { 0xFFFF_FFFF } else { 0xFF00_FF00 }).collect();
        assert_eq!(out, expected);
        // Larger and smaller: no red comes in from beside it.
        for size in [(9, 9), (3, 3)] {
            parts.read(&dev, &texture, &Part { from, to: View::whole(size), panel: size, turns: 0 }, &mut out).unwrap();
            assert_eq!(out.len(), size.0 * size.1);
            assert_eq!(out[size.0 * size.1 - size.0], 0xFF00_FF00, "{size:?}");
            // As much red as blue is the white row smoothed, not the red.
            assert!(out.iter().all(|p| (p >> 16 & 0xFF).abs_diff(p & 0xFF) <= 1), "{size:?} {out:x?}");
        }
        // Drop what is on the device before it.
        drop((parts, texture));
    }
}
