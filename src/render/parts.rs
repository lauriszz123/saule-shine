//! Which displays a frame was drawn on, where there are several: each shows
//! its part of the screen, and one whose part was not touched keeps the
//! picture it has. A film on one display then costs the other nothing.
//!
//! By the clip each draw is made under, which is what a program that paints
//! only what changed sets first. With one display there is nothing to tell
//! apart, and nothing is looked at.

use super::Renderer;
use crate::displays::View;
use crate::raster::Rect;

impl Renderer {
    pub(crate) fn set_parts(&mut self, parts: Vec<View>) {
        self.parts = parts;
        self.parts_drawn = u64::MAX;
        self.screen_dirty = true;
    }

    /// The parts drawn on since this was last asked, a bit each; none where
    /// there is one display.
    pub(crate) fn take_parts(&mut self) -> Option<u64> {
        (!self.parts.is_empty()).then(|| std::mem::take(&mut self.parts_drawn))
    }

    /// The screen is about to be drawn on, or just was, under the clip that
    /// is set.
    pub(super) fn drew_on_screen(&mut self) {
        if self.parts.is_empty() {
            return;
        }
        let clip = self.st.scissor.unwrap_or(Rect::surface(self.screen.w, self.screen.h));
        for (n, part) in self.parts.iter().enumerate().take(64) {
            let (x0, y0) = (part.x as f64, part.y as f64);
            let (x1, y1) = (x0 + part.w as f64, y0 + part.h as f64);
            if clip.x0 < x1 && clip.x1 > x0 && clip.y0 < y1 && clip.y1 > y0 {
                self.parts_drawn |= 1 << n;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_is_on_the_displays_its_clip_reaches() {
        let mut r = Renderer::headless(200, 100);
        assert_eq!(r.take_parts(), None, "one display: nothing is told");
        r.set_parts(vec![View { x: 0, y: 0, w: 100, h: 100 }, View { x: 100, y: 0, w: 100, h: 80 }]);
        assert_eq!(r.take_parts(), Some(u64::MAX), "parts set anew are all drawn");
        let mut draw = |clip: Option<(f64, f64, f64, f64)>| {
            r.set_scissor(clip);
            r.rectangle("fill", 0.0, 0.0, 200.0, 100.0, 0.0, 0.0).unwrap();
            r.take_parts().unwrap()
        };
        assert_eq!(draw(Some((10.0, 10.0, 20.0, 20.0))), 0b01);
        assert_eq!(draw(Some((100.0, 10.0, 20.0, 20.0))), 0b10);
        assert_eq!(draw(Some((90.0, 10.0, 20.0, 20.0))), 0b11);
        // Below the second display's foot there is nothing of it.
        assert_eq!(draw(Some((150.0, 85.0, 20.0, 10.0))), 0);
        assert_eq!(draw(None), 0b11);
    }
}
