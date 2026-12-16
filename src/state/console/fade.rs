//! The pointer put away while a game controller is played with, and back
//! when the mouse or the touchpad moves: faded out after [`HIDE_AFTER`] of
//! the controller's use, over [`HIDING`], and in again over [`SHOWING`].

use std::time::{Duration, Instant};

/// How long a controller is in use before the pointer goes.
pub(super) const HIDE_AFTER: Duration = Duration::from_secs(2);
/// How long the pointer takes to fade out, and to fade in.
pub(super) const HIDING: Duration = Duration::from_millis(300);
pub(super) const SHOWING: Duration = Duration::from_millis(150);

/// The pointer's opacity on its way from one to another.
pub(super) struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    length: Duration,
}

impl Fade {
    /// Shown, and staying.
    pub(super) fn shown() -> Fade {
        Fade { from: 1.0, to: 1.0, start: Instant::now(), length: Duration::ZERO }
    }

    /// On its way to `to` from where it is at `now`: over `length` for the
    /// whole way, and that part of it for part of the way (turned back
    /// halfway, it takes half as long).
    pub(super) fn towards(&mut self, to: f32, length: Duration, now: Instant) {
        let at = self.at(now);
        self.from = at;
        self.to = to;
        self.start = now;
        self.length = length.mul_f32((to - at).abs().min(1.0));
    }

    /// The opacity at `now`, eased in and out.
    pub(super) fn at(&self, now: Instant) -> f32 {
        if self.length.is_zero() {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / self.length.as_secs_f32()).min(1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        self.from + (self.to - self.from) * eased
    }

    /// Whether it is still on its way at `now`.
    pub(super) fn going(&self, now: Instant) -> bool {
        self.at(now) != self.to
    }
}

/// `image`, ARGB with its alpha premultiplied as a hardware cursor's is,
/// at `opacity`.
pub(super) fn faded(image: &mut [u32], opacity: f32) {
    if opacity >= 1.0 {
        return;
    }
    let scale = |channel: u32| ((channel as f32) * opacity).round() as u32;
    for pixel in image {
        let [b, g, r, a] = pixel.to_le_bytes().map(u32::from);
        *pixel = scale(a) << 24 | scale(r) << 16 | scale(g) << 8 | scale(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_fades_out_and_back_in() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut fade = Fade::shown();
        assert_eq!(fade.at(at(0)), 1.0);
        fade.towards(0.0, HIDING, at(0));
        assert!(fade.going(at(100)));
        let middle = fade.at(at(150));
        assert!(middle > 0.3 && middle < 0.7, "{middle}");
        assert_eq!(fade.at(at(300)), 0.0);
        assert!(!fade.going(at(300)));
        fade.towards(1.0, SHOWING, at(1000));
        assert_eq!(fade.at(at(1150)), 1.0);
    }

    #[test]
    fn turned_back_halfway_it_takes_half_as_long() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut fade = Fade::shown();
        fade.towards(0.0, HIDING, at(0));
        fade.towards(1.0, SHOWING, at(150));
        let from = fade.at(at(150));
        assert!(fade.going(at(150 + 30)));
        assert_eq!(fade.at(at(150 + 150)), 1.0, "from {from}");
    }

    #[test]
    fn a_cursor_image_fades_with_its_colours() {
        let mut image = [0xFF00_0000, 0xFFFF_FFFF, 0];
        faded(&mut image, 0.5);
        assert_eq!(image, [0x8000_0000, 0x8080_8080, 0]);
        let mut whole = [0xFFFF_FFFF];
        faded(&mut whole, 1.0);
        assert_eq!(whole, [0xFFFF_FFFF]);
    }
}
