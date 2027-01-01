//! One frame over several displays: which part of it each shows, where on
//! the panel that goes, and how the pointer gets from one to the next.
//!
//! The program draws one frame, as it always has. With several displays it
//! is as large as they are laid out side by side, and each shows a part of
//! it, its [`View`]. The same part on two of them is mirroring. A part that
//! is not the panel's size is drawn as large as fits with its shape kept,
//! black round it ([`fit`]): a display drawn at another scale than the
//! frame's, or a projector mirroring a laptop.

use crate::displays::View;

/// The nearest place in `view` to `(x, y)`.
fn nearest(view: &View, (x, y): (f64, f64)) -> (f64, f64) {
    let within = |v: f64, from: usize, long: usize| v.clamp(from as f64, (from + long.max(1) - 1) as f64);
    (within(x, view.x, view.w), within(y, view.y, view.h))
}

/// Where on a panel `panel` big a part `view` of the frame goes: as large
/// as fits with its shape kept, in the middle. The part's own size where
/// the two are the same, or a pixel apart (a size worked out from a scale
/// and rounded), which is not worth a black line.
pub(super) fn fit(view: View, (pw, ph): (usize, usize)) -> View {
    if view.w == 0 || view.h == 0 {
        return View::whole((pw, ph));
    }
    let by = (pw as f64 / view.w as f64).min(ph as f64 / view.h as f64);
    let size = |v: usize, most: usize| {
        let long = ((v as f64 * by).round() as usize).clamp(1, most);
        // A hair short of the whole panel is the whole panel.
        if most - long <= 2 { most } else { long }
    };
    let (w, h) = (size(view.w, pw), size(view.h, ph));
    View { x: (pw - w) / 2, y: (ph - h) / 2, w, h }
}

/// Where on the panel the frame's point `at` is, `view` shown at `fit`;
/// none where the point is in another display's part.
pub(super) fn on_panel(at: (f64, f64), view: View, fit: View) -> Option<(f64, f64)> {
    view.holds(at).then(|| {
        (
            fit.x as f64 + (at.0 - view.x as f64) * fit.w as f64 / view.w as f64,
            fit.y as f64 + (at.1 - view.y as f64) * fit.h as f64 / view.h as f64,
        )
    })
}

/// What of the frame is at `at` on the panel: [`on_panel`] undone, the
/// nearest of the part where `at` is on the black round it.
pub(super) fn in_frame(at: (f64, f64), view: View, fit: View) -> (f64, f64) {
    let on = |v: f64, from: usize, long: usize, to: usize, wide: usize| {
        let part = (v - from as f64) * wide as f64 / long.max(1) as f64;
        to as f64 + part.clamp(0.0, (wide.max(1) - 1) as f64)
    };
    (on(at.0, fit.x, fit.w, view.x, view.w), on(at.1, fit.y, fit.h, view.y, view.h))
}

/// Where the pointer comes to, moved from `from` to `to` over `views`: there
/// where a display shows it, else at the nearest edge of the display it was
/// on, along which it goes on sliding. Past a corner two displays do not
/// share, it stays on its own.
pub(super) fn moved(from: (f64, f64), to: (f64, f64), views: &[View]) -> (f64, f64) {
    if views.iter().any(|v| v.holds(to)) {
        return to;
    }
    let away = |v: &View| {
        let at = nearest(v, from);
        (at.0 - from.0).hypot(at.1 - from.1)
    };
    let Some(home) = views.iter().filter(|v| v.w > 0).min_by(|a, b| away(a).total_cmp(&away(b))) else {
        return from;
    };
    // Moved fast enough to jump a whole display (or the sliver between two
    // laid out a pixel apart): along each way by itself, one may do.
    let slid = nearest(home, to);
    for at in [(to.0, slid.1), (slid.0, to.1)] {
        if views.iter().any(|v| v.holds(at)) {
            return at;
        }
    }
    slid
}

/// Copy the part `view` of `frame` (`w` pixels a row, `h` rows) into
/// `bytes`, a panel's memory of `panel` pixels with `pitch` bytes a row, at
/// `fit`, black round it. At its own size row by row; at another, each pixel
/// a mix of the four of the frame round its middle.
pub(super) fn copy_part(
    frame: &[u32],
    (w, h): (usize, usize),
    view: View,
    bytes: &mut [u8],
    pitch: usize,
    (pw, ph): (usize, usize),
    fit: View,
) {
    // Never past the frame, which may not be the size asked for yet.
    let view = View {
        x: view.x.min(w),
        y: view.y.min(h),
        w: view.w.min(w - view.x.min(w)),
        h: view.h.min(h - view.y.min(h)),
    };
    let across = if (view.w, view.h) == (fit.w, fit.h) || view.w == 0 { Vec::new() } else { taps(view.w, fit.w) };
    let down = if across.is_empty() || view.h == 0 { Vec::new() } else { taps(view.h, fit.h) };
    for y in 0..ph {
        let row = &mut bytes[y * pitch..y * pitch + pw * 4];
        if y < fit.y || y >= fit.y + fit.h || view.w == 0 || view.h == 0 {
            row.fill(0);
            continue;
        }
        row[..fit.x * 4].fill(0);
        row[(fit.x + fit.w) * 4..].fill(0);
        let out = row[fit.x * 4..(fit.x + fit.w) * 4].as_chunks_mut::<4>().0;
        let line = |n: usize| {
            let from = (view.y + n) * w + view.x;
            &frame[from..from + view.w]
        };
        if across.is_empty() {
            for (pixel, from) in out.iter_mut().zip(line(y - fit.y)) {
                *pixel = from.to_le_bytes();
            }
            continue;
        }
        let (above, below, part) = down[y - fit.y];
        let (above, below) = (line(above), line(below));
        for (pixel, &(left, right, along)) in out.iter_mut().zip(&across) {
            let top = mix(above[left], above[right], along);
            let foot = mix(below[left], below[right], along);
            *pixel = mix(top, foot, part).to_le_bytes();
        }
    }
}

/// For each of `out` pixels, the two of `from` its middle lies between and
/// how far on from the first to the second it is, in 256ths.
fn taps(from: usize, out: usize) -> Vec<(usize, usize, u32)> {
    let by = from as f64 / out as f64;
    (0..out)
        .map(|n| {
            let at = ((n as f64 + 0.5) * by - 0.5).clamp(0.0, (from - 1) as f64);
            let first = at.floor() as usize;
            (first, (first + 1).min(from - 1), ((at - first as f64) * 256.0).round() as u32)
        })
        .collect()
}

/// Two pixels mixed, `part` 256ths of the second: two channels at a time.
fn mix(a: u32, b: u32, part: u32) -> u32 {
    if part == 0 || a == b {
        return a;
    }
    let two = |a: u32, b: u32| ((a & 0x00FF_00FF) * (256 - part) + (b & 0x00FF_00FF) * part) >> 8 & 0x00FF_00FF;
    two(a, b) | two(a >> 8, b >> 8) << 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(x: usize, y: usize, w: usize, h: usize) -> View {
        View { x, y, w, h }
    }

    #[test]
    fn a_part_its_panels_size_is_shown_as_it_is() {
        assert_eq!(fit(view(1920, 0, 1920, 1080), (1920, 1080)), view(0, 0, 1920, 1080));
        // Worked out from a scale and rounded.
        assert_eq!(fit(view(0, 0, 1537, 864), (1920, 1080)), view(0, 0, 1920, 1080));
    }

    #[test]
    fn another_shape_is_put_in_the_middle_with_black_round_it() {
        // A 16:10 laptop on a 16:9 projector, and a wide one on a square.
        assert_eq!(fit(view(0, 0, 1280, 800), (1920, 1080)), view(96, 0, 1728, 1080));
        assert_eq!(fit(view(0, 0, 1920, 1080), (1024, 768)), view(0, 96, 1024, 576));
    }

    #[test]
    fn the_pointer_is_on_the_display_whose_part_it_is_in() {
        let part = view(1920, 0, 2400, 1350);
        let shown = fit(part, (1920, 1080));
        assert_eq!(on_panel((1920.0, 0.0), part, shown), Some((0.0, 0.0)));
        assert_eq!(on_panel((3120.0, 675.0), part, shown), Some((960.0, 540.0)));
        assert_eq!(on_panel((1919.0, 0.0), part, shown), None);
    }

    #[test]
    fn the_pointer_crosses_where_two_displays_touch() {
        // A laptop with a taller one at its right, their tops in line.
        let views = [view(0, 0, 1000, 600), view(1000, 0, 1000, 800)];
        assert_eq!(moved((990.0, 300.0), (1010.0, 305.0), &views), (1010.0, 305.0));
        assert_eq!(moved((1010.0, 300.0), (990.0, 305.0), &views), (990.0, 305.0));
        // Below the laptop's foot there is nothing to cross to: it slides.
        assert_eq!(moved((1005.0, 700.0), (980.0, 710.0), &views), (1000.0, 710.0));
        // Off the outer edges it stays.
        assert_eq!(moved((10.0, 590.0), (-50.0, 700.0), &views), (0.0, 599.0));
        assert_eq!(moved((1990.0, 10.0), (2300.0, -40.0), &views), (1999.0, 0.0));
    }

    #[test]
    fn one_display_holds_the_pointer_as_it_always_did() {
        let views = [view(0, 0, 1024, 600)];
        assert_eq!(moved((5.0, 5.0), (2000.0, -3.0), &views), (1023.0, 0.0));
        assert_eq!(moved((5.0, 5.0), (7.5, 9.0), &views), (7.5, 9.0));
    }

    #[test]
    fn a_part_is_copied_row_by_row_at_its_size() {
        // A frame 4 wide and 2 high; its right half, on a panel 2 by 2.
        let frame = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut bytes = vec![0xEE; 2 * 12];
        copy_part(&frame, (4, 2), view(2, 0, 2, 2), &mut bytes, 12, (2, 2), view(0, 0, 2, 2));
        let row = |y: usize| {
            bytes[y * 12..y * 12 + 8].as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect::<Vec<_>>()
        };
        assert_eq!((row(0), row(1)), (vec![3, 4], vec![7, 8]));
        // What is past the row's end is not touched.
        assert_eq!(&bytes[8..12], &[0xEE; 4]);
    }

    #[test]
    fn a_part_of_another_size_is_smoothed_with_black_round_it() {
        // Two pixels, black and white, over four, on a panel 4 by 3.
        let frame = [0x0000_0000, 0x00FF_FFFF];
        let mut bytes = vec![0xEE; 4 * 3 * 4];
        copy_part(&frame, (2, 1), view(0, 0, 2, 1), &mut bytes, 16, (4, 3), view(0, 1, 4, 1));
        assert!(bytes[..16].iter().chain(&bytes[32..]).all(|&b| b == 0));
        let blues: Vec<u8> = bytes[16..32].iter().step_by(4).copied().collect();
        assert_eq!(blues, [0, 63, 191, 255]);
    }

    #[test]
    fn a_frame_not_yet_the_size_asked_for_is_not_read_past_its_end() {
        let frame = [7u32; 4];
        let mut bytes = vec![0xEE; 2 * 2 * 4];
        copy_part(&frame, (2, 2), view(2, 0, 2, 2), &mut bytes, 8, (2, 2), view(0, 0, 2, 2));
        assert!(bytes.iter().all(|&b| b == 0));
    }
}
