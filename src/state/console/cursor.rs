//! The mouse cursor on the bare screen: its images, and drawing them.
//!
//! There is no desktop to draw a cursor for us, so Shine has two ways:
//!
//! - a **hardware cursor**: the display controller lays a small image over
//!   the screen and moves it by itself, so moving the mouse costs nothing
//!   and needs no new frame. Intel's i915 has one (the netbook's GMA 3150).
//! - **drawn into the frame** when the driver has none (QEMU's bochs): the
//!   image is painted over each frame as it goes to the screen, and a
//!   moved mouse means a new frame.
//!
//! The images are written out as text below: `#` is the outline, `.` the
//! fill, and a space is transparent.

use crate::pointer::Cursor;

pub(super) struct Shape {
    rows: &'static [&'static str],
    /// The pixel that is the pointer's position.
    pub hotspot: (i32, i32),
}

const ARROW: Shape = Shape {
    rows: &[
        "#",
        "##",
        "#.#",
        "#..#",
        "#...#",
        "#....#",
        "#.....#",
        "#......#",
        "#.......#",
        "#........#",
        "#.........#",
        "#......#####",
        "#...#..#",
        "#..# #..#",
        "#.#  #..#",
        "##    #..#",
        "#     #..#",
        "       ##",
    ],
    hotspot: (0, 0),
};

const IBEAM: Shape = Shape {
    rows: &[
        "### ###", "#..#..#", " ##.## ", "  #.#  ", "  #.#  ", "  #.#  ", "  #.#  ", "  #.#  ",
        "  #.#  ", "  #.#  ", "  #.#  ", "  #.#  ", "  #.#  ", " ##.## ", "#..#..#", "### ###",
    ],
    hotspot: (3, 8),
};

const CROSSHAIR: Shape = Shape {
    rows: &[
        "    ###    ",
        "    #.#    ",
        "    #.#    ",
        "    #.#    ",
        "#####.#####",
        "#.........#",
        "#####.#####",
        "    #.#    ",
        "    #.#    ",
        "    #.#    ",
        "    ###    ",
    ],
    hotspot: (5, 5),
};

const RESIZE_LEFT_RIGHT: Shape = Shape {
    rows: &[
        "    ###       ###",
        "   ##.#       #.##",
        "  ##..#       #..##",
        " ##...#########...##",
        "##.................#",
        "#..................#",
        "##.................#",
        " ##...#########...##",
        "  ##..#       #..##",
        "   ##.#       #.##",
        "    ###       ###",
    ],
    hotspot: (10, 5),
};

const RESIZE_UP_DOWN: Shape = Shape {
    rows: &[
        "   #####",
        "  ##...##",
        " ##.....##",
        "##.......##",
        "#.........#",
        "####...####",
        "   #...#",
        "   #...#",
        "   #...#",
        "   #...#",
        "   #...#",
        "   #...#",
        "   #...#",
        "####...####",
        "#.........#",
        "##.......##",
        " ##.....##",
        "  ##...##",
        "   #####",
    ],
    hotspot: (5, 9),
};

const RESIZE_DIAGONAL_DOWN: Shape = Shape {
    rows: &[
        "########",
        "#......#",
        "#.....##",
        "#....##",
        "#.....##",
        "#..#...##",
        "#.###...##",
        "### ##...## ###",
        "     ##...###.#",
        "      ##...#..#",
        "       ##.....#",
        "        ##....#",
        "       ##.....#",
        "       #......#",
        "       ########",
    ],
    hotspot: (7, 7),
};

const RESIZE_DIAGONAL_UP: Shape = Shape {
    rows: &[
        "       ########",
        "       #......#",
        "       ##.....#",
        "        ##....#",
        "       ##.....#",
        "      ##...#..#",
        "     ##...###.#",
        "### ##...## ###",
        "#.###...##",
        "#..#...##",
        "#.....##",
        "#....##",
        "#.....##",
        "#......#",
        "########",
    ],
    hotspot: (7, 7),
};

const RESIZE_ALL: Shape = Shape {
    rows: &[
        "        #####",
        "       ##...##",
        "      ##.....##",
        "     ##.......##",
        "    ##.........##",
        "   ##.###...###.##",
        "  ##..# #...# #..##",
        " ##...###...###...##",
        "##.................#",
        "#..................#",
        "##.................#",
        " ##...###...###...##",
        "  ##..# #...# #..##",
        "   ##.###...###.##",
        "    ##.........##",
        "     ##.......##",
        "      ##.....##",
        "       ##...##",
        "        #####",
    ],
    hotspot: (10, 9),
};

const POINTING_HAND: Shape = Shape {
    rows: &[
        "     ##",
        "    #..#",
        "    #..#",
        "    #..#",
        "    #..###",
        "    #..#..###",
        "    #..#..#..##",
        "    #..#..#..#.#",
        "### #........#.#",
        "#..##..........#",
        "#...#..........#",
        " #.............#",
        "  #............#",
        "  #...........#",
        "   #..........#",
        "   #.........#",
        "    #........#",
        "    #........#",
        "    ##########",
    ],
    hotspot: (5, 0),
};

const OPEN_HAND: Shape = Shape {
    rows: &[
        "      ##",
        "   ## #..## ",
        "  #..##..#..#",
        "  #..##..#..# ##",
        "   #..#..#..##..#",
        "   #..#..#..#...#",
        " ## #.......#..#",
        "#..##..........#",
        "#...#..........#",
        " #.............#",
        "  #............#",
        "  #...........#",
        "   #..........#",
        "    #........#",
        "    #........#",
        "    ##########",
    ],
    hotspot: (8, 8),
};

const CLOSED_HAND: Shape = Shape {
    rows: &[
        "   ## ## ##",
        "  #..#..#..##",
        " ##..#..#..#.#",
        "#.#..........#",
        "#............#",
        " #...........#",
        "  #..........#",
        "  #.........#",
        "   #........#",
        "   #........#",
        "   ##########",
    ],
    hotspot: (7, 5),
};

/// The drawn shape for a cursor style.
fn shape(style: Cursor) -> &'static Shape {
    match style {
        Cursor::Ibeam => &IBEAM,
        Cursor::PointingHand => &POINTING_HAND,
        Cursor::OpenHand => &OPEN_HAND,
        Cursor::ClosedHand => &CLOSED_HAND,
        Cursor::Crosshair => &CROSSHAIR,
        Cursor::ResizeLeftRight => &RESIZE_LEFT_RIGHT,
        Cursor::ResizeUpDown => &RESIZE_UP_DOWN,
        Cursor::ResizeDiagonalDown => &RESIZE_DIAGONAL_DOWN,
        Cursor::ResizeDiagonalUp => &RESIZE_DIAGONAL_UP,
        Cursor::ResizeAll => &RESIZE_ALL,
        _ => &ARROW,
    }
}

/// What the pointer looks like now: its style, round or not
/// (`Mouse.setRound`), and the screen's scale, which a round one is as big
/// as a finger's end by.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Look {
    pub style: Cursor,
    pub round: bool,
    pub scale: f64,
}

/// A cursor's picture: ARGB, the colours multiplied by the alpha already.
pub(super) struct Picture {
    size: (usize, usize),
    /// The pixel that is the pointer's position.
    pub hotspot: (i32, i32),
    pixels: Vec<u32>,
}

/// The spot's and the bar's grey, how much of what is under it shows, and
/// the lighter rim that keeps it seen on a dark ground.
const SPOT: f64 = 0.42;
const SPOT_OPACITY: f64 = 0.55;
const RIM: f64 = 0.92;
const RIM_OPACITY: f64 = 0.45;

impl Picture {
    pub(super) fn of(look: Look) -> Picture {
        let scale = look.scale.clamp(1.0, 3.0);
        match look.style {
            Cursor::Ibeam if look.round => Picture::rounded(1.5 * scale, 11.0 * scale),
            Cursor::Arrow | Cursor::PointingHand | Cursor::OpenHand | Cursor::ClosedHand if look.round => {
                Picture::rounded(9.0 * scale, 9.0 * scale)
            }
            style => Picture::drawn(shape(style)),
        }
    }

    fn drawn(shape: &Shape) -> Picture {
        let wide = shape.rows.iter().map(|row| row.len()).max().unwrap_or(0);
        let mut pixels = vec![0; wide * shape.rows.len()];
        for (y, row) in shape.rows.iter().enumerate() {
            for (x, b) in row.bytes().enumerate() {
                pixels[y * wide + x] = match b {
                    b'#' => 0xFF00_0000 | OUTLINE,
                    b'.' => 0xFF00_0000 | FILL,
                    _ => 0,
                };
            }
        }
        Picture { size: (wide, shape.rows.len()), hotspot: shape.hotspot, pixels }
    }

    /// A shape `half_w` and `half_h` from its middle to its edges, its ends
    /// round: a disc where they are the same.
    fn rounded(half_w: f64, half_h: f64) -> Picture {
        let (cx, cy) = (half_w.ceil() as i32 + 1, half_h.ceil() as i32 + 1);
        let size = (cx as usize * 2 + 1, cy as usize * 2 + 1);
        let mut pixels = Vec::with_capacity(size.0 * size.1);
        let rim = (half_w * 0.12).clamp(0.8, 2.0);
        for y in 0..size.1 as i32 {
            for x in 0..size.0 as i32 {
                // How far inside the edge the pixel's middle is.
                let down = (f64::from(y - cy).abs() - (half_h - half_w)).max(0.0);
                let inside = half_w - f64::from(x - cx).hypot(down);
                let cover = (inside + 0.5).clamp(0.0, 1.0);
                let within = (inside - rim + 0.5).clamp(0.0, 1.0);
                let grey = RIM + (SPOT - RIM) * within;
                let alpha = cover * (RIM_OPACITY + (SPOT_OPACITY - RIM_OPACITY) * within);
                let (a, c) = ((alpha * 255.0).round() as u32, (grey * alpha * 255.0).round() as u32);
                pixels.push(a << 24 | c << 16 | c << 8 | c);
            }
        }
        Picture { size, hotspot: (cx, cy), pixels }
    }

    /// Paint it into a 32-bit frame `pitch` bytes per row and `w`×`h`
    /// pixels, with its hotspot at `(x, y)`, at `opacity` over what is
    /// there.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_at(&self, frame: &mut [u8], pitch: usize, w: usize, h: usize, x: i32, y: i32, opacity: f32) {
        for (i, pixel) in self.pixels.iter().enumerate() {
            let [b, g, r, a] = pixel.to_le_bytes();
            if a == 0 {
                continue;
            }
            let px = x + (i % self.size.0) as i32 - self.hotspot.0;
            let py = y + (i / self.size.0) as i32 - self.hotspot.1;
            if px < 0 || py < 0 || px as usize >= w || py as usize >= h {
                continue;
            }
            let at = py as usize * pitch + px as usize * 4;
            let left = 1.0 - f32::from(a) / 255.0 * opacity;
            for (c, over) in [b, g, r].into_iter().enumerate() {
                let under = f32::from(frame[at + c]);
                frame[at + c] = (under * left + f32::from(over) * opacity).round() as u8;
            }
            frame[at + 3] = 0;
        }
    }

    /// It as a `size`×`size` ARGB image for a hardware cursor, its top-left
    /// corner at the image's: so the image goes at the pointer's position
    /// minus `hotspot`.
    pub(super) fn argb(&self, size: usize) -> Vec<u32> {
        let mut image = vec![0u32; size * size];
        for (y, row) in self.pixels.chunks(self.size.0).take(size).enumerate() {
            let wide = row.len().min(size);
            image[y * size..y * size + wide].copy_from_slice(&row[..wide]);
        }
        image
    }
}

const OUTLINE: u32 = 0x000000;
const FILL: u32 = 0xFFFFFF;

#[cfg(test)]
mod tests {
    use super::*;

    fn arrow(style: Cursor) -> Picture {
        Picture::of(Look { style, round: false, scale: 1.0 })
    }

    fn round(style: Cursor, scale: f64) -> Picture {
        Picture::of(Look { style, round: true, scale })
    }

    #[test]
    fn the_hotspot_pixel_is_drawn_at_the_pointer() {
        let (w, h) = (32, 32);
        let mut frame = vec![0xAAu8; w * h * 4];
        arrow(Cursor::Arrow).draw_at(&mut frame, w * 4, w, h, 10, 10, 1.0);
        let at = (10 * w + 10) * 4;
        assert_eq!(&frame[at..at + 4], &OUTLINE.to_le_bytes());
        // Left of the arrow's tip is untouched.
        let left = (10 * w + 9) * 4;
        assert_eq!(&frame[left..left + 4], &[0xAA; 4]);
    }

    #[test]
    fn a_cursor_at_the_edge_is_clipped_not_wrapped() {
        let (w, h) = (8, 8);
        let mut frame = vec![0u8; w * h * 4];
        for picture in [arrow(Cursor::Arrow), round(Cursor::Arrow, 1.0)] {
            picture.draw_at(&mut frame, w * 4, w, h, 6, 6, 1.0);
            picture.draw_at(&mut frame, w * 4, w, h, -3, -3, 1.0);
        }
    }

    #[test]
    fn the_hardware_image_is_opaque_only_where_the_shape_is() {
        let image = arrow(Cursor::Ibeam).argb(64);
        assert_eq!(image[0] >> 24, 0xFF);
        assert_eq!(image[3] >> 24, 0x00); // the gap in "### ###"
        assert_eq!(image[63 * 64 + 63], 0);
    }

    #[test]
    fn a_round_pointer_is_a_see_through_spot_about_its_middle() {
        for scale in [1.0, 1.5, 3.0] {
            let spot = round(Cursor::Arrow, scale);
            // It fits a hardware cursor's image.
            assert!(spot.size.0 <= 64 && spot.size.1 <= 64, "{scale}: {:?}", spot.size);
            assert_eq!((spot.hotspot.0 * 2 + 1, spot.hotspot.1 * 2 + 1), (spot.size.0 as i32, spot.size.1 as i32));
            let at = |x: i32, y: i32| spot.pixels[y as usize * spot.size.0 + x as usize] >> 24;
            assert_eq!(at(spot.hotspot.0, spot.hotspot.1), (SPOT_OPACITY * 255.0).round() as u32);
            assert_eq!(at(0, 0), 0);
        }
        // No colour is more than its alpha: multiplied by it already.
        for pixel in round(Cursor::Arrow, 1.5).pixels {
            let [b, g, r, a] = pixel.to_le_bytes();
            assert!(b <= a && g <= a && r <= a);
        }
    }

    #[test]
    fn over_text_it_is_a_bar_and_where_it_resizes_the_arrows_stay() {
        let bar = round(Cursor::Ibeam, 1.0);
        assert!(bar.size.1 > bar.size.0 * 3);
        assert_eq!(round(Cursor::ResizeUpDown, 1.0).pixels, arrow(Cursor::ResizeUpDown).pixels);
        assert_eq!(round(Cursor::PointingHand, 1.0).size, round(Cursor::Arrow, 1.0).size);
    }
}
