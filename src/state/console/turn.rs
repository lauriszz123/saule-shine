//! The screen turned: a tablet held the other way up, or on its side.
//!
//! `turns` is how many quarter turns clockwise the picture is turned on
//! the panel. The program draws as if the screen were the size it is
//! turned to (wide where the panel is tall, for one or three turns); the
//! frame is turned on its way to the panel, and a touch on the panel is
//! turned back into the program's place.
//!
//! One turn, a panel `pw` wide: the program's top left is at the panel's
//! top right, and its point `(x, y)` at the panel's `(pw - 1 - y, x)`.

/// The size the program draws at, for a panel `w` × `h`.
pub(super) fn turned_size((w, h): (usize, usize), turns: u8) -> (usize, usize) {
    if turns % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// Where the program's point `(x, y)` is on a panel `pw` × `ph`.
pub(super) fn to_panel((x, y): (f64, f64), (pw, ph): (f64, f64), turns: u8) -> (f64, f64) {
    match turns % 4 {
        1 => (pw - 1.0 - y, x),
        2 => (pw - 1.0 - x, ph - 1.0 - y),
        3 => (y, ph - 1.0 - x),
        _ => (x, y),
    }
}

/// The program's point at the panel's point `(px, py)`: [`to_panel`]
/// undone.
pub(super) fn from_panel((px, py): (f64, f64), (pw, ph): (f64, f64), turns: u8) -> (f64, f64) {
    match turns % 4 {
        1 => (py, pw - 1.0 - px),
        2 => (pw - 1.0 - px, ph - 1.0 - py),
        3 => (ph - 1.0 - py, px),
        _ => (px, py),
    }
}

/// Copy `frame` (`w` × `h` pixels, the program's) onto the panel's
/// `bytes` (`pw` × `ph` pixels, `pitch` bytes a row), turned. Rows are
/// walked on the panel, so its memory is written in order.
pub(super) fn copy_turned(
    frame: &[u32],
    (w, h): (usize, usize),
    bytes: &mut [u8],
    pitch: usize,
    (pw, ph): (usize, usize),
    turns: u8,
) {
    let (pwf, phf) = (pw as f64, ph as f64);
    for py in 0..ph {
        let row = &mut bytes[py * pitch..py * pitch + pw * 4];
        for px in 0..pw {
            let (x, y) = from_panel((px as f64, py as f64), (pwf, phf), turns);
            let (x, y) = (x as usize, y as usize);
            let pixel = if x < w && y < h { frame[y * w + x] } else { 0 };
            row[px * 4..px * 4 + 4].copy_from_slice(&pixel.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_comes_back_from_the_panel_where_it_went() {
        let panel = (800.0, 1280.0);
        for turns in 0..4 {
            let (lw, lh) = turned_size((800, 1280), turns);
            for point in [(0.0, 0.0), (10.0, 20.0), (lw as f64 - 1.0, lh as f64 - 1.0)] {
                let there = to_panel(point, panel, turns);
                assert!(there.0 >= 0.0 && there.0 < panel.0 && there.1 >= 0.0 && there.1 < panel.1);
                assert_eq!(from_panel(there, panel, turns), point);
            }
        }
    }

    #[test]
    fn one_turn_puts_the_top_left_at_the_top_right() {
        assert_eq!(to_panel((0.0, 0.0), (800.0, 1280.0), 1), (799.0, 0.0));
        assert_eq!(turned_size((800, 1280), 1), (1280, 800));
    }

    #[test]
    fn a_turned_copy_puts_each_pixel_in_its_place() {
        // A frame 3 wide, 2 high, on a panel 2 wide, 3 high, one turn.
        let frame = [1, 2, 3, 4, 5, 6];
        let mut bytes = vec![0u8; 2 * 3 * 4];
        copy_turned(&frame, (3, 2), &mut bytes, 8, (2, 3), 1);
        let panel: Vec<u32> = bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        // The frame's top row runs down the panel's right edge.
        assert_eq!(panel, vec![4, 1, 5, 2, 6, 3]);
    }
}
