//! The GPU draws what the CPU draws: each scene below runs twice, on a
//! renderer with no GPU and on one with a GPU attached (a headless EGL
//! device: the machine's GPU, or Mesa's software one), and the screens are
//! compared pixel by pixel.
//!
//! The two can differ by a level or two of 255 per channel: the CPU blends
//! in integers where the GPU blends in floats, and a GPU's bilinear filter
//! weighs its taps to a few bits less than the CPU's. Anything more is a
//! real difference.
//!
//! Skipped, with a note, where the machine has no EGL at all.

use std::rc::Rc;

use super::*;
use crate::raster::{Gradient, GradientKind, Rect, Stop};
use crate::gpu::Device;

/// How far apart a channel may be.
const TOLERANCE: i32 = 3;

/// A scene: what to draw, on a 160×120 screen.
type Scene = fn(&mut Renderer) -> Result<(), String>;

/// A 40×30 image with something in every pixel: a colour ramp across, an
/// alpha ramp down, and an opaque border.
fn pattern(r: &mut Renderer) -> Result<i64, String> {
    let image = r.new_blank_image(40, 30)?;
    for y in 0..30 {
        for x in 0..40 {
            let edge = x == 0 || y == 0 || x == 39 || y == 29;
            let a = if edge { 255 } else { 60 + (y as u32 * 195 / 29) };
            let red = x as u32 * 255 / 39;
            let green = y as u32 * 255 / 29;
            let blue = 255 - red;
            r.set_pixel(image, x, y, (a << 24) | (red << 16) | (green << 8) | blue)?;
        }
    }
    Ok(image)
}

fn backdrop(r: &mut Renderer) {
    r.clear(Some((0.2, 0.3, 0.4, 1.0)));
}

const SCENES: &[(&str, Scene)] = &[
    ("clear, then a scissored clear", |r| {
        backdrop(r);
        r.set_scissor(Some((10.0, 20.0, 50.0, 40.0)));
        r.clear(Some((0.9, 0.1, 0.5, 1.0)));
        Ok(())
    }),
    ("an image at a whole-pixel place", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 10.0, 12.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("an image tinted and faded", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.set_color(1.0, 0.6, 0.3, 0.5);
        r.draw_canvas(image, 20.0, 5.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("an image scaled up, smooth", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 3.5, 7.25, 0.0, 2.5, 1.75, 0.0, 0.0)
    }),
    ("an image scaled up, nearest", |r| {
        backdrop(r);
        r.set_default_filter("nearest")?;
        let image = pattern(r)?;
        r.draw_canvas(image, 3.0, 7.0, 0.0, 3.0, 2.0, 0.0, 0.0)
    }),
    ("an image turned", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 80.0, 60.0, 0.6, 1.5, 1.5, 20.0, 15.0)
    }),
    ("an image with rounded corners", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_rounded(image, 30.0, 40.0, 9.0, None, None, (0.0, 0.0))
    }),
    ("part of an image from inside it, rounded", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_rounded(image, 30.0, 40.0, 6.0, Some(20.0), Some(14.0), (5.0, 7.0))
    }),
    ("a frame of a sheet, doubled", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_frame(image, Rect::new(10.0, 5.0, 16.0, 12.0), 50.0, 30.0, 0.0, 2.0, 2.0, 0.0, 0.0)
    }),
    ("an image clipped by the scissor", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.set_scissor(Some((15.0, 20.0, 22.0, 13.0)));
        r.draw_canvas(image, 10.0, 12.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("into a canvas, then the canvas onto the screen", |r| {
        backdrop(r);
        let image = pattern(r)?;
        let canvas = r.new_canvas(100, 80)?;
        r.set_canvas(Some(canvas))?;
        r.clear(Some((1.0, 1.0, 1.0, 0.25)));
        r.draw_canvas(image, 5.0, 5.0, 0.0, 2.0, 2.0, 0.0, 0.0)?;
        r.set_canvas(None)?;
        r.draw_canvas(canvas, 30.0, 20.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("an icon in a motion's picture, faded in, then drawn as itself", |r| {
        // What the window manager's Dock does as it hides and shows again
        // (its `Transition`): its icons drawn small into a picture of it,
        // the picture faded in, premultiplied, and then each icon drawn as
        // itself once the motion is over. An icon came out black on a GMA
        // 3150 after that.
        // The first time the icon is drawn at all is into the picture, as
        // with a Dock that hides: it is not on the screen before.
        backdrop(r);
        let icon = pattern(r)?;
        for round in 0..3 {
            let picture = r.new_canvas(150, 40)?;
            r.set_canvas(Some(picture))?;
            r.clear(Some((0.0, 0.0, 0.0, 0.0)));
            r.set_color(0.3, 0.3, 0.35, 0.8);
            r.rectangle("fill", 0.0, 0.0, 150.0, 40.0, 0.0, 0.0)?;
            r.set_color(1.0, 1.0, 1.0, 1.0);
            r.draw_canvas(icon, 10.0, 6.0, 0.0, 0.66, 0.66, 0.0, 0.0)?;
            r.draw_canvas(icon, 50.0, 6.0, 0.0, 0.66, 0.66, 0.0, 0.0)?;
            r.set_canvas(None)?;
            r.set_blend_mode("premultiplied")?;
            r.set_color(1.0, 1.0, 1.0, 0.5 + 0.2 * round as f64);
            r.draw_canvas(picture, 5.0, 40.0 + 25.0 * round as f64, 0.0, 1.0, 1.0, 0.0, 0.0)?;
            r.set_color(1.0, 1.0, 1.0, 1.0);
            r.set_blend_mode("alpha")?;
        }
        r.draw_canvas(icon, 120.0, 4.0, 0.0, 0.66, 0.66, 0.0, 0.0)?;
        r.draw_canvas(icon, 4.0, 4.0, 0.0, 0.66, 0.66, 0.0, 0.0)
    }),
    ("a canvas moved up into another, its pixels as they are", |r| {
        // What a kept picture of a scrolled list does (uikit's LazyView):
        // the part still wanted moved into a spare canvas, premultiplied,
        // and the band that came into view drawn into it afterwards.
        backdrop(r);
        let image = pattern(r)?;
        let first = r.new_canvas(60, 90)?;
        r.set_canvas(Some(first))?;
        r.clear(Some((0.0, 0.0, 0.0, 0.0)));
        r.draw_canvas(image, 0.0, 0.0, 0.0, 1.5, 3.0, 0.0, 0.0)?;
        let second = r.new_canvas(60, 90)?;
        r.set_canvas(Some(second))?;
        r.clear(Some((0.0, 0.0, 0.0, 0.0)));
        r.set_blend_mode("premultiplied")?;
        r.draw_canvas(first, 0.0, -30.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.set_blend_mode("alpha")?;
        r.set_color(0.2, 0.7, 0.3, 1.0);
        r.rectangle("fill", 0.0, 60.0, 60.0, 30.0, 0.0, 0.0)?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.set_canvas(None)?;
        r.set_blend_mode("premultiplied")?;
        r.draw_canvas(second, 20.0, 10.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.set_blend_mode("alpha")
    }),
    ("a picture changed after it was drawn, drawn again", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 4.0, 4.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        // A pixel set, on the CPU: the copy drawn from is not the old one.
        for x in 0..40 {
            r.set_pixel(image, x, 15, 0xFFFF_FF00)?;
        }
        r.draw_canvas(image, 60.0, 4.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        // A canvas drawn, drawn into on the GPU, and drawn again.
        let canvas = r.new_canvas(30, 30)?;
        r.set_canvas(Some(canvas))?;
        r.clear(Some((0.0, 0.0, 1.0, 0.5)));
        r.set_canvas(None)?;
        r.draw_canvas(canvas, 4.0, 60.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.set_canvas(Some(canvas))?;
        r.set_color(1.0, 0.0, 0.0, 1.0);
        r.rectangle("fill", 5.0, 5.0, 10.0, 10.0, 0.0, 0.0)?;
        r.set_canvas(None)?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(canvas, 60.0, 60.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        // Stretched from one column and one row, as a shadow's sides are,
        // and smaller, smoothly.
        r.draw_frame(image, Rect::new(20.0, 0.0, 1.0, 30.0), 100.0, 60.0, 0.0, 40.0, 1.0, 0.0, 0.0)?;
        r.draw_frame(image, Rect::new(0.0, 10.0, 40.0, 1.0), 100.0, 95.0, 0.0, 1.0, 12.0, 0.0, 0.0)?;
        r.draw_canvas(image, 110.0, 4.0, 0.0, 0.6, 0.6, 0.0, 0.0)
    }),
    ("the GPU and the CPU taking turns", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 10.0, 10.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.set_color(1.0, 1.0, 0.0, 0.7);
        r.rectangle("fill", 20.0, 20.0, 60.0, 30.0, 0.0, 0.0)?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(image, 40.0, 30.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.circle("line", 100.0, 60.0, 25.0, None)
    }),
    ("a pixel read back after the GPU drew it", |r| {
        backdrop(r);
        let image = pattern(r)?;
        let canvas = r.new_canvas(50, 40)?;
        r.set_canvas(Some(canvas))?;
        r.draw_canvas(image, 2.0, 3.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.set_canvas(None)?;
        // The CPU copies a pixel it read, so a stale read shows on screen.
        let pixel = r.get_pixel(canvas, 12, 13)?;
        let copy = r.new_blank_image(20, 20)?;
        for y in 0..20 {
            for x in 0..20 {
                r.set_pixel(copy, x, y, pixel)?;
            }
        }
        r.draw_canvas(copy, 120.0, 90.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("every blend mode, over the screen and over a see-through canvas", |r| {
        backdrop(r);
        let image = pattern(r)?;
        let canvas = r.new_canvas(160, 40)?;
        r.set_canvas(Some(canvas))?;
        r.clear(Some((0.8, 0.2, 0.6, 0.4)));
        r.set_canvas(None)?;
        for (i, mode) in ["alpha", "add", "subtract", "multiply", "screen", "replace", "erase"]
            .iter()
            .enumerate()
        {
            r.set_blend_mode(mode)?;
            r.set_color(0.9, 0.7, 1.0, 0.8);
            let x = 5.0 + i as f64 * 25.0;
            r.draw_canvas(image, x, 2.0, 0.0, 0.6, 1.0, 0.0, 0.0)?;
            r.draw_canvas(image, x + 3.0, 70.0, 0.3, 0.5, 1.2, 0.0, 0.0)?;
            r.set_canvas(Some(canvas))?;
            r.draw_canvas(image, x, 5.0, 0.0, 0.6, 1.0, 0.0, 0.0)?;
            r.set_canvas(None)?;
        }
        r.set_blend_mode("alpha")?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(canvas, 0.0, 40.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("rounded corners in every mode but replace", |r| {
        backdrop(r);
        let image = pattern(r)?;
        for (i, mode) in ["replace", "add", "subtract", "multiply", "screen"].iter().enumerate() {
            r.set_blend_mode(mode)?;
            r.draw_rounded(image, 5.0 + i as f64 * 30.0, 50.0, 8.0, None, None, (0.0, 0.0))?;
        }
        Ok(())
    }),
    ("a window's frame, as a display server takes it", |r| {
        backdrop(r);
        let window = r.new_blank_image(50, 40)?;
        // Little-endian 0x00RRGGBB with junk where alpha would be, which
        // must read as opaque either way.
        let mut frame = Vec::new();
        for y in 0..40u32 {
            for x in 0..50u32 {
                let px = ((x * 5) << 16) | ((y * 6) << 8) | (255 - x * 5);
                frame.extend_from_slice(&(px | ((x * 3) << 24)).to_le_bytes());
            }
        }
        r.upload_opaque(window, &frame)?;
        r.draw_rounded(window, 10.0, 10.0, 6.0, None, None, (0.0, 0.0))?;
        r.set_color(1.0, 1.0, 1.0, 0.5);
        r.draw_canvas(window, 70.0, 30.0, 0.2, 1.3, 1.3, 0.0, 0.0)?;
        // And read back by the CPU, alpha and all.
        let pixel = r.get_pixel(window, 20, 20)?;
        let copy = r.new_blank_image(10, 10)?;
        for y in 0..10 {
            for x in 0..10 {
                r.set_pixel(copy, x, y, pixel)?;
            }
        }
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(copy, 140.0, 100.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("a part of a window's frame, as a display server takes it", |r| {
        backdrop(r);
        let window = r.new_blank_image(50, 40)?;
        let mut frame = Vec::new();
        for y in 0..40u32 {
            for x in 0..50u32 {
                frame.extend_from_slice(&(((x * 5) << 16) | ((y * 6) << 8) | 40).to_le_bytes());
            }
        }
        r.upload_opaque(window, &frame)?;
        // Then 12×7 of it at 30, 20 changes, alpha junk and all.
        let mut part = Vec::new();
        for y in 0..7u32 {
            for x in 0..12u32 {
                part.extend_from_slice(&(0x7f00_0000 | (200 << 16) | ((x * 20) << 8) | (y * 30)).to_le_bytes());
            }
        }
        r.upload_opaque_rect(window, &part, (30, 20, 12, 7))?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(window, 20.0, 15.0, 0.0, 2.0, 2.0, 0.0, 0.0)
    }),
    ("rectangles on and off the pixel grid", |r| {
        backdrop(r);
        r.set_color(0.9, 0.8, 0.1, 1.0);
        r.rectangle("fill", 10.0, 10.0, 40.0, 20.0, 0.0, 0.0)?;
        r.set_color(0.1, 0.9, 0.8, 0.6);
        r.rectangle("fill", 30.3, 22.7, 50.45, 31.1, 0.0, 0.0)?;
        r.rectangle("fill", 100.2, 5.6, 0.7, 40.3, 0.0, 0.0)?;
        r.set_scissor(Some((60.5, 60.25, 40.0, 30.0)));
        r.set_color(1.0, 0.3, 0.3, 0.9);
        r.rectangle("fill", 50.0, 50.0, 80.0, 60.0, 0.0, 0.0)?;
        Ok(())
    }),
    ("rounded shapes cut by the scissor and the screen's edge", |r| {
        backdrop(r);
        // A card half out of a scrolled list's view, the same card whole
        // elsewhere, and ones hanging off each edge of the screen: kept
        // whole in the shape atlas and cut by the area drawn.
        r.set_color(0.9, 0.9, 0.95, 0.9);
        r.set_scissor(Some((10.0, 20.0, 100.0, 30.0)));
        r.rectangle("fill", 20.0, 5.0, 70.0, 30.0, 9.0, 9.0)?;
        r.rectangle("fill", 30.0, 40.0, 70.0, 30.0, 9.0, 9.0)?;
        r.set_scissor(None);
        r.rectangle("fill", 80.0, 70.0, 70.0, 30.0, 9.0, 9.0)?;
        r.set_color(0.9, 0.5, 0.2, 0.8);
        r.rectangle("fill", -20.0, 60.0, 50.0, 40.0, 12.0, 12.0)?;
        r.rectangle("fill", 130.0, -10.0, 50.0, 40.0, 12.0, 12.0)?;
        r.rectangle("fill", 60.0, 105.0, 50.0, 40.0, 12.0, 12.0)?;
        r.circle("fill", 5.0, 5.0, 14.0, None)
    }),
    ("a sliver of a large shape, and its outline in pieces", |r| {
        backdrop(r);
        // So little of each shows that only the piece is kept; drawn twice,
        // the second time from the atlas.
        for _ in 0..2 {
            r.set_color(0.3, 0.8, 0.9, 0.7);
            r.set_scissor(Some((100.0, 80.0, 12.0, 10.0)));
            r.rectangle("fill", 5.0, 5.0, 150.0, 110.0, 30.0, 30.0)?;
            r.set_scissor(Some((0.0, 0.0, 9.0, 9.0)));
            r.circle("fill", 60.0, 60.0, 80.0, None)?;
            r.set_scissor(None);
            r.set_color(1.0, 1.0, 1.0, 0.6);
            r.set_line_width(1.0);
            r.rectangle("line", 3.5, 3.5, 153.0, 113.0, 10.0, 10.0)?;
        }
        Ok(())
    }),
    ("outlines, rounded and square", |r| {
        backdrop(r);
        r.set_color(1.0, 1.0, 1.0, 0.8);
        r.set_line_width(1.0);
        r.rectangle("line", 10.5, 10.5, 60.0, 40.0, 0.0, 0.0)?;
        r.rectangle("line", 80.5, 10.5, 60.0, 40.0, 8.0, 8.0)?;
        r.set_line_width(3.5);
        r.rectangle("line", 20.0, 60.0, 120.0, 50.0, 12.0, 12.0)?;
        r.set_color(0.2, 0.9, 0.4, 1.0);
        r.rectangle("fill", 40.0, 70.0, 80.0, 30.0, 10.0, 10.0)
    }),
    ("circles, an arc, a polygon and thick lines", |r| {
        backdrop(r);
        r.set_color(0.95, 0.6, 0.2, 1.0);
        r.circle("fill", 40.0, 40.0, 25.3, None)?;
        r.set_color(0.6, 0.7, 1.0, 0.7);
        r.set_line_width(2.5);
        r.circle("line", 50.0, 50.0, 30.0, None)?;
        r.arc("fill", 120.0, 40.0, 30.0, 0.3, 2.4, "pie")?;
        r.polygon("fill", &[(90.0, 80.0), (150.0, 90.0), (110.0, 115.0), (95.0, 100.0)])?;
        r.set_line_width(4.0);
        r.set_line_join("bevel")?;
        r.polyline(&[(10.0, 110.0), (40.0, 80.0), (70.0, 112.0), (85.0, 70.0)])?;
        r.set_line_width(1.0);
        r.line(5.0, 5.0, 150.0, 118.0)
    }),
    ("outlines covered from their edges: a star knotted in a few pixels, a thick line over itself, a gradient, a scissor through pixels", |r| {
        backdrop(r);
        // Many edges crossing in a pixel or two: more crossings in one
        // than the shader keeps in order.
        let star: Vec<(f64, f64)> = (0..11)
            .map(|i| {
                let turn = f64::from(i) * 4.0 * std::f64::consts::PI / 11.0;
                (30.3 + 25.0 * turn.cos(), 30.7 + 25.0 * turn.sin())
            })
            .collect();
        r.set_color(0.9, 0.3, 0.6, 0.8);
        r.polygon("fill", &star)?;
        let tiny: Vec<(f64, f64)> = star.iter().map(|&(x, y)| (70.0 + (x - 30.3) * 0.08, 20.0 + (y - 30.7) * 0.08)).collect();
        r.polygon("fill", &tiny)?;
        // A thick line doubling back over itself, round joined: overlaps
        // wound twice.
        r.set_color(0.2, 0.5, 0.95, 0.9);
        r.set_line_width(6.3);
        r.set_line_join("miter")?;
        r.polyline(&[(60.2, 100.4), (110.7, 60.1), (75.3, 62.9), (130.1, 108.8), (64.6, 90.2)])?;
        // Under a gradient, and cut by a scissor through pixels.
        let stops = [
            Stop { at: 0.0, color: [0.1, 0.8, 0.3, 1.0] },
            Stop { at: 1.0, color: [0.9, 0.9, 0.1, 0.6] },
        ];
        let across = GradientKind::Linear { x0: 100.0, y0: 0.0, x1: 155.0, y1: 0.0 };
        r.set_gradient(Gradient::new(across, &stops).unwrap());
        r.set_scissor(Some((103.4, 12.6, 45.3, 40.2)));
        r.arc("fill", 125.0, 32.0, 24.6, 0.4, 5.1, "pie")?;
        r.set_scissor(None);
        r.clear_gradient();
        r.set_color(0.1, 0.1, 0.1, 1.0);
        r.set_line_width(1.3);
        r.line(3.2, 117.6, 157.1, 64.3)
    }),
    ("shapes without antialiasing, and points", |r| {
        backdrop(r);
        r.set_line_style("rough")?;
        r.set_color(1.0, 1.0, 0.4, 1.0);
        r.circle("fill", 40.0, 60.0, 30.6, None)?;
        r.rectangle("fill", 80.3, 20.6, 40.4, 30.2, 0.0, 0.0)?;
        r.set_line_style("smooth")?;
        r.set_color(1.0, 0.2, 0.9, 1.0);
        r.points(&[(5.5, 5.5), (100.2, 100.7), (150.0, 10.0), (3.0, 117.9)]);
        Ok(())
    }),
    ("gradients, straight and round", |r| {
        backdrop(r);
        let stops = [
            Stop { at: 0.0, color: [1.0, 0.2, 0.2, 1.0] },
            Stop { at: 0.4, color: [0.2, 1.0, 0.3, 0.6] },
            Stop { at: 1.0, color: [0.1, 0.2, 1.0, 1.0] },
        ];
        let linear = GradientKind::Linear { x0: 10.0, y0: 0.0, x1: 150.0, y1: 40.0 };
        r.set_gradient(Gradient::new(linear, &stops)?);
        r.rectangle("fill", 5.0, 5.0, 150.0, 50.0, 0.0, 0.0)?;
        let round = GradientKind::Radial { cx: 80.0, cy: 90.0, radius: 35.0 };
        r.set_gradient(Gradient::new(round, &stops)?);
        r.circle("fill", 80.0, 90.0, 28.0, None)?;
        r.rectangle("fill", 120.3, 70.2, 30.0, 40.0, 6.0, 6.0)
    }),
    ("a list cut by a clip through parts of pixels, faded at both ends", |r| {
        // A scroll view at 1.25 (saule-linux#67): its clip starts and ends
        // part way through a pixel, its rows run under it, and a fade from
        // the colour behind starts on the whole pixel at each end. The row
        // of pixels the clip cuts is faded as much as it is drawn.
        backdrop(r);
        r.set_scissor(Some((10.0, 20.4, 140.0, 79.8)));
        for i in 0..5 {
            let y = 14.0 + i as f64 * 18.0;
            r.set_color(0.35, 0.35, 0.4, 1.0);
            r.rectangle("fill", 12.0, y, 136.0, 16.0, 0.0, 0.0)?;
            r.set_color(1.0, 1.0, 1.0, 1.0);
            r.print("Albanian", 16.0, y + 1.0)?;
        }
        let behind = [0.11, 0.11, 0.14];
        let [cr, cg, cb] = behind;
        let fade = [
            Stop { at: 0.0, color: [cr, cg, cb, 1.0] },
            Stop { at: 1.0, color: [cr, cg, cb, 0.0] },
        ];
        r.set_color(1.0, 1.0, 1.0, 1.0);
        let down = GradientKind::Linear { x0: 0.0, y0: 20.0, x1: 0.0, y1: 50.0 };
        r.set_gradient(Gradient::new(down, &fade)?);
        r.rectangle("fill", 10.0, 20.0, 140.0, 30.0, 0.0, 0.0)?;
        let up = GradientKind::Linear { x0: 0.0, y0: 101.0, x1: 0.0, y1: 71.0 };
        r.set_gradient(Gradient::new(up, &fade)?);
        r.rectangle("fill", 10.0, 71.0, 140.0, 30.0, 0.0, 0.0)?;
        r.clear_gradient();
        r.set_scissor(None);
        r.set_color(0.2, 0.2, 0.24, 1.0);
        r.rectangle("fill", 0.0, 0.0, 160.0, 20.0, 0.0, 0.0)?;
        r.rectangle("fill", 0.0, 101.0, 160.0, 19.0, 0.0, 0.0)
    }),
    ("a gradient down a rectangle on parts of pixels, a window's background", |r| {
        backdrop(r);
        let stops = [
            Stop { at: 0.0, color: [0.3, 0.5, 0.9, 1.0] },
            Stop { at: 1.0, color: [0.7, 0.8, 0.95, 1.0] },
        ];
        let down = GradientKind::Linear { x0: 0.0, y0: 3.5, x1: 0.0, y1: 110.0 };
        r.set_gradient(Gradient::new(down, &stops)?);
        r.rectangle("fill", 2.25, 3.5, 150.5, 106.5, 0.0, 0.0)?;
        let across = GradientKind::Linear { x0: 20.0, y0: 0.0, x1: 140.0, y1: 0.0 };
        let faded = [
            Stop { at: 0.0, color: [1.0, 0.9, 0.2, 0.3] },
            Stop { at: 1.0, color: [0.2, 0.9, 0.6, 0.8] },
        ];
        r.set_gradient(Gradient::new(across, &faded)?);
        r.rectangle("fill", 20.6, 40.4, 120.0, 30.3, 0.0, 0.0)
    }),
    ("large rounded panels: their middles plain, the shader on the bands round them", |r| {
        backdrop(r);
        r.set_color(0.9, 0.8, 0.7, 0.6);
        r.rectangle("fill", 10.3, 8.6, 140.0, 100.0, 18.0, 18.0)?;
        r.set_color(0.1, 0.9, 0.4, 1.0);
        r.set_line_width(3.0);
        r.rectangle("line", 20.5, 20.25, 120.0, 80.0, 12.0, 12.0)?;
        r.set_color(0.2, 0.3, 0.9, 0.8);
        r.rectangle("fill", 25.7, 45.0, 110.0, 30.0, 15.0, 15.0)?;
        let stops = [
            Stop { at: 0.0, color: [1.0, 0.2, 0.2, 1.0] },
            Stop { at: 1.0, color: [0.1, 0.2, 1.0, 0.7] },
        ];
        let linear = GradientKind::Linear { x0: 0.0, y0: 0.0, x1: 160.0, y1: 120.0 };
        r.set_gradient(Gradient::new(linear, &stops)?);
        r.set_scissor(Some((0.0, 0.0, 120.0, 90.0)));
        r.rectangle("fill", 40.25, 30.5, 100.0, 80.0, 20.0, 10.0)
    }),
    ("shapes in every blend mode", |r| {
        backdrop(r);
        let image = pattern(r)?;
        r.draw_canvas(image, 0.0, 0.0, 0.0, 4.0, 4.0, 0.0, 0.0)?;
        for (i, mode) in ["alpha", "add", "subtract", "multiply", "screen"].iter().enumerate() {
            r.set_blend_mode(mode)?;
            r.set_color(0.8, 0.5, 0.3, 0.7);
            let x = 5.0 + i as f64 * 30.0;
            r.rectangle("fill", x, 10.0, 22.5, 40.0, 0.0, 0.0)?;
            r.circle("fill", x + 12.0, 80.0, 12.5, None)?;
        }
        Ok(())
    }),
    ("the same small shapes again and again, moved and cut", |r| {
        backdrop(r);
        // The first of each is kept in the atlas by its outline; the rest
        // are found there by what was asked for, at other whole pixels,
        // in other colours, and cut by the scissor and the screen's edge.
        for i in 0..6 {
            let (x, y) = (6.0 + f64::from(i) * 27.0, 8.0 + f64::from(i) * 3.0);
            r.set_color(0.9, 0.2 + f64::from(i) * 0.1, 0.3, 0.8);
            r.rectangle("fill", x, y, 22.0, 16.0, 5.0, 5.0)?;
            r.set_color(1.0, 1.0, 1.0, 0.6);
            r.rectangle("line", x, y, 22.0, 16.0, 5.0, 5.0)?;
            r.set_color(0.2, 0.7, 0.9, 1.0);
            r.circle("fill", x + 11.0, y + 34.0, 7.0, None)?;
            r.circle("line", x + 11.0, y + 34.0, 9.0, None)?;
        }
        // At another part of a pixel they are other shapes.
        r.set_color(0.3, 0.9, 0.4, 1.0);
        r.rectangle("fill", 10.5, 70.25, 22.0, 16.0, 5.0, 5.0)?;
        r.rectangle("fill", 40.5, 70.25, 22.0, 16.0, 5.0, 5.0)?;
        r.set_scissor(Some((70.0, 66.0, 60.0, 14.0)));
        for i in 0..4 {
            let x = 62.0 + f64::from(i) * 20.0;
            r.set_color(0.9, 0.8, 0.2, 0.9);
            r.rectangle("fill", x, 60.0, 22.0, 16.0, 5.0, 5.0)?;
            r.rectangle("line", x, 72.0, 22.0, 16.0, 5.0, 5.0)?;
            r.circle("fill", x + 4.0, 80.0, 7.0, None)?;
        }
        r.set_scissor(None);
        // Scaled, and hanging off the screen.
        r.push(false);
        r.scale(1.5, 1.5);
        for i in 0..3 {
            r.set_color(0.8, 0.3, 0.9, 1.0);
            r.rectangle("fill", -6.0 + f64::from(i) * 50.0, 64.0, 22.0, 16.0, 5.0, 5.0)?;
            r.rectangle("line", -6.0 + f64::from(i) * 50.0, 64.0, 22.0, 16.0, 5.0, 5.0)?;
        }
        r.pop()?;
        Ok(())
    }),
    ("the same words again and again, moved and cut", |r| {
        backdrop(r);
        for i in 0..5 {
            r.set_color(1.0, 1.0 - f64::from(i) * 0.15, 0.6, 1.0 - f64::from(i) * 0.15);
            r.print("Saule AV fj Wo", 3.0 + f64::from(i) * 9.0, 2.0 + f64::from(i) * 15.0)?;
        }
        r.set_scissor(Some((30.0, 84.0, 90.0, 9.0)));
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.print("Saule AV fj Wo", 20.0, 80.0)?;
        r.set_scissor(Some((0.0, 100.0, 47.0, 20.0)));
        r.print("Saule AV fj Wo", 4.0, 100.0)?;
        r.set_scissor(None);
        // Off the left and the top of the screen.
        r.print("Saule AV fj Wo", -20.0, 108.0)?;
        r.print("Saule AV fj Wo", 100.0, -6.0)
    }),
    ("text: plain, faded and coloured", |r| {
        backdrop(r);
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.print("Saule GPU text: ÄŠž 123", 4.0, 4.0)?;
        r.set_color(1.0, 0.8, 0.2, 0.6);
        r.print("faded, two\nlines", 10.3, 30.6)?;
        let font = r.new_font(22.0, None)?;
        r.set_font(font)?;
        r.set_color(0.3, 1.0, 0.6, 1.0);
        r.print("Big Ag", 20.0, 70.0)
    }),
    ("text wrapped and justified, and clipped", |r| {
        backdrop(r);
        r.set_color(0.9, 0.9, 1.0, 1.0);
        r.printf(
            "A paragraph of words that wraps across the box and is justified to both edges.",
            5.0,
            5.0,
            150.0,
            "justify",
        )?;
        r.set_scissor(Some((20.0, 70.0, 60.0, 14.0)));
        r.printf("cut by the scissor, centred", 0.0, 68.0, 160.0, "center")
    }),
    ("text scaled and turned, smooth and nearest", |r| {
        backdrop(r);
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.push(false);
        r.translate(10.0, 10.0);
        r.scale(1.7, 1.7);
        r.print("Scaled", 0.0, 0.0)?;
        r.pop()?;
        r.push(false);
        r.translate(80.0, 60.0);
        r.rotate(0.5);
        r.print("Turned text", 0.0, 0.0)?;
        r.pop()?;
        r.set_default_filter("nearest")?;
        r.push(false);
        r.translate(10.0, 90.0);
        r.scale(2.0, 1.5);
        r.print("Near", 0.0, 0.0)?;
        r.pop()
    }),
    ("text in every blend mode, onto a canvas", |r| {
        backdrop(r);
        let canvas = r.new_canvas(160, 120)?;
        r.set_canvas(Some(canvas))?;
        r.clear(Some((0.5, 0.2, 0.7, 0.5)));
        for (i, mode) in ["alpha", "add", "subtract", "multiply", "screen"].iter().enumerate() {
            r.set_blend_mode(mode)?;
            r.set_color(0.9, 0.6, 0.3, 0.8);
            r.print(mode, 5.0, 5.0 + i as f64 * 20.0)?;
        }
        r.set_blend_mode("alpha")?;
        r.set_canvas(None)?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(canvas, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.print("end", 120.0, 100.0)
    }),
    ("glyphs too many for a small atlas", |r| {
        backdrop(r);
        // Large glyphs, so the atlas has to grow while drawing one run.
        let font = r.new_font(250.0, None)?;
        r.set_font(font)?;
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.print("WMQ@#", -20.0, -10.0)?;
        r.print("gjpqy", -10.0, 30.0)
    }),
    ("runs of shapes gathered into batches, broken by text, modes and targets", |r| {
        backdrop(r);
        for i in 0..40 {
            let (x, y) = ((i % 8) as f64 * 19.5 + 2.3, (i / 8) as f64 * 11.0 + 1.6);
            r.set_color(0.1 + i as f64 / 50.0, 0.8 - i as f64 / 60.0, 0.5, 0.6 + (i % 3) as f64 * 0.15);
            r.rectangle("fill", x, y, 16.25, 8.5, 0.0, 0.0)?;
            r.rectangle("fill", x + 2.0, y + 1.0, 12.0, 6.0, 3.0, 3.0)?;
            if i == 13 {
                r.print("text", x, y)?;
            }
            if i == 21 {
                r.set_blend_mode("add")?;
            }
            if i == 29 {
                r.set_blend_mode("alpha")?;
                let canvas = r.new_canvas(40, 30)?;
                r.set_canvas(Some(canvas))?;
                r.rectangle("fill", 5.0, 5.0, 20.0, 10.0, 4.0, 4.0)?;
                r.set_canvas(None)?;
                r.draw_canvas(canvas, 110.0, 80.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
            }
        }
        r.set_color(1.0, 1.0, 1.0, 0.5);
        r.rectangle("fill", 0.0, 100.0, 160.0, 20.0, 0.0, 0.0)
    }),
    ("shapes on an image made where a released one was, past the old one's size", |r| {
        backdrop(r);
        let small = r.new_canvas(40, 30)?;
        r.set_canvas(Some(small))?;
        r.set_color(0.9, 0.3, 0.2, 1.0);
        r.rectangle("fill", 4.0, 4.0, 30.0, 20.0, 6.0, 6.0)?;
        r.set_canvas(None)?;
        r.draw_canvas(small, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.release_canvas(small)?;
        // Most likely the same framebuffer name, for a texture four times
        // the size: shapes all over it must land.
        let large = r.new_canvas(150, 110)?;
        r.set_canvas(Some(large))?;
        r.set_color(0.2, 0.7, 0.9, 0.8);
        for (x, y) in [(4.0, 4.0), (60.0, 50.0), (110.0, 80.0), (20.0, 85.0)] {
            r.rectangle("fill", x, y, 34.0, 22.0, 6.0, 6.0)?;
        }
        r.set_canvas(None)?;
        r.draw_canvas(large, 5.0, 5.0, 0.0, 1.0, 1.0, 0.0, 0.0)
    }),
    ("a translucent layer faded in, premultiplied", |r| {
        stripes(r)?;
        let layer = r.new_canvas(100, 70)?;
        r.set_canvas(Some(layer))?;
        r.clear(Some((0.0, 0.0, 0.0, 0.0)));
        r.set_color(0.1, 0.1, 0.14, 0.55);
        r.rectangle("fill", 5.0, 5.0, 90.0, 60.0, 10.0, 10.0)?;
        r.set_color(1.0, 0.9, 0.3, 0.8);
        r.rectangle("fill", 20.0, 20.0, 30.0, 20.0, 0.0, 0.0)?;
        r.set_canvas(None)?;
        r.set_blend_mode("premultiplied")?;
        r.set_color(1.0, 1.0, 1.0, 0.6);
        r.draw_canvas(layer, 30.0, 25.0, 0.0, 1.0, 1.0, 0.0, 0.0)?;
        r.draw_canvas(layer, 100.0, 60.0, 0.3, 0.8, 0.8, 0.0, 0.0)?;
        r.set_blend_mode("alpha")
    }),
];

/// Hard-edged stripes of colour under a picture: what shows a blur best.
fn stripes(r: &mut Renderer) -> Result<(), String> {
    backdrop(r);
    for i in 0..16 {
        let f = i as f64 / 15.0;
        r.set_color(f, 1.0 - f, 0.5 + f / 2.0, 1.0);
        r.rectangle("fill", i as f64 * 10.0, 0.0, 5.0, 120.0, 0.0, 0.0)?;
    }
    let image = pattern(r)?;
    r.draw_canvas(image, 60.0, 40.0, 0.0, 1.0, 1.0, 0.0, 0.0)
}

#[test]
fn the_gpu_draws_what_the_cpu_draws() {
    // Rounded shapes gathered with the rest, and drawn one at a time: which
    // it is goes by the chip, and both are to look the same on any.
    for batch_rounds in [true, false] {
        the_gpu_and_the_cpu(batch_rounds);
    }
}

fn the_gpu_and_the_cpu(batch_rounds: bool) {
    let device = match Device::headless() {
        Ok(mut device) => {
            device.batch_rounds = batch_rounds;
            Rc::new(device)
        }
        Err(e) => {
            eprintln!("skipped: no GPU to compare with ({e})");
            return;
        }
    };
    eprintln!("comparing with {}, rounded shapes gathered: {batch_rounds}", device.description);

    let mut failures = Vec::new();
    for (name, scene) in SCENES {
        let mut cpu = Renderer::headless(160, 120);
        scene(&mut cpu).unwrap();

        let mut gpu = Renderer::headless(160, 120);
        gpu.attach_gpu_always(Rc::clone(&device));
        scene(&mut gpu).unwrap();
        // Every scene ends with something the GPU draws: a frame left on
        // the CPU would mean an operation quietly fell back.
        if gpu.screen_texture().is_none() {
            failures.push(format!("{name}: the last thing drawn was not drawn on the GPU"));
        }
        gpu.sync_cpu(Which::Screen);

        let mut worst = 0;
        let mut at = (0, 0);
        let mut differ = 0;
        for (i, (a, b)) in cpu.screen.buf.iter().zip(&gpu.screen.buf).enumerate() {
            let far = (0..4)
                .map(|k| ((a >> (k * 8)) & 0xFF) as i32 - ((b >> (k * 8)) & 0xFF) as i32)
                .map(i32::abs)
                .max()
                .unwrap_or(0);
            if far > TOLERANCE {
                differ += 1;
            }
            if far > worst {
                worst = far;
                at = (i % 160, i / 160);
            }
        }
        if differ > 0 {
            failures.push(format!(
                "{name}: {differ} pixels differ, by up to {worst} at {at:?} \
                 (CPU {:08x}, GPU {:08x})",
                cpu.screen.buf[at.1 * 160 + at.0],
                gpu.screen.buf[at.1 * 160 + at.0]
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// A renderer drawing on the GPU, when there is one to test with.
fn on_a_gpu() -> Option<Renderer> {
    let device = Device::headless().ok()?;
    let mut r = Renderer::headless(160, 120);
    r.attach_gpu_always(Rc::new(device));
    Some(r)
}

fn channels(pixel: u32) -> [i32; 4] {
    [24, 16, 8, 0].map(|shift| ((pixel >> shift) & 0xFF) as i32)
}

#[test]
fn an_image_drawn_through_a_shader_is_what_the_shader_makes_of_it() {
    let Some(mut r) = on_a_gpu() else {
        eprintln!("skipped: no GPU");
        return;
    };
    // Its colours turned inside out, and as much of it as it is told.
    let shader = r
        .new_shader(
            "uniform float much;
             vec4 effect(vec4 colour, sampler2D image, vec2 uv, vec2 pixel) {
                 vec4 was = Texel(image, uv);
                 return vec4(mix(was.rgb, 1.0 - was.rgb, much), was.a) * colour;
             }",
        )
        .expect("a shader");
    let image = r.new_canvas(40, 30).unwrap();
    r.set_canvas(Some(image)).unwrap();
    r.clear(Some((1.0, 0.5, 0.0, 1.0)));
    r.set_canvas(None).unwrap();
    r.clear(Some((0.0, 0.0, 0.0, 1.0)));

    r.shader_send(shader, "much", &[1.0]).unwrap();
    r.set_shader(Some(shader)).unwrap();
    r.draw_canvas(image, 10.0, 10.0, 0.0, 1.0, 1.0, 0.0, 0.0).unwrap();
    // Without it again, beside the first.
    r.set_shader(None).unwrap();
    r.draw_canvas(image, 60.0, 10.0, 0.0, 1.0, 1.0, 0.0, 0.0).unwrap();
    r.sync_cpu(Which::Screen);

    let through = channels(r.screen.buf[20 * 160 + 20]);
    let plain = channels(r.screen.buf[20 * 160 + 70]);
    assert_eq!(plain, [255, 255, 128, 0], "the image as it is");
    for (got, want) in through.iter().zip([255, 0, 127, 255]) {
        assert!((got - want).abs() <= 2, "{through:?}");
    }
    // With a part for the corners: where the neighbour is read is worked
    // out there, and the two halves of the image swap.
    let swap = r
        .new_shader(
            "varying vec2 across;
             #ifdef VERTEX
             void vertex(vec2 uv, vec2 pixel) { across = vec2(1.0 - uv.x, uv.y); }
             #endif
             #ifdef PIXEL
             vec4 effect(vec4 colour, sampler2D image, vec2 uv, vec2 pixel) {
                 return Texel(image, across);
             }
             #endif",
        )
        .expect("a shader with a vertex part");
    let halves = r.new_canvas(40, 30).unwrap();
    r.set_canvas(Some(halves)).unwrap();
    r.clear(Some((1.0, 0.0, 0.0, 1.0)));
    r.set_color(0.0, 0.0, 1.0, 1.0);
    r.rectangle("fill", 20.0, 0.0, 20.0, 30.0, 0.0, 0.0).unwrap();
    r.set_color(1.0, 1.0, 1.0, 1.0);
    r.set_canvas(None).unwrap();
    r.set_shader(Some(swap)).unwrap();
    r.draw_canvas(halves, 100.0, 60.0, 0.0, 1.0, 1.0, 0.0, 0.0).unwrap();
    r.set_shader(None).unwrap();
    r.sync_cpu(Which::Screen);
    assert_eq!(channels(r.screen.buf[70 * 160 + 105]), [255, 0, 0, 255], "blue from the right");
    assert_eq!(channels(r.screen.buf[70 * 160 + 135]), [255, 255, 0, 0], "red from the left");

    // A source with a mistake in it is an error with the GPU's words.
    assert!(r.new_shader("vec4 effect(vec4 c, sampler2D i, vec2 u, vec2 p) { return nothing; }").is_err());
}

#[test]
fn a_capture_is_what_was_on_the_target_made_to_fit() {
    for gpu in [true, false] {
        let mut r = if gpu {
            let Some(r) = on_a_gpu() else {
                eprintln!("skipped: no GPU");
                continue;
            };
            r
        } else {
            Renderer::headless(160, 120)
        };
        r.clear(Some((0.0, 0.0, 0.0, 1.0)));
        // The left half white, from 40 to 80; the right black.
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.rectangle("fill", 40.0, 20.0, 40.0, 60.0, 0.0, 0.0).unwrap();
        let small = r.new_canvas(20, 15).unwrap();
        r.capture(small, 40.0, 20.0, 80.0, 60.0).unwrap();
        r.sync_cpu(Which::Canvas(r.canvas_index(small, "test").unwrap()));
        let idx = r.canvas_index(small, "test").unwrap();
        let pixels = &r.canvases[idx].value.as_ref().unwrap().buf;
        let left = channels(pixels[7 * 20 + 3]);
        let right = channels(pixels[7 * 20 + 16]);
        assert!(left[1] > 250 && left[0] == 255, "gpu {gpu}: {left:?}");
        assert!(right[1] < 5 && right[0] == 255, "gpu {gpu}: {right:?}");
    }
}

#[test]
fn a_capture_partly_off_the_target_is_where_it_is_not_stretched() {
    for gpu in [true, false] {
        let mut r = if gpu {
            let Some(r) = on_a_gpu() else {
                eprintln!("skipped: no GPU");
                continue;
            };
            r
        } else {
            Renderer::headless(160, 120)
        };
        r.clear(Some((0.0, 0.0, 0.0, 1.0)));
        // A white band across, from 100 to 110 down, and one down, from 10
        // to 20 across.
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.rectangle("fill", 0.0, 100.0, 160.0, 10.0, 0.0, 0.0).unwrap();
        r.rectangle("fill", 10.0, 0.0, 10.0, 120.0, 0.0, 0.0).unwrap();
        let read = |r: &mut Renderer, canvas: i64, x: usize, y: usize, wide: usize| {
            let idx = r.canvas_index(canvas, "test").unwrap();
            r.sync_cpu(Which::Canvas(idx));
            channels(r.canvases[idx].value.as_ref().unwrap().buf[y * wide + x])
        };

        // Running off the bottom: from 60 down to 180, a sixth to a pixel.
        // The band is at 40 to 50 in it, pixels 6.7 to 8.3; past 60 in it
        // there is nothing.
        let below = r.new_canvas(20, 20).unwrap();
        r.capture(below, 40.0, 60.0, 120.0, 120.0).unwrap();
        let band = read(&mut r, below, 10, 7, 20);
        let over = read(&mut r, below, 10, 2, 20);
        let off = read(&mut r, below, 10, 15, 20);
        assert!(band[0] == 255 && band[1] > 200, "gpu {gpu}: the band where it is: {band:?}");
        assert!(over[0] == 255 && over[1] < 30, "gpu {gpu}: black over it: {over:?}");
        assert_eq!(off[0], 0, "gpu {gpu}: clear off the target: {off:?}");

        // Running off the left: from -60 across to 100, a tenth to a pixel.
        // The column is at 70 to 80 in it, pixel 7; nothing before 60.
        let left = r.new_canvas(16, 12).unwrap();
        r.capture(left, -60.0, 0.0, 160.0, 120.0).unwrap();
        let column = read(&mut r, left, 7, 3, 16);
        let before = read(&mut r, left, 2, 3, 16);
        assert!(column[0] == 255 && column[1] > 200, "gpu {gpu}: the column where it is: {column:?}");
        assert_eq!(before[0], 0, "gpu {gpu}: clear off the target: {before:?}");

        // Wholly off: clear, not what was in the canvas before.
        r.capture(left, 200.0, 0.0, 50.0, 50.0).unwrap();
        assert_eq!(read(&mut r, left, 7, 3, 16)[0], 0, "gpu {gpu}: wholly off");
    }
}

/// How long a frame of an ordinary window takes to hand to the GPU: cards,
/// key caps, lines of text and icons, as a page of Settings has them.
/// Not a test: `cargo test --release -- --ignored --nocapture a_frame_of`,
/// and under Mesa's i915 on a pretended GMA 3150 (Saule Linux's
/// `gen3check/shine.sh`), where the corners of every shape are worked out
/// by the processor and their number is what a frame costs.
#[test]
#[ignore]
fn a_frame_of_a_window_timed() {
    let Ok(device) = Device::headless() else {
        eprintln!("skipped: no GPU");
        return;
    };
    eprintln!("on {}", device.description);
    let device = Rc::new(device);
    let mut r = Renderer::headless(720, 480);
    r.attach_gpu_always(Rc::clone(&device));
    // Pictures, when asked for (`SHINE_PICTURES=16`): each its own image,
    // drawn with rounded corners between the cards, as a page of
    // wallpapers or a folder of photographs draws them.
    let count: i32 = std::env::var("SHINE_PICTURES").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut pictures = Vec::new();
    for i in 0..count {
        let image = r.new_blank_image(96, 60).expect("an image");
        for y in 0..60 {
            for x in 0..96 {
                let shade = ((x * 2 + y * 3 + i * 40) % 256) as u32;
                r.set_pixel(image, i64::from(x), i64::from(y), 0xFF00_0000 | (shade << 16) | (0x80 << 8) | (255 - shade))
                    .expect("a pixel");
            }
        }
        pictures.push(image);
    }
    let frame = |r: &mut Renderer, shift: f64| -> Result<(), String> {
        r.set_scissor(None);
        r.clear(Some((0.13, 0.13, 0.15, 1.0)));
        // The sidebar: nine icons and names.
        r.set_color(0.10, 0.10, 0.12, 1.0);
        r.rectangle("fill", 0.0, 0.0, 204.0, 480.0, 0.0, 0.0)?;
        for i in 0..9 {
            let y = 14.0 + f64::from(i) * 32.0;
            r.set_color(0.25, 0.5, 0.9, 1.0);
            r.rectangle("fill", 18.0, y, 22.0, 22.0, 6.0, 6.0)?;
            r.circle("fill", 29.0, y + 11.0, 6.0, None)?;
            r.set_color(0.9, 0.9, 0.9, 1.0);
            r.print("Desktop & Windows", 46.0, y + 3.0)?;
        }
        // The pane, scrolled: five cards of rows, each a name and keys.
        r.set_scissor(Some((208.0, 40.0, 512.0, 440.0)));
        for card in 0..5 {
            let top = 60.0 + f64::from(card) * 120.0 - shift;
            r.set_color(1.0, 1.0, 1.0, 0.06);
            r.rectangle("fill", 228.0, top, 472.0, 104.0, 10.0, 10.0)?;
            for row in 0..3 {
                let y = top + 8.0 + f64::from(row) * 32.0;
                r.set_color(0.92, 0.92, 0.92, 1.0);
                r.print("Open the launcher", 242.0, y + 4.0)?;
                for key in 0..3 {
                    let x = 590.0 + f64::from(key) * 32.0;
                    r.set_color(1.0, 1.0, 1.0, 0.10);
                    r.rectangle("fill", x, y, 28.0, 20.0, 5.0, 5.0)?;
                    r.set_color(1.0, 1.0, 1.0, 0.30);
                    r.rectangle("line", x, y, 28.0, 20.0, 5.0, 5.0)?;
                    r.set_color(0.9, 0.9, 0.9, 1.0);
                    r.print("Ctrl", x + 3.0, y + 3.0)?;
                }
                r.set_color(1.0, 1.0, 1.0, 0.08);
                r.rectangle("fill", 242.0, y + 27.0, 444.0, 1.0, 0.0, 0.0)?;
            }
        }
        for (i, &image) in pictures.iter().enumerate() {
            let (column, row) = ((i % 4) as f64, (i / 4) as f64);
            let (x, y) = (232.0 + column * 112.0, 70.0 + row * 84.0 - shift);
            r.set_color(1.0, 1.0, 1.0, 1.0);
            // Plain, as icons are drawn, or rounded, as a window's picture is.
            if std::env::var_os("SHINE_PICTURES_PLAIN").is_some() {
                r.draw_canvas(image, x, y, 0.0, 1.0, 1.0, 0.0, 0.0)?;
            } else {
                r.draw_rounded(image, x, y, 8.0, None, None, (0.0, 0.0))?;
            }
            r.set_color(0.9, 0.9, 0.9, 1.0);
            r.print("Evening", x + 4.0, y + 62.0)?;
        }
        r.set_scissor(None);
        Ok(())
    };
    let end = |device: &Device| {
        crate::gpu::batch::flush(device);
        // SAFETY: a GL call on the device's current context.
        unsafe { glow::HasContext::flush(&device.gl) };
        // With `SHINE_TRACE_FRAMES=1`: how many shapes went in how many
        // draws, as a program's own frames are told of.
        crate::trace::frame(std::time::Duration::ZERO, std::time::Duration::ZERO);
    };
    // Twice first: glyphs and shapes take their places in the atlases.
    for _ in 0..2 {
        frame(&mut r, 0.0).expect("a frame");
        end(&device);
    }
    let frames = std::env::var("SHINE_FRAMES").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let began = std::time::Instant::now();
    for i in 0..frames {
        frame(&mut r, f64::from(i % 40) * 3.0).expect("a frame");
        end(&device);
    }
    let took = began.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
    eprintln!("a frame: {took:.3} ms");
}

/// A page of a home screen swiped across, timed, on the GPU and on the
/// CPU: twelve rounded tiles with their names, a dock of five on a pill,
/// and a card the size of an app's in the switcher, all moving by parts
/// of a pixel each frame, as under a finger.
/// `cargo test --release home_screen_swiped_timed -- --ignored --nocapture`
#[test]
#[ignore]
fn home_screen_swiped_timed() {
    let frame = |r: &mut Renderer, shift: f64| -> Result<(), String> {
        r.set_scissor(None);
        r.clear(Some((0.25, 0.2, 0.45, 1.0)));
        for i in 0..12 {
            let (col, row) = (f64::from(i % 4), f64::from(i / 4));
            let (x, y) = (70.0 + col * 188.0 - shift, 84.0 + row * 171.0);
            r.set_color(0.3 + col * 0.1, 0.5, 0.9 - row * 0.2, 1.0);
            r.rectangle("fill", x, y, 96.0, 96.0, 22.0, 22.0)?;
            r.set_color(1.0, 1.0, 1.0, 1.0);
            r.circle("fill", x + 48.0, y + 48.0, 20.0, None)?;
            r.print("Calculator", x + 4.0, y + 108.0)?;
        }
        r.set_color(1.0, 1.0, 1.0, 0.25);
        r.rectangle("fill", 133.0, 1120.0, 534.0, 116.0, 32.0, 32.0)?;
        for i in 0..5 {
            r.set_color(0.2, 0.55, 0.95, 1.0);
            r.rectangle("fill", 151.0 + f64::from(i) * 103.0, 1131.0, 90.0, 90.0, 20.0, 20.0)?;
        }
        r.set_color(0.15, 0.15, 0.17, 0.9);
        r.rectangle("fill", 260.0 + shift * 0.5, 405.0, 280.0, 420.0, 24.0, 24.0)?;
        r.set_color(1.0, 1.0, 1.0, 0.5);
        r.rectangle("fill", 310.0, 1258.0, 180.0, 6.0, 3.0, 3.0)
    };
    let run = |r: &mut Renderer, name: &str| {
        frame(r, 0.0).expect("a frame");
        r.sync_cpu(Which::Screen);
        let frames = 120;
        let began = std::time::Instant::now();
        for i in 0..frames {
            frame(r, f64::from(i) * 3.37).expect("a frame");
        }
        r.sync_cpu(Which::Screen);
        let took = began.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
        eprintln!("{name}: {took:.2} ms a frame");
    };
    let mut cpu = Renderer::headless(800, 1280);
    run(&mut cpu, "CPU");
    // The GPU too, when asked (`SHINE_BENCH_GPU=1`): under WSL's D3D12 a
    // screen this size stops answering.
    if std::env::var_os("SHINE_BENCH_GPU").is_none() {
        return;
    }
    if let Ok(device) = Device::headless() {
        eprintln!("on {}", device.description);
        let mut gpu = Renderer::headless(800, 1280);
        gpu.attach_gpu_always(Rc::new(device));
        run(&mut gpu, "GPU");
    }
}

#[test]
fn a_rounded_shape_moving_by_parts_of_a_pixel_is_no_new_shape() {
    // Tiles, pills and rings under a finger land somewhere new on a pixel
    // every frame. Their coverage is the GPU's own to work out
    // (`gpu::Cover::Round`): none is worked out on the CPU and kept.
    let Some(mut r) = on_a_gpu() else {
        eprintln!("skipped: no GPU");
        return;
    };
    for step in 0..24 {
        let x = 10.0 + f64::from(step) * 0.37;
        r.set_color(0.3, 0.6, 0.9, 1.0);
        r.rectangle("fill", x, 10.0, 60.0, 60.0, 14.0, 14.0).expect("a tile");
        r.rectangle("fill", x, 80.0, 90.0, 24.0, 12.0, 12.0).expect("a pill");
        r.circle("fill", x + 120.0, 40.0, 16.0, None).expect("a knob");
        r.set_line_width(2.0);
        r.rectangle("line", x, 30.0, 40.0, 20.0, 5.0, 5.0).expect("a key cap");
    }
    assert!(r.known.is_empty(), "{} shapes kept", r.known.len());
    assert!(r.screen_texture().is_some(), "drawn on the CPU");
    r.sync_cpu(Which::Screen);
    assert!(r.screen.buf.iter().any(|&p| p != 0), "nothing drawn");
}

/// A gradient over a whole window, as a window's background is: the GPU
/// works out its edges and its ramp, with no coverage from the CPU going
/// up for it (on a tablet, a million pixels a frame).
#[test]
fn a_gradient_rectangle_needs_no_coverage_from_the_cpu() {
    let Some(mut r) = on_a_gpu() else {
        eprintln!("skipped: no GPU");
        return;
    };
    let stops = [
        Stop { at: 0.0, color: [0.3, 0.5, 0.9, 1.0] },
        Stop { at: 1.0, color: [0.7, 0.8, 0.95, 1.0] },
    ];
    let down = GradientKind::Linear { x0: 0.0, y0: 0.0, x1: 0.0, y1: 120.0 };
    r.set_gradient(Gradient::new(down, &stops).unwrap());
    r.rectangle("fill", 0.0, 0.0, 160.0, 120.5, 0.0, 0.0).unwrap();
    assert!(r.screen_texture().is_some(), "not drawn on the GPU");
    assert!(r.scratch.mask.is_empty(), "its coverage went up from the CPU");
}

/// A shape that is new at every frame (an icon zooming, a graph's line,
/// a spinner turning) is covered by the GPU from its edges: nothing of
/// it is worked out on the CPU.
#[test]
fn a_shape_new_each_frame_is_covered_by_the_gpu_alone() {
    let Some(mut r) = on_a_gpu() else {
        eprintln!("skipped: no GPU");
        return;
    };
    r.set_line_width(2.0);
    for frame in 0..12 {
        let at = f64::from(frame) * 0.37;
        r.line(10.0 + at, 20.0, 120.0, 90.0 - at).unwrap();
        r.arc("line", 80.0, 60.0, 20.0 + at, 0.0, 1.0 + at, "open").unwrap();
        r.polygon("fill", &[(5.0 + at, 5.0), (40.0, 9.0 + at), (20.0, 35.0)]).unwrap();
    }
    assert!(r.screen_texture().is_some(), "not drawn on the GPU");
    assert!(r.scratch.mask.is_empty(), "coverage went up from the CPU");
}

/// A shape drawn again where it was (an icon at rest) is kept in the
/// shape atlas the second time, and drawn from there after: its edges
/// are not gone through at every frame.
#[test]
fn a_shape_drawn_again_is_kept_and_drawn_from_the_atlas() {
    let Some(mut r) = on_a_gpu() else {
        eprintln!("skipped: no GPU");
        return;
    };
    let shape = [(5.3, 5.0), (40.0, 9.6), (20.0, 35.2)];
    r.polygon("fill", &shape).unwrap();
    assert!(r.scratch.mask.is_empty(), "covered on the CPU the first time");
    r.polygon("fill", &shape).unwrap();
    assert!(!r.scratch.mask.is_empty(), "not kept the second time");
    r.scratch.mask = Vec::new();
    r.polygon("fill", &shape).unwrap();
    assert!(r.scratch.mask.is_empty(), "covered again, not drawn from the atlas");
}
