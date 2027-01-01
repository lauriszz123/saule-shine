//! The glyph atlas: every glyph the GPU has drawn, rasterized once by the
//! CPU (fontdue, through `FontRes`) and kept in one texture, so a line of
//! text is one draw from one texture.
//!
//! Glyphs are packed in shelves (rows as tall as their tallest glyph), each
//! with a border of empty texels: a glyph drawn scaled or turned is
//! filtered, and the filter must read nothing but zero past its edges, as
//! the CPU's sampler does. When the atlas is full it grows, up to a limit,
//! and past that starts again empty: glyphs come back as they are drawn.

use std::collections::HashMap;

use glow::HasContext;

/// Empty texels around each glyph.
pub(crate) const BORDER: usize = 2;

const START: usize = 512;
/// As large as an atlas is ever made, where the chip takes textures that
/// large; on one that does not (2048 a side on Intel's third generation)
/// the chip's own limit, asked for when the atlas is made. Grown past
/// what the chip takes, an atlas could not be made anew at all, and
/// nothing more was ever kept in it.
const LARGEST: usize = 4096;

/// Which glyph: its font (slot and tag, so a released font's glyphs are
/// never taken for a new font's) and its character.
pub(crate) type GlyphKey = (u64, char);

pub(crate) struct Atlas {
    pub(crate) texture: glow::Texture,
    pub(crate) size: usize,
    /// Four bytes a texel, colour and alpha (pictures: see
    /// `Renderer::gpu_blit_batched`), and not one, coverage.
    colour: bool,
    /// The largest it may grow to: [`LARGEST`], or less on a chip whose
    /// textures stop short of that.
    largest: usize,
    /// Where each glyph is: the corner of its pixels (inside the border).
    places: HashMap<GlyphKey, (usize, usize)>,
    /// The shelf being filled: its top, how far along it is, and its height.
    shelf_y: usize,
    shelf_x: usize,
    shelf_h: usize,
    /// What has been given a place and not yet sent to the texture: each
    /// cell's corner, its size and its texels. See [`Atlas::commit`].
    waiting: Vec<(usize, usize, usize, usize, Vec<u8>)>,
    /// The whole texture as it was sent, where it has to be sent in large
    /// pieces (`device::small_ones_lock_up`); empty elsewhere.
    sent: Vec<u8>,
}

impl Atlas {
    /// An atlas of coverage, one byte a texel: glyphs and shapes.
    pub(crate) fn new(gl: &glow::Context) -> Result<Atlas, String> {
        Atlas::made(gl, false)
    }

    /// An atlas of pictures, four bytes a texel as a texture holds them.
    /// The border round each is its own edge, repeated, not nothing: a
    /// picture drawn larger or smaller is filtered, and at its edge the
    /// filter has to find the edge, as the CPU's sampler, which keeps to
    /// the picture, does.
    pub(crate) fn of_colour(gl: &glow::Context) -> Result<Atlas, String> {
        Atlas::made(gl, true)
    }

    fn made(gl: &glow::Context, colour: bool) -> Result<Atlas, String> {
        let texture = make_texture(gl, START, colour)?;
        // SAFETY: a GL call on the current context.
        let limit = unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) };
        Ok(Atlas {
            texture,
            size: START,
            colour,
            largest: usize::try_from(limit).map_or(START, |limit| limit.clamp(START, LARGEST)),
            places: HashMap::new(),
            shelf_y: 0,
            shelf_x: 0,
            shelf_h: 0,
            waiting: Vec::new(),
            sent: Vec::new(),
        })
    }

    /// Send what has been placed since the last time to the texture:
    /// called by whoever is about to draw from it.
    ///
    /// Not as each is placed. Writing into a texture the chip is still
    /// drawing from waits for the chip to finish, on a driver that has no
    /// other way to do it (Mesa's for Intel's third generation), and a
    /// frame that brought five new shapes stopped five times, thirty
    /// milliseconds and more each on a GMA 3150, in the middle of being
    /// drawn. Sent together they are one such wait at the most, and none
    /// when nothing has drawn from the atlas since the frame before was
    /// finished, which is the usual case: what a frame draws waits in the
    /// batch, and is sent after its shapes are.
    pub(crate) fn commit(&mut self, gl: &glow::Context) {
        if self.waiting.is_empty() {
            return;
        }
        if super::small_ones_lock_up() {
            self.merge();
        }
        // SAFETY: GL calls on the current context; each region is inside
        // the texture (`fits` checked it as it was placed).
        unsafe {
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let format = if self.colour { glow::RGBA } else { super::one_channel(gl).1 };
            for (x, y, cw, ch, texels) in self.waiting.drain(..) {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    x as i32,
                    y as i32,
                    cw as i32,
                    ch as i32,
                    format,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&texels)),
                );
            }
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.active_texture(glow::TEXTURE0);
        }
    }

    /// Make one piece of all that waits: whole rows of the texture, enough of
    /// them for the driver to send without a small buffer.
    fn merge(&mut self) {
        let texel = if self.colour { 4 } else { 1 };
        let row = self.size * texel;
        self.sent.resize(row * self.size, 0);
        let (mut top, mut bottom) = (self.size, 0);
        for (x, y, cw, ch, texels) in self.waiting.drain(..) {
            for (i, from) in texels.chunks_exact(cw * texel).enumerate() {
                let at = (y + i) * row + x * texel;
                self.sent[at..at + from.len()].copy_from_slice(from);
            }
            (top, bottom) = (top.min(y), bottom.max(y + ch));
        }
        let rows = (bottom - top).max(super::CUT / row + 1).min(self.size);
        let top = top.min(self.size - rows);
        self.waiting.push((0, top, self.size, rows, self.sent[top * row..(top + rows) * row].to_vec()));
    }

    pub(crate) fn delete(&self, gl: &glow::Context) {
        // SAFETY: made on this context.
        unsafe { gl.delete_texture(self.texture) };
    }

    /// Where `key` is, if it has been placed.
    pub(crate) fn get(&self, key: GlyphKey) -> Option<(usize, usize)> {
        self.places.get(&key).copied()
    }

    /// Where glyph `key` is, `mask` (`w` × `h` coverage bytes) uploaded the
    /// first time. `None` for a glyph too large for any atlas, which the
    /// caller then draws another way. `Some(true)` in the second field when
    /// making room emptied the atlas: places handed out before are gone.
    pub(crate) fn place(
        &mut self,
        gl: &glow::Context,
        key: GlyphKey,
        mask: &[u8],
        w: usize,
        h: usize,
    ) -> Option<((usize, usize), bool)> {
        if let Some(&at) = self.places.get(&key) {
            return Some((at, false));
        }
        let (cw, ch) = (w + 2 * BORDER, h + 2 * BORDER);
        if cw > self.largest || ch > self.largest {
            return None;
        }
        let mut emptied = false;
        if !self.fits(cw, ch) {
            // Bigger if it can be, else the same size, empty.
            let size = if self.size < self.largest { self.size * 2 } else { self.size };
            let texture = make_texture(gl, size, self.colour).ok()?;
            self.delete(gl);
            self.texture = texture;
            self.size = size;
            self.places.clear();
            self.shelf_y = 0;
            self.shelf_x = 0;
            self.shelf_h = 0;
            // What waited was for the texture that has just gone.
            self.waiting.clear();
            self.sent.clear();
            emptied = true;
            if !self.fits(cw, ch) {
                return self.place(gl, key, mask, w, h).map(|(at, _)| (at, true));
            }
        }
        if self.shelf_x + cw > self.size {
            self.shelf_y += self.shelf_h;
            self.shelf_x = 0;
            self.shelf_h = 0;
        }
        let corner = (self.shelf_x, self.shelf_y);
        self.shelf_x += cw;
        self.shelf_h = self.shelf_h.max(ch);

        // The glyph with its border, zeroes all round; a picture with its
        // edge repeated out into it.
        let texel = if self.colour { 4 } else { 1 };
        let mut padded = vec![0u8; cw * ch * texel];
        for row in 0..ch {
            let from_row = if self.colour {
                row.clamp(BORDER, BORDER + h - 1) - BORDER
            } else {
                row.wrapping_sub(BORDER)
            };
            if from_row >= h {
                continue;
            }
            let from = &mask[from_row * w * texel..(from_row + 1) * w * texel];
            let at = row * cw * texel;
            padded[at + BORDER * texel..at + (BORDER + w) * texel].copy_from_slice(from);
            if self.colour {
                let (first, last) = (&from[..texel], &from[(w - 1) * texel..]);
                for column in 0..BORDER {
                    padded[at + column * texel..at + (column + 1) * texel].copy_from_slice(first);
                    let right = at + (BORDER + w + column) * texel;
                    padded[right..right + texel].copy_from_slice(last);
                }
            }
        }
        self.waiting.push((corner.0, corner.1, cw, ch, padded));
        let at = (corner.0 + BORDER, corner.1 + BORDER);
        self.places.insert(key, at);
        Some((at, emptied))
    }

    /// Whether a `w` × `h` glyph or shape fits without the atlas being
    /// made anew (grown or emptied), which would move what is in it.
    pub(crate) fn has_room(&self, w: usize, h: usize) -> bool {
        self.fits(w + 2 * BORDER, h + 2 * BORDER)
    }

    /// Whether a `cw` × `ch` cell fits on this shelf or a new one.
    fn fits(&self, cw: usize, ch: usize) -> bool {
        if cw > self.size {
            return false;
        }
        let y = if self.shelf_x + cw > self.size {
            self.shelf_y + self.shelf_h
        } else {
            self.shelf_y
        };
        y + ch <= self.size
    }
}

fn make_texture(gl: &glow::Context, size: usize, colour: bool) -> Result<glow::Texture, String> {
    // SAFETY: GL calls on the current context.
    unsafe {
        let texture = gl.create_texture().map_err(|e| format!("GL texture: {e}"))?;
        gl.active_texture(glow::TEXTURE1);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        // Zeroed, so the borders between glyphs read as nothing.
        let zeros = vec![0u8; size * size * if colour { 4 } else { 1 }];
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        let (internal, format) = if colour {
            (glow::RGBA as i32, glow::RGBA)
        } else {
            super::one_channel(gl)
        };
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal,
            size as i32,
            size as i32,
            0,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&zeros)),
        );
        if !colour {
            super::spread_red(gl);
        }
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.active_texture(glow::TEXTURE0);
        Ok(texture)
    }
}
