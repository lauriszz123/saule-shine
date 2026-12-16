//! The drawing state machine: current colour and transform, the
//! save/restore stack, and the clear/draw entry points.

use crate::geom::{self, ArcType, LineJoin, Point, Transform};
use crate::raster::{self, BlendMode, Gradient, Rect};

use super::*;

/// The retained graphics state — everything `Graphics.push("all")` saves and
/// `Graphics.reset()` restores.
#[derive(Clone)]
pub(crate) struct GState {
    /// Kept at `f64` so `getColor` returns exactly what `setColor` was given;
    /// it narrows to `f32` only when a [`Paint`](crate::raster::Paint) is built.
    pub(crate) color: [f64; 4],
    /// How much of what is drawn shows: every draw's alpha (its colour's,
    /// a gradient's stops', an image's tint) is multiplied by it. As a
    /// canvas's `globalAlpha`: a group of draws faded with no picture of
    /// its own, where overlapping parts show through each other.
    pub(crate) opacity: f64,
    pub(crate) line_width: f64,
    pub(crate) line_join: LineJoin,
    /// `false` is `setLineStyle("rough")`: hard, aliased edges.
    pub(crate) smooth: bool,
    pub(crate) blend: BlendMode,
    /// Device-space clip. `None` means "the whole render target".
    pub(crate) scissor: Option<Rect>,
    pub(crate) transform: Transform,
    /// Index into [`Renderer::fonts`]; `0` is the lazily-loaded system default.
    pub(crate) font: usize,
    /// Gradient source for fills, or `None` for the flat [`GState::color`].
    pub(crate) gradient: Option<Gradient>,
}

impl Default for GState {
    fn default() -> Self {
        GState {
            color: [1.0, 1.0, 1.0, 1.0],
            opacity: 1.0,
            line_width: 1.0,
            line_join: LineJoin::Miter,
            smooth: true,
            blend: BlendMode::Alpha,
            scissor: None,
            transform: Transform::IDENTITY,
            font: 0,
            gradient: None,
        }
    }
}

/// One `Graphics.push` frame. A bare `push()` is transform-only (matching
/// Love2D); `push("all")` snapshots the whole state.
pub(crate) enum Saved {
    TransformOnly(Transform),
    All(Box<GState>),
}

impl Saved {
    /// Whether restoring this frame would select font slot `idx`.
    ///
    /// Releasing a font a saved state still names would leave `pop()` pointing
    /// at a free slot, so the release is refused instead.
    pub(crate) fn names_font(&self, idx: usize) -> bool {
        match self {
            Saved::TransformOnly(_) => false,
            Saved::All(state) => state.font == idx,
        }
    }
}

/// The longest side, in pixels, of a rounded rectangle the GPU draws as
/// one shape from the atlas and not in pieces.
const SMALL: f64 = 128.0;

/// The most shapes known by what was asked for, before they are forgotten
/// and learnt again.
const MOST_KNOWN: usize = 4096;

impl Renderer {
    pub fn set_color(&mut self, r: f64, g: f64, b: f64, a: f64) {
        self.st.color = [r, g, b, a];
    }

    pub fn color(&self) -> (f64, f64, f64, f64) {
        let c = self.st.color;
        (c[0], c[1], c[2], c[3])
    }

    pub fn set_opacity(&mut self, opacity: f64) {
        self.st.opacity = if opacity.is_nan() { 1.0 } else { opacity.clamp(0.0, 1.0) };
    }

    pub fn opacity(&self) -> f64 {
        self.st.opacity
    }

    pub fn set_background_color(&mut self, r: f64, g: f64, b: f64, a: f64) {
        self.background = [r, g, b, a];
    }

    pub fn background_color(&self) -> (f64, f64, f64, f64) {
        let c = self.background;
        (c[0], c[1], c[2], c[3])
    }

    pub fn set_line_width(&mut self, w: f64) {
        self.st.line_width = w.max(0.0);
    }

    pub fn line_width(&self) -> f64 {
        self.st.line_width
    }

    pub fn set_line_style(&mut self, style: &str) -> Result<(), String> {
        self.st.smooth = match style {
            "smooth" => true,
            "rough" => false,
            other => {
                return Err(format!(
                    "Graphics.setLineStyle: unknown style `{other}` \
                     (expected \"smooth\" or \"rough\")"
                ));
            }
        };
        Ok(())
    }

    pub fn line_style(&self) -> &'static str {
        if self.st.smooth { "smooth" } else { "rough" }
    }

    pub fn set_line_join(&mut self, join: &str) -> Result<(), String> {
        self.st.line_join =
            LineJoin::parse(join).map_err(|e| format!("Graphics.setLineJoin: {e}"))?;
        Ok(())
    }

    pub fn line_join(&self) -> &'static str {
        self.st.line_join.name()
    }

    pub fn set_blend_mode(&mut self, mode: &str) -> Result<(), String> {
        self.st.blend =
            BlendMode::parse(mode).map_err(|e| format!("Graphics.setBlendMode: {e}"))?;
        Ok(())
    }

    pub fn blend_mode(&self) -> &'static str {
        self.st.blend.name()
    }

    pub fn set_default_filter(&mut self, mode: &str) -> Result<(), String> {
        self.linear_filter = match mode {
            "linear" => true,
            "nearest" => false,
            other => {
                return Err(format!(
                    "Graphics.setDefaultFilter: unknown filter `{other}` \
                     (expected \"linear\" or \"nearest\")"
                ));
            }
        };
        Ok(())
    }

    pub fn default_filter(&self) -> &'static str {
        if self.linear_filter {
            "linear"
        } else {
            "nearest"
        }
    }

    /// The device-space bounding box of a local rectangle under the current
    /// transform. Scissors follow the transform, so a clipped scroll view keeps
    /// working when its parent is translated.
    pub(crate) fn device_rect(&self, x: f64, y: f64, w: f64, h: f64) -> Rect {
        let t = &self.st.transform;
        let corners = [
            t.apply(x, y),
            t.apply(x + w, y),
            t.apply(x + w, y + h),
            t.apply(x, y + h),
        ];
        let mut r = Rect {
            x0: f64::INFINITY,
            y0: f64::INFINITY,
            x1: f64::NEG_INFINITY,
            y1: f64::NEG_INFINITY,
        };
        for (px, py) in corners {
            r.x0 = r.x0.min(px);
            r.x1 = r.x1.max(px);
            r.y0 = r.y0.min(py);
            r.y1 = r.y1.max(py);
        }
        r
    }

    /// A clip in device pixels, out to every pixel it touches. A clip cuts
    /// whole pixels, as the GPU's scissor does: one through part of a pixel
    /// (a scroll view at a scale of 1.25) cut text and images on the whole
    /// pixel but rectangles part way, so the fade over a list's end left
    /// the list's last row of pixels at full strength (saule-linux#67).
    fn device_clip(&self, x: f64, y: f64, w: f64, h: f64) -> Rect {
        let r = self.device_rect(x, y, w, h);
        // A hair of rounding error is not a pixel more.
        let out = |v: f64, f: fn(f64) -> f64| {
            let near = v.round();
            if (v - near).abs() < 1e-6 { near } else { f(v) }
        };
        Rect {
            x0: out(r.x0, f64::floor),
            y0: out(r.y0, f64::floor),
            x1: out(r.x1, f64::ceil),
            y1: out(r.y1, f64::ceil),
        }
    }

    /// `None` disables clipping entirely.
    pub fn set_scissor(&mut self, rect: Option<(f64, f64, f64, f64)>) {
        let device = rect.map(|(x, y, w, h)| self.device_clip(x, y, w, h));
        self.st.scissor = device;
    }

    /// Narrow the clip to the intersection with an existing one. This is what
    /// makes nested clipping — a scroll view inside a scroll view — compose.
    pub fn intersect_scissor(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let device = self.device_clip(x, y, w, h);
        self.st.scissor = Some(match self.st.scissor {
            Some(existing) => existing.intersect(&device),
            None => device,
        });
    }

    /// The active clip in the current drawing coordinates, defaulting to the
    /// whole target.
    ///
    /// It has to be in the same coordinates `set_scissor` takes, because the
    /// way to save a clip and put it back is `getScissor` then `setScissor`.
    /// It used to be in device coordinates, which `set_scissor` then
    /// transformed a second time: harmless at scale 1, but under uikit's
    /// Retina `scale(2, 2)` every restored clip landed at twice its place and
    /// size, so views after a clipped one vanished or slid with the window.
    ///
    /// Under a rotation the clip comes back as its bounding box, so a restore
    /// can grow it; under translate and scale, which is what a UI uses, the
    /// round trip is exact. A singular transform has no local space, so the
    /// clip is reported in device coordinates.
    pub fn scissor(&self) -> (f64, f64, f64, f64) {
        let (w, h) = self.target_size();
        let r = self.st.scissor.unwrap_or(Rect::surface(w, h));
        let Some(inverse) = self.st.transform.inverse() else {
            return (r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0);
        };
        let corners = [
            inverse.apply(r.x0, r.y0),
            inverse.apply(r.x1, r.y0),
            inverse.apply(r.x1, r.y1),
            inverse.apply(r.x0, r.y1),
        ];
        let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
        let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (px, py) in corners {
            x0 = x0.min(px);
            x1 = x1.max(px);
            y0 = y0.min(py);
            y1 = y1.max(py);
        }
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// Restore every default: colour, line settings, blend mode, filter,
    /// scissor, transform, gradient, and font selection. Canvases and loaded
    /// fonts survive, since they are resources rather than state.
    pub fn reset(&mut self) {
        self.st = GState::default();
        self.stack.clear();
        self.background = [0.0, 0.0, 0.0, 1.0];
        self.linear_filter = true;
        self.target = None;
    }
}

// ---------------------------------------------------------------------------
// Coordinate system
// ---------------------------------------------------------------------------

impl Renderer {
    pub fn push(&mut self, all: bool) {
        self.stack.push(if all {
            Saved::All(Box::new(self.st.clone()))
        } else {
            Saved::TransformOnly(self.st.transform)
        });
    }

    pub fn pop(&mut self) -> Result<(), String> {
        match self.stack.pop() {
            Some(Saved::TransformOnly(t)) => self.st.transform = t,
            Some(Saved::All(s)) => self.st = *s,
            None => return Err("Graphics.pop: the transform stack is empty".into()),
        }
        Ok(())
    }

    pub fn stack_depth(&self) -> i64 {
        self.stack.len() as i64
    }

    pub fn origin(&mut self) {
        self.st.transform = Transform::IDENTITY;
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.st.transform = self.st.transform.then(&Transform::translation(dx, dy));
    }

    pub fn scale(&mut self, sx: f64, sy: f64) {
        self.st.transform = self.st.transform.then(&Transform::scaling(sx, sy));
    }

    pub fn rotate(&mut self, angle: f64) {
        self.st.transform = self.st.transform.then(&Transform::rotation(angle));
    }

    pub fn shear(&mut self, kx: f64, ky: f64) {
        self.st.transform = self.st.transform.then(&Transform::shearing(kx, ky));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_transform(&mut self, a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) {
        let t = Transform { a, b, c, d, tx, ty };
        self.st.transform = self.st.transform.then(&t);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn replace_transform(&mut self, a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) {
        self.st.transform = Transform { a, b, c, d, tx, ty };
    }

    pub fn transform_point(&self, x: f64, y: f64) -> (f64, f64) {
        self.st.transform.apply(x, y)
    }

    pub fn inverse_transform_point(&self, x: f64, y: f64) -> Result<(f64, f64), String> {
        self.st
            .transform
            .inverse()
            .map(|inv| inv.apply(x, y))
            .ok_or_else(|| {
                "Graphics.inverseTransformPoint: the current transform is not invertible \
                 (a scale factor is zero)"
                    .to_string()
            })
    }
}

// ---------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------

impl Renderer {
    pub fn clear(&mut self, color: Option<(f64, f64, f64, f64)>) {
        let c = narrow(match color {
            Some((r, g, b, a)) => [r, g, b, a],
            None => self.background,
        });
        let (w, h) = self.target_size();
        let clip = match self.st.scissor {
            Some(s) => s.intersect(&Rect::surface(w, h)),
            None => Rect::surface(w, h),
        };
        if self.gpu_clear(c, clip) {
            return;
        }
        self.target_mut().clear(c, clip);
    }

    /// The shared tail of every shape call: transform the path into device
    /// space, then either fill it or expand it into a stroke.
    ///
    /// Both stages write into the renderer's scratch buffers, so a shape costs
    /// no allocation once the buffers have grown to fit the frame's largest.
    pub(crate) fn draw_path(
        &mut self,
        mode: &str,
        local: &[Point],
        closed: bool,
    ) -> Result<(), String> {
        // Copy into the scratch so there is one code path; the copy reuses a
        // grown buffer, so it costs no allocation.
        self.scratch.local.clear();
        self.scratch.local.extend_from_slice(local);
        self.draw_local_path(mode, closed)
    }

    /// [`Renderer::draw_path`] over the path already sitting in
    /// `scratch.local`, which is where the shape builders write.
    pub(crate) fn draw_local_path(&mut self, mode: &str, closed: bool) -> Result<(), String> {
        // Everything read out of `self.st` has to be copied before the fields
        // are split below, since the split borrows the whole struct.
        let t = self.st.transform;
        let join = self.st.line_join;
        // Line width is a local-space quantity in Love2D, so it scales with
        // the transform just like the geometry does.
        let stroke_width = self.st.line_width * t.mean_scale();
        let paint = self.paint();

        let stroking = match mode {
            "fill" => false,
            "line" => true,
            other => {
                return Err(format!(
                    "draw mode must be \"fill\" or \"line\", got `{other}`"
                ));
            }
        };

        let scratch = &mut self.scratch;
        scratch.device.clear();
        scratch
            .device
            .extend(scratch.local.iter().map(|&(x, y)| t.apply(x, y)));

        if stroking {
            geom::stroke_into(
                &scratch.device,
                closed,
                stroke_width,
                join,
                &mut scratch.stroke,
                &mut scratch.paths,
            );
        } else {
            scratch.paths.begin();
            scratch.paths.push_slice(&scratch.device);
        }

        self.fill_scratch_paths(&paint);
        Ok(())
    }

    /// Fill the device-space paths in the scratch buffers with `paint`: on
    /// the GPU when it can, else on the CPU.
    pub(crate) fn fill_scratch_paths(&mut self, paint: &raster::Paint) {
        if self.gpu_fill(paint) {
            return;
        }
        // The scratch buffers and the destination surface are both borrowed
        // for the duration of the fill, so the fields are destructured to make
        // the two provably disjoint.
        self.touch_cpu(self.which_target());
        let Renderer {
            screen,
            screen_dirty,
            canvases,
            target,
            scratch,
            ..
        } = self;
        let surf = surface_of(screen, screen_dirty, canvases, *target);
        raster::fill_paths_with(surf, scratch.paths.paths(), paint, &mut scratch.fill);
    }

    /// Segment budget for a curve of local radius `r` under the current
    /// transform.
    pub(crate) fn segments_for(&self, r: f64) -> usize {
        geom::curve_segments(r * self.st.transform.mean_scale())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn rectangle(
        &mut self,
        mode: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        rx: f64,
        ry: f64,
    ) -> Result<(), String> {
        // Rounded, its coverage is worked out from its measures, whatever
        // its size and wherever on a pixel it lands.
        if (rx > 0.0 || ry > 0.0) && self.round(mode, x, y, w, h, rx, ry) {
            return Ok(());
        }
        // A small one the GPU draws is one shape from the atlas, found by
        // its size and where on a pixel it starts: a key cap, an icon's
        // tile, a pill. In pieces it was eight shapes for an outline.
        let small = self.on_gpu() && {
            let t = self.st.transform;
            (w * t.a).abs() <= SMALL && (h * t.d).abs() <= SMALL
        };
        if small && (rx > 0.0 || ry > 0.0) {
            let dims = [w, h, rx, ry];
            return self.draw_known(mode, 1, &dims, (x, y), |r| {
                let segs = r.segments_for(rx.abs().max(ry.abs()));
                geom::rounded_rect_path_into(x, y, w, h, rx, ry, segs, &mut r.scratch.local);
            });
        }
        if mode == "line" && self.outline_in_pieces(x, y, w, h, rx, ry)? {
            return Ok(());
        }
        if mode == "fill" && self.rounded_fill_in_pieces(x, y, w, h, rx, ry)? {
            return Ok(());
        }
        self.rectangle_path(mode, x, y, w, h, rx, ry)
    }

    /// A rectangle with rounded corners filled or outlined (`mode`), its
    /// coverage worked out from its measures (`raster::Round`) by the GPU
    /// (`gpu_fill_round`) or else the CPU (`raster::fill_round`), not from a
    /// path of straight pieces: its arcs are arcs, the two draw it alike,
    /// and a moving one is never a new shape to keep. Through a transform
    /// that only moves and scales (an outline: by as much each way), with
    /// both radii set, as a path has them. False, with nothing drawn,
    /// otherwise, and where a GPU is there but cannot: it is drawn as a
    /// path.
    #[allow(clippy::too_many_arguments)]
    fn round(&mut self, mode: &str, x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> bool {
        let t = self.st.transform;
        if t.b != 0.0 || t.c != 0.0 || t.a <= 0.0 || t.d <= 0.0 {
            return false;
        }
        let line = match mode {
            "fill" => 0.0,
            "line" if (t.a - t.d).abs() <= 1e-9 * t.a.max(t.d) && self.st.line_width > 0.0 => {
                self.st.line_width * t.a
            }
            _ => return false,
        };
        let (x, w) = if w < 0.0 { (x + w, -w) } else { (x, w) };
        let (y, h) = if h < 0.0 { (y + h, -h) } else { (y, h) };
        // The same clamping `rounded_rect_path_into` does: a radius only
        // counts when both are set.
        let (rx, ry) = (rx.abs().min(w * 0.5), ry.abs().min(h * 0.5));
        if rx <= 0.0 || ry <= 0.0 || !(x + y + w + h).is_finite() {
            return false;
        }
        let round = raster::Round {
            centre: t.apply(x + w * 0.5, y + h * 0.5),
            half: (w * 0.5 * t.a, h * 0.5 * t.d),
            radii: (rx * t.a, ry * t.d),
            line,
        };
        let paint = self.paint();
        if self.on_gpu() {
            // Where the GPU cannot (a shader too long for the chip, a
            // scissor on parts of pixels), the way it drew before: its target
            // stays on the GPU, not brought back for the CPU to draw on.
            return self.gpu_fill_round(&paint, &round);
        }
        self.touch_cpu(self.which_target());
        let Renderer {
            screen,
            screen_dirty,
            canvases,
            target,
            scratch,
            ..
        } = self;
        let surf = surface_of(screen, screen_dirty, canvases, *target);
        raster::fill_round(surf, &round, &paint, &mut scratch.fill);
        true
    }

    /// Draw the closed shape `build` makes the outline of, which is wholly
    /// said by `kind` (which sort of shape) and `dims` (its measures) at
    /// `at`: from the shape atlas, by those alone, when it has been drawn
    /// before at the same part of a pixel (`gpu_fill_known`), and by
    /// making its outline otherwise, after which it is known.
    fn draw_known(
        &mut self,
        mode: &str,
        kind: u64,
        dims: &[f64],
        at: (f64, f64),
        build: impl FnOnce(&mut Self),
    ) -> Result<(), String> {
        let t = self.st.transform;
        let line = match mode {
            "fill" => Some(false),
            "line" => Some(true),
            _ => None,
        };
        // Only where the same asking gives the same coverage: on the GPU,
        // through a transform that moves and scales.
        let simple = self.on_gpu() && t.b == 0.0 && t.c == 0.0 && t.a > 0.0 && t.d > 0.0;
        let named = line.filter(|_| simple).map(|line| {
            // Measures on a grid of 256ths of a pixel, as outlines are told
            // apart. Where on its pixel it starts, on a grid of quarters: a
            // shape that moves (a page of icons under a finger, a card
            // sliding) lands on a new 256th nearly every frame, and each
            // was a shape worked out anew on the processor, and kept, until
            // the atlas filled and started again, glyphs and all. In
            // quarters it is at most sixteen, and a quarter of a pixel off
            // is not seen: the place, in quarters, is its pixel (the anchor)
            // and which quarter of it.
            let grid = |v: f64| (v * 256.0).round() as i64 as u64;
            let (px, py) = t.apply(at.0, at.1);
            let (qx, qy) = ((px * 4.0).round() as i64, (py * 4.0).round() as i64);
            let anchor = (qx.div_euclid(4) as f64, qy.div_euclid(4) as f64);
            let mix = |hash: u64, value: u64| {
                (hash.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95)
            };
            let mut hash = mix(kind, u64::from(line));
            for value in [qx.rem_euclid(4) as u64, qy.rem_euclid(4) as u64, t.a.to_bits(), t.d.to_bits()] {
                hash = mix(hash, value);
            }
            for &measure in dims {
                hash = mix(hash, grid(measure));
            }
            if line {
                hash = mix(hash, self.st.line_width.to_bits());
                hash = mix(hash, self.st.line_join as u64);
            }
            (hash, (anchor.0 as i64, anchor.1 as i64))
        });
        if let Some((known, anchor)) = named {
            let paint = self.paint();
            if self.gpu_fill_known(known, anchor, &paint) == Some(true) {
                return Ok(());
            }
        }
        self.kept_whole = None;
        build(self);
        self.draw_local_path(mode, true)?;
        if let (Some((known, anchor)), Some(whole)) = (named, self.kept_whole.take()) {
            // Not without end: a shape that moves by parts of a pixel is a
            // new one at each, and is found by its outline all the same.
            if self.known.len() >= MOST_KNOWN {
                self.known.clear();
            }
            self.known.insert(
                known,
                mirror::Known {
                    dx: whole.dx - anchor.0,
                    dy: whole.dy - anchor.1,
                    ..whole
                },
            );
        }
        Ok(())
    }

    /// A large `rectangle("fill", …)` with rounded corners drawn in pieces:
    /// three plain rectangles (the middle from side to side, and what is
    /// above and below it between the corners) and the path itself only in
    /// the four corners.
    ///
    /// A rounded rectangle is most of what a UI draws — every card, panel
    /// and window — and as one path its coverage is worked out pixel by
    /// pixel on the CPU, all of it, though only its corners are anything
    /// but full. A plain rectangle needs none of that (the GPU works its
    /// coverage out itself; the CPU has a fast path), and a corner is a few
    /// dozen pixels, so a card costs its corners rather than its area: the
    /// first time one of a new size is drawn — a pane opening, a window
    /// being resized — no longer stops for it.
    ///
    /// The pixels are the path's own, as with `outline_in_pieces`: the
    /// pieces meet on whole pixels, so none is drawn by two.
    ///
    /// Only for one large enough to be worth seven draws for one, in a
    /// plain colour, while the transform moves and scales; returns whether
    /// it drew, and if not, the caller draws the path.
    fn rounded_fill_in_pieces(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        rx: f64,
        ry: f64,
    ) -> Result<bool, String> {
        /// The area, in pixels, from which pieces are worth it.
        const LARGE: f64 = 64.0 * 64.0;

        let t = self.st.transform;
        if t.b != 0.0 || t.c != 0.0 || t.a <= 0.0 || t.d <= 0.0 || self.st.gradient.is_some() {
            return Ok(false);
        }
        let (x, w) = if w < 0.0 { (x + w, -w) } else { (x, w) };
        let (y, h) = if h < 0.0 { (y + h, -h) } else { (y, h) };
        // The same clamping `rounded_rect_path_into` does: a radius only
        // counts when both are set.
        let (rx, ry) = (rx.abs().min(w * 0.5), ry.abs().min(h * 0.5));
        if rx <= 0.0 || ry <= 0.0 {
            return Ok(false);
        }

        let (left, top) = t.apply(x, y);
        let (right, bottom) = t.apply(x + w, y + h);
        if (right - left) * (bottom - top) < LARGE {
            return Ok(false);
        }
        // Where the sides are straight: past the curves, on whole pixels.
        let x0 = (left + rx * t.a).ceil();
        let x1 = (right - rx * t.a).floor();
        let y0 = (top + ry * t.d).ceil();
        let y1 = (bottom - ry * t.d).floor();
        if x0 >= x1 || y0 >= y1 {
            return Ok(false);
        }

        self.fill_device(left, y0, right, y1)?;
        self.fill_device(x0, top, x1, y0)?;
        self.fill_device(x0, y1, x1, bottom)?;

        let far = f64::INFINITY;
        let corners = [
            Rect { x0: -far, y0: -far, x1: x0, y1: y0 },
            Rect { x0: x1, y0: -far, x1: far, y1: y0 },
            Rect { x0: x1, y0: y1, x1: far, y1: far },
            Rect { x0: -far, y0: y1, x1: x0, y1: far },
        ];
        let scissor = self.st.scissor;
        let (tw, th) = self.target_size();
        let within = scissor.unwrap_or(Rect::surface(tw, th));
        for corner in corners {
            self.st.scissor = Some(within.intersect(&corner));
            // The piece is this corner, whatever the scissor leaves of it.
            self.piece = Some(corner);
            let drawn = self.rectangle_path("fill", x, y, w, h, rx, ry);
            self.piece = None;
            self.st.scissor = scissor;
            drawn?;
        }
        Ok(true)
    }

    /// `rectangle` the general way: the whole outline as one path through
    /// the filler.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rectangle_path(
        &mut self,
        mode: &str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        rx: f64,
        ry: f64,
    ) -> Result<(), String> {
        if rx > 0.0 || ry > 0.0 {
            let segs = self.segments_for(rx.abs().max(ry.abs()));
            geom::rounded_rect_path_into(x, y, w, h, rx, ry, segs, &mut self.scratch.local);
        } else {
            geom::rect_path_into(x, y, w, h, &mut self.scratch.local);
        }
        self.draw_local_path(mode, true)
    }

    /// `rectangle("line", …)` drawn in pieces: each straight side filled as
    /// a thin rectangle, and the stroked path itself only near the corners.
    ///
    /// The filler walks every row of a shape's bounding box from its left
    /// edge to its right, the empty inside of an outline included, so a
    /// window-sized outline cost about what filling the window did. A thin
    /// rectangle takes the filler's fast path instead, and the corners are
    /// small.
    ///
    /// The pixels are the path's own. Each corner is the real stroke,
    /// clipped to a box around the corner that ends on a pixel boundary,
    /// and the sides run from one box to the next, where the stroke is
    /// straight. So no pixel is drawn by two pieces, which would show as a
    /// faint notch on a see-through or half-pixel line.
    ///
    /// Only while the transform moves and scales (no turning or flipping);
    /// returns whether it drew, and if not, the caller draws the path.
    fn outline_in_pieces(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        rx: f64,
        ry: f64,
    ) -> Result<bool, String> {
        let t = self.st.transform;
        if t.b != 0.0 || t.c != 0.0 || t.a <= 0.0 || t.d <= 0.0 || self.st.line_width <= 0.0 {
            return Ok(false);
        }

        let (x, w) = if w < 0.0 { (x + w, -w) } else { (x, w) };
        let (y, h) = if h < 0.0 { (y + h, -h) } else { (y, h) };
        // The same clamping `rounded_rect_path_into` does: a radius only
        // counts when both are set.
        let (rx, ry) = match (rx.abs().min(w * 0.5), ry.abs().min(h * 0.5)) {
            (rx, ry) if rx > 0.0 && ry > 0.0 => (rx, ry),
            _ => (0.0, 0.0),
        };

        // In device pixels from here: the stroke is as wide on screen
        // whatever the scale, so its sides are worked out on screen too.
        let half = self.st.line_width * t.mean_scale() / 2.0;
        let (left, top) = t.apply(x, y);
        let (right, bottom) = t.apply(x + w, y + h);
        let (curve_x, curve_y) = (rx * t.a, ry * t.d);

        // Where the straight parts start and end: past the curves and past
        // the sides crossing them (or the top and the left side would both
        // draw the corner of a square one), moved out to whole pixels.
        let (inset_x, inset_y) = (curve_x.max(half), curve_y.max(half));
        let x0 = (left + inset_x).ceil();
        let x1 = (right - inset_x).floor();
        let y0 = (top + inset_y).ceil();
        let y1 = (bottom - inset_y).floor();
        if x0 >= x1 || y0 >= y1 {
            return Ok(false);
        }

        self.fill_device(x0, top - half, x1, top + half)?;
        self.fill_device(x0, bottom - half, x1, bottom + half)?;
        self.fill_device(left - half, y0, left + half, y1)?;
        self.fill_device(right - half, y0, right + half, y1)?;

        let far = f64::INFINITY;
        let corners = [
            Rect { x0: -far, y0: -far, x1: x0, y1: y0 },
            Rect { x0: x1, y0: -far, x1: far, y1: y0 },
            Rect { x0: x1, y0: y1, x1: far, y1: far },
            Rect { x0: -far, y0: y1, x1: x0, y1: far },
        ];
        let scissor = self.st.scissor;
        let (tw, th) = self.target_size();
        let within = scissor.unwrap_or(Rect::surface(tw, th));
        for corner in corners {
            self.st.scissor = Some(within.intersect(&corner));
            // The piece is this corner, whatever the scissor leaves of it.
            self.piece = Some(corner);
            let drawn = self.rectangle_path("line", x, y, w, h, rx, ry);
            self.piece = None;
            self.st.scissor = scissor;
            drawn?;
        }
        Ok(true)
    }

    /// Fill the device-space box from `(x0, y0)` to `(x1, y1)`.
    fn fill_device(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) -> Result<(), String> {
        let t = self.st.transform;
        let (lx, ly) = ((x0 - t.tx) / t.a, (y0 - t.ty) / t.d);
        let (lw, lh) = ((x1 - x0) / t.a, (y1 - y0) / t.d);
        geom::rect_path_into(lx, ly, lw, lh, &mut self.scratch.local);
        self.draw_local_path("fill", true)
    }

    pub fn circle(
        &mut self,
        mode: &str,
        x: f64,
        y: f64,
        radius: f64,
        segments: Option<i64>,
    ) -> Result<(), String> {
        self.ellipse(mode, x, y, radius, radius, segments)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ellipse(
        &mut self,
        mode: &str,
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        segments: Option<i64>,
    ) -> Result<(), String> {
        // Smooth (no number of sides asked for), it is a rectangle rounded
        // all the way.
        let (ax, ay) = (rx.abs(), ry.abs());
        if segments.is_none() && self.round(mode, x - ax, y - ay, 2.0 * ax, 2.0 * ay, rx, ry) {
            return Ok(());
        }
        let segs = match segments {
            Some(n) if n >= 3 => n as usize,
            Some(n) => return Err(format!("segment count must be at least 3, got {n}")),
            None => self.segments_for(rx.abs().max(ry.abs())),
        };
        let dims = [rx, ry, segs as f64];
        self.draw_known(mode, 2, &dims, (x, y), |r| {
            geom::ellipse_path_into(x, y, rx, ry, segs, &mut r.scratch.local);
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn arc(
        &mut self,
        mode: &str,
        x: f64,
        y: f64,
        radius: f64,
        angle1: f64,
        angle2: f64,
        arctype: &str,
    ) -> Result<(), String> {
        let kind = ArcType::parse(arctype)?;
        let segs = self.segments_for(radius);
        let closed = geom::arc_path_into(
            x,
            y,
            radius,
            angle1,
            angle2,
            segs,
            kind,
            &mut self.scratch.local,
        );
        self.draw_local_path(mode, closed)
    }

    pub fn polygon(&mut self, mode: &str, points: &[Point]) -> Result<(), String> {
        if points.len() < 3 {
            return Err("need at least 3 points".into());
        }
        self.draw_path(mode, points, true)
    }

    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64) -> Result<(), String> {
        self.draw_path("line", &[(x1, y1), (x2, y2)], false)
    }

    pub fn polyline(&mut self, points: &[Point]) -> Result<(), String> {
        if points.len() < 2 {
            return Err("need at least 2 points".into());
        }
        self.draw_path("line", points, false)
    }

    /// Draw one-pixel points. Each lands on the device pixel containing the
    /// transformed position, so points stay crisp under any transform.
    pub fn points(&mut self, points: &[Point]) {
        let t = self.st.transform;
        let paint = self.paint();

        let scratch = &mut self.scratch;
        scratch.paths.begin();
        for &(x, y) in points {
            let (dx, dy) = t.apply(x, y);
            let (px, py) = (dx.floor(), dy.floor());
            scratch.paths.push().extend_from_slice(&[
                (px, py),
                (px + 1.0, py),
                (px + 1.0, py + 1.0),
                (px, py + 1.0),
            ]);
        }

        self.fill_scratch_paths(&paint);
    }
}

/// Narrow a state colour to the rasterizer's working precision.
pub(crate) fn narrow(c: [f64; 4]) -> [f32; 4] {
    [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]
}
