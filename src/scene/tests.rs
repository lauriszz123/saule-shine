//! Scenes drawn on a chip and looked at pixel by pixel: the machine's GPU,
//! or Mesa's software renderer (`GALLIUM_DRIVER=llvmpipe`). Skipped, with a
//! note, where the machine has no EGL at all.

use std::rc::Rc;

use super::*;
use crate::gpu::Device;
use crate::render::Renderer;

const W: i64 = 160;
const H: i64 = 120;

fn device() -> Option<Rc<Device>> {
    match Device::headless() {
        Ok(dev) => Some(Rc::new(dev)),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

fn on_a_gpu(dev: &Rc<Device>) -> Renderer {
    let mut r = Renderer::headless(W as usize, H as usize);
    r.attach_gpu_always(Rc::clone(dev));
    r
}

/// A camera at `(0, 0, z)` looking at the origin.
fn camera(z: f64) -> Camera {
    let mut c = Camera::perspective(40.0, 0.05, 100.0).unwrap();
    c.look_at(0.0, 0.0, z, 0.0, 0.0, 0.0).unwrap();
    c
}

/// Lit from everywhere alike: a matt surface comes out in its own colour.
fn evenly_lit() -> Scene {
    let s = Scene::new();
    s.set_ambient(0xFFFF_FFFF, None, None);
    s
}

fn shoot(r: &mut Renderer, s: &Scene, c: &Camera, canvas: i64) -> Stats {
    let drawn = r.render_scene(&s.data, &c.data, canvas, None).unwrap();
    drawn.unwrap_or_else(|| panic!("not drawn: {:?}", r.scene_problem(None)))
}

fn pixel(r: &mut Renderer, canvas: i64, x: i64, y: i64) -> [i32; 4] {
    r.get_pixel(canvas, x, y).unwrap().to_be_bytes().map(i32::from)
}

#[track_caller]
fn near(got: [i32; 4], want: [i32; 4], by: i32, what: &str) {
    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() <= by), "{what}: {got:?}, not {want:?}");
}

/// A little of everything a pass can change the chip's state for.
fn busy() -> Scene {
    let s = Scene::new();
    s.set_background(0x8020_4060);
    let floor = Mesh::plane(4.0, 4.0).unwrap();
    s.add(Some(&floor), Some(&Material3D::new(None, None, None))).set_position(0.0, -0.5, 0.0).unwrap();
    s.add(Some(&Mesh::sphere(0.4, None).unwrap()), Some(&Material3D::new(Some(0xFFFF_0000), None, None)));
    let glass = s.add(Some(&Mesh::cuboid(0.5, 0.5, 0.5).unwrap()), Some(&Material3D::new(Some(0x8000_FF00), None, None)));
    glass.set_position(0.3, 0.0, 0.6).unwrap();
    glass.set_scale(-1.0, Some(1.0), Some(1.0)).unwrap();
    let sun = SObject::new(Light::sun(0.5, 1.0, 0.5, None, None).unwrap());
    sun.borrow().unwrap().set_shadow(true, None).unwrap();
    s.add_light(sun).unwrap();
    let spot = SObject::new(Light::spot(0.0, 2.0, 0.0, 0.0, -1.0, 0.0, 60.0, 5.0, None, None).unwrap());
    spot.borrow().unwrap().set_shadow(true, None).unwrap();
    s.add_light(spot).unwrap();
    s
}

/// Two frames of ordinary drawing, `between` them something else.
fn flat_drawing(r: &mut Renderer, mut between: impl FnMut(&mut Renderer)) -> Vec<u32> {
    let canvas = r.new_canvas(40, 30).unwrap();
    for frame in 0..2 {
        r.clear(Some((0.2, 0.3, 0.4, 1.0)));
        r.set_scissor(Some((5.0, 5.0, 140.0, 100.0)));
        r.set_color(0.9, 0.5, 0.2, 0.7);
        r.rectangle("fill", 10.0, 10.0, 60.0, 40.0, 0.0, 0.0).unwrap();
        between(r);
        r.rectangle("fill", 40.3, 30.0, 60.0, 40.0, 8.0, 8.0).unwrap();
        r.circle("line", 100.0, 60.0, 25.0, None).unwrap();
        r.print("Shine", 20.0, 80.0).unwrap();
        between(r);
        r.set_canvas(Some(canvas)).unwrap();
        r.set_scissor(None);
        r.clear(Some((0.0, 0.0, 0.0, 0.0)));
        r.rectangle("fill", 3.0, 3.0, 20.0 + f64::from(frame), 20.0, 4.0, 4.0).unwrap();
        between(r);
        r.set_canvas(None).unwrap();
        r.set_color(1.0, 1.0, 1.0, 1.0);
        r.draw_canvas(canvas, 100.0, 10.0, 0.3, 1.2, 1.2, 0.0, 0.0).unwrap();
        between(r);
    }
    r.sync_cpu(crate::render::Which::Screen);
    r.screen.buf.clone()
}

#[test]
fn flat_drawing_is_the_same_with_scenes_drawn_in_between() {
    let Some(dev) = device() else { return };
    let without = flat_drawing(&mut on_a_gpu(&dev), |_| ());
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(64, 48).unwrap();
    let (scene, mut c) = (busy(), camera(3.0));
    let shown = r.new_canvas(16, 16).unwrap();
    let mut bend = 0.0;
    let with = flat_drawing(&mut r, |r| {
        // Bent every other time, which ends the pass another way; and with
        // a canvas on a surface.
        bend = if bend == 0.0 { -0.2 } else { 0.0 };
        c.set_distortion(bend, None);
        r.set_pixel(shown, 3, 3, 0xFFFF_FFFF).unwrap();
        shoot(r, &scene, &c, view);
    });
    assert!(without == with, "drawing 3D changed what 2D draws, on {}", dev.description);
}

#[test]
fn a_colour_evenly_lit_comes_out_as_it_is_the_right_way_up() {
    let Some(dev) = device() else { return };
    for gpu in [true, false] {
        // Without a GPU of its own, the view is drawn elsewhere and read
        // back: the same picture.
        let mut r = if gpu { on_a_gpu(&dev) } else { Renderer::headless(W as usize, H as usize) };
        let view = r.new_canvas(W, H).unwrap();
        let s = evenly_lit();
        s.set_background(0xFF10_2030);
        let ball = Mesh::cuboid(0.4, 0.4, 0.4).unwrap();
        // Up and to the right, in a colour with nothing twice in it.
        let m = Material3D::new(Some(0xFFC0_6020), Some(1.0), None);
        s.add(Some(&ball), Some(&m)).set_position(0.8, 0.6, 0.0).unwrap();
        let stats = shoot(&mut r, &s, &camera(4.0), view);
        assert_eq!((stats.copies, stats.draws), (1, 1));
        near(pixel(&mut r, view, 10, 110), [255, 0x10, 0x20, 0x30], 1, "behind");
        // The least shine on top of it, and four fifths of white untouched.
        near(pixel(&mut r, view, 113, 28), [255, 0xC0, 0x60, 0x20], 22, "the box");
        let p = pixel(&mut r, view, 113, 28);
        assert!(p[1] > p[2] + 40 && p[2] > p[3] + 20, "red over green over blue: {p:?}");
    }
}

#[test]
fn an_unlit_colour_is_exact() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    s.add(Some(&Mesh::cuboid(9.0, 9.0, 0.1).unwrap()), Some(&Material3D::unlit(Some(0xFFFA_8001))));
    shoot(&mut r, &s, &camera(4.0), view);
    near(pixel(&mut r, view, 80, 60), [255, 0xFA, 0x80, 0x01], 1, "unlit");
}

#[test]
fn a_canvas_on_a_surface_is_as_it_was_last_drawn() {
    let Some(dev) = device() else { return };
    for gpu in [true, false] {
        let mut r = if gpu { on_a_gpu(&dev) } else { Renderer::headless(W as usize, H as usize) };
        let (view, shown) = (r.new_canvas(W, H).unwrap(), r.new_canvas(32, 32).unwrap());
        let s = Scene::new();
        let m = Material3D::unlit(None);
        let kept = SObject::new(Mesh::plane(1.0, 1.0).unwrap()).into();
        m.set_live(Some(Live { handle: shown, _kept: kept }));
        s.add(Some(&Mesh::cuboid(2.0, 2.0, 0.1).unwrap()), Some(&m));
        for top in [0xFFFF_0000u32, 0xFF00_80FF] {
            // Its upper half in one colour, the lower in another.
            r.fill_rect(shown, 0, 0, 32, 16, top).unwrap();
            r.fill_rect(shown, 0, 16, 32, 16, 0xFFFF_FFFF).unwrap();
            shoot(&mut r, &s, &camera(4.0), view);
            near(pixel(&mut r, view, 80, 40), top.to_be_bytes().map(i32::from), 2, "the upper half");
            near(pixel(&mut r, view, 80, 80), [255; 4], 2, "the lower half");
        }
    }
}

#[test]
fn an_image_s_new_bytes_show_on_a_surface_and_flat() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let (view, image) = (r.new_canvas(W, H).unwrap(), r.new_blank_image(8, 4).unwrap());
    let s = Scene::new();
    let m = Material3D::unlit(None);
    m.set_live(Some(Live { handle: image, _kept: SObject::new(Mesh::plane(1.0, 1.0).unwrap()).into() }));
    s.add(Some(&Mesh::cuboid(2.0, 2.0, 0.1).unwrap()), Some(&m));
    for grey in [40u8, 200] {
        r.set_bytes(image, &[grey; 32], "gray", "Image.setBytes").unwrap();
        r.draw_canvas(image, 4.0, 4.0, 0.0, 1.0, 1.0, 0.0, 0.0).unwrap();
        shoot(&mut r, &s, &camera(4.0), view);
        let g = i32::from(grey);
        near(pixel(&mut r, view, 80, 60), [255, g, g, g], 1, "on a surface");
        r.sync_cpu(crate::render::Which::Screen);
        near(r.screen.buf[W as usize * 6 + 6].to_be_bytes().map(i32::from), [255, g, g, g], 1, "drawn flat");
    }
    assert!(r.set_bytes(image, &[0; 31], "gray", "Image.setBytes").unwrap_err().contains("32 bytes, not 31"));
    assert!(r.set_bytes(image, &[0; 32], "bgr", "Image.setBytes").is_err());
    r.set_bytes(image, &[1, 2, 3, 4].repeat(32), "rgba", "Image.setBytes").unwrap();
    assert_eq!(r.get_pixel(image, 7, 3).unwrap(), 0x0401_0203);
    assert_eq!(r.get_bytes(image, "rgb", "Image.getBytes").unwrap(), [1, 2, 3].repeat(32));
}

#[test]
fn a_canvas_s_bytes_are_what_was_drawn() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let canvas = r.new_canvas(3, 2).unwrap();
    r.set_canvas(Some(canvas)).unwrap();
    r.clear(Some((1.0, 0.0, 0.0, 1.0)));
    r.set_canvas(None).unwrap();
    assert_eq!(r.get_bytes(canvas, "rgba", "f").unwrap(), [255, 0, 0, 255].repeat(6));
    assert_eq!(r.get_bytes(canvas, "gray", "f").unwrap(), [76; 6]);
}

/// How light the canvas is at a pixel.
fn light_at(r: &mut Renderer, view: i64, x: i64, y: i64) -> i32 {
    let [_, a, b, c] = pixel(r, view, x, y);
    a + b + c
}

#[test]
fn a_sun_and_a_spot_throw_shadows_at_a_centimetre_and_at_a_room() {
    let Some(dev) = device() else { return };
    // The same view a hundred times larger: a post on a floor, lit from the
    // left, seen from above in front.
    for (size, soft) in [(0.05, 0.002), (0.5, 0.008), (5.0, 0.05)] {
        for sun in [true, false] {
            let mut r = on_a_gpu(&dev);
            let view = r.new_canvas(W, H).unwrap();
            let s = Scene::new();
            s.set_ambient(0xFF80_8080, None, Some(0.3));
            let floor = Mesh::plane(size * 20.0, size * 20.0).unwrap();
            s.add(Some(&floor), Some(&Material3D::new(None, Some(1.0), None)));
            let post = s.add(Some(&Mesh::cuboid(size * 0.2, size, size * 0.2).unwrap()), None);
            post.set_position(0.0, size * 0.5, 0.0).unwrap();
            let light = if sun {
                Light::sun(-1.0, 1.0, 0.0, None, None)
            } else {
                let strength = size * size * 4.0;
                Light::spot(-size * 1.5, size * 1.5, 0.0, 1.0, -1.0, 0.0, 80.0, size * 10.0, None, Some(strength))
            }
            .unwrap();
            light.set_shadow(true, None).unwrap();
            light.set_softness(soft).unwrap();
            s.add_light(SObject::new(light)).unwrap();
            let mut c = Camera::perspective(40.0, size * 0.1, size * 100.0).unwrap();
            c.look_at(0.0, size * 3.0, size * 3.0, 0.0, 0.0, 0.0).unwrap();
            let stats = shoot(&mut r, &s, &c, view);
            assert!(stats.shadows >= 1);
            let what = format!("size {size}, sun {sun}, on {}", dev.description);
            let at = |x: f64, z: f64| {
                let (px, py, _) = c.project(&s, x * size, 0.0, z * size, W, H).unwrap();
                (px as i64, py as i64)
            };
            let (x, y) = at(0.4, 0.0);
            let dark = light_at(&mut r, view, x, y);
            // Just behind where the post stands: no gap of light there.
            let (x, y) = at(0.15, 0.0);
            let foot = light_at(&mut r, view, x, y);
            let (x, y) = at(-0.4, 0.0);
            let lit = light_at(&mut r, view, x, y);
            assert!(lit > dark + 100, "{what}: {lit} lit, {dark} in shadow");
            assert!((foot - dark).abs() < 40, "{what}: {foot} at the post's foot, {dark} in its shadow");
            // No stripes on the floor: neighbours are alike.
            for i in 0..20 {
                let (x, y) = at(-0.3 - f64::from(i) * 0.02, 0.5);
                let one = light_at(&mut r, view, x, y);
                let next = light_at(&mut r, view, x + 1, y);
                assert!((one - next).abs() < 12, "{what}: {one} beside {next} on the open floor");
            }
            // The same again draws no map again.
            assert_eq!(shoot(&mut r, &s, &c, view).shadows, 0, "{what}");
            post.set_visible(false).unwrap();
            shoot(&mut r, &s, &c, view);
            let (x, y) = at(0.4, 0.0);
            assert!(light_at(&mut r, view, x, y) > dark + 60, "{what}: a shadow of nothing");
        }
    }
}

#[test]
fn what_is_near_hides_what_is_far_and_glass_does_not() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    let wall = Mesh::cuboid(3.0, 3.0, 0.1).unwrap();
    let front = Material3D::unlit(Some(0xFFFF_0000));
    s.add(Some(&wall), Some(&front)).set_position(0.0, 0.0, 1.0).unwrap();
    let back = s.add(Some(&wall), Some(&Material3D::unlit(Some(0xFF00_00FF))));
    shoot(&mut r, &s, &camera(5.0), view);
    near(pixel(&mut r, view, 80, 60), [255, 255, 0, 0], 1, "the near one");
    front.set_color(0x80FF_0000);
    shoot(&mut r, &s, &camera(5.0), view);
    let [a, red, green, blue] = pixel(&mut r, view, 80, 60);
    assert!(a == 255 && red > 100 && green < 5 && blue > 100, "both: {red} {green} {blue}");
    // Layers: a camera that does not look at the back one's.
    back.set_layer(2).unwrap();
    let mut c = camera(5.0);
    c.set_layers(1);
    assert_eq!(shoot(&mut r, &s, &c, view).copies, 1);
    c.set_layers(3);
    assert_eq!(shoot(&mut r, &s, &c, view).copies, 2);
}

#[test]
fn a_view_with_nothing_behind_it_can_be_drawn_over_a_picture() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    s.set_background(0);
    s.add(Some(&Mesh::sphere(1.0, None).unwrap()), Some(&Material3D::unlit(Some(0xFFFF_FFFF))));
    shoot(&mut r, &s, &camera(5.0), view);
    assert_eq!(pixel(&mut r, view, 2, 2)[0], 0);
    near(pixel(&mut r, view, 80, 60), [255; 4], 1, "the ball");
    // Its smooth edge: less of it, no darker, as canvases have it.
    let mut edges = 0;
    for x in 0..W {
        let [a, red, _, _] = pixel(&mut r, view, x, 60);
        if a > 8 && a < 248 {
            edges += 1;
            assert!(red > 250, "alpha {a}, red {red}");
        }
    }
    assert!(edges > 0, "no smooth edge on {}", dev.description);
}

#[test]
fn a_bent_view_has_things_where_the_camera_says() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    let dot = Mesh::sphere(0.08, None).unwrap();
    let white = Material3D::unlit(None);
    let places = [(1.4, 1.0), (-1.4, 1.0), (0.7, -0.9), (0.0, 0.0), (-1.5, 0.0)];
    for (x, y) in places {
        s.add(Some(&dot), Some(&white)).set_position(x, y, 0.0).unwrap();
    }
    let mut c = Camera::perspective(70.0, 0.05, 100.0).unwrap();
    c.look_at(0.0, 0.0, 2.0, 0.0, 0.0, 0.0).unwrap();
    for (k1, k2) in [(0.0, 0.0), (-0.25, 0.04), (0.15, 0.0)] {
        c.set_distortion(k1, Some(k2));
        shoot(&mut r, &s, &c, view);
        for (x, y) in places {
            let (px, py, _) = c.project(&s, x, y, 0.0, W, H).unwrap();
            if px > 3.0 && py > 3.0 && px < W as f64 - 3.0 && py < H as f64 - 3.0 {
                let got = pixel(&mut r, view, px as i64, py as i64);
                assert!(got[1] > 200, "k1 {k1}: nothing at {px} {py}: {got:?}");
            }
        }
    }
}

#[test]
fn many_copies_are_one_draw_and_what_is_out_of_sight_is_none() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    let (mesh, m) = (Mesh::cuboid(0.01, 0.01, 0.01).unwrap(), Material3D::new(None, None, None));
    let pins = s.add_instances(&mesh, &m, 0).unwrap();
    let mut values = Vec::new();
    for i in 0..1000 {
        // Half of them behind the camera.
        let z = if i % 2 == 0 { 0.0 } else { 9.0 };
        values.extend([f64::from(i % 30) * 0.02 - 0.3, f64::from(i / 30) * 0.02 - 0.3, z, 0.0, 0.0, 0.0, 1.0]);
    }
    pins.set_instances(values).unwrap();
    for x in 0..5 {
        s.add(Some(&mesh), Some(&m)).set_position(f64::from(x) * 0.1, 0.0, 0.0).unwrap();
    }
    let stats = shoot(&mut r, &s, &camera(3.0), view);
    assert_eq!((stats.copies, stats.draws), (505, 1));
}

#[test]
fn a_program_with_no_scenes_makes_nothing_for_them() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    flat_drawing(&mut r, |_| ());
    assert!(r.scenes.is_none());
}

#[test]
fn holes_are_holes_in_shadows_too() {
    let Some(dev) = device() else { return };
    let mut r = on_a_gpu(&dev);
    let view = r.new_canvas(W, H).unwrap();
    let s = Scene::new();
    s.add(Some(&Mesh::plane(4.0, 4.0).unwrap()), Some(&Material3D::new(None, Some(1.0), None)));
    // Its left half there, its right half not.
    let half: Vec<u8> = (0..16).flat_map(|i| [255, 255, 255, if i % 4 < 2 { 255 } else { 0 }]).collect();
    let leaf = Material3D::new(None, None, None);
    leaf.set_texture(Some(&Texture3D::from_bytes(SBytes::new(half), 4, 4, "rgba").unwrap()));
    leaf.set_cutoff(None);
    s.add(Some(&Mesh::plane(1.0, 1.0).unwrap()), Some(&leaf)).set_position(0.0, 1.0, 0.0).unwrap();
    let sun = Light::sun(0.0, 1.0, 0.0, None, None).unwrap();
    sun.set_shadow(true, None).unwrap();
    s.add_light(SObject::new(sun)).unwrap();
    let mut c = Camera::perspective(40.0, 0.05, 100.0).unwrap();
    // From under the leaf's height, so that it hides none of the floor.
    c.look_at(0.0, 0.8, 3.0, 0.0, 0.0, 0.0).unwrap();
    shoot(&mut r, &s, &c, view);
    let mut at = |x: f64| {
        let (px, py, _) = c.project(&s, x, 0.0, 0.0, W, H).unwrap();
        light_at(&mut r, view, px as i64, py as i64)
    };
    let (under, open) = (at(-0.25), at(0.25));
    assert!(open > under + 100, "{open} under the hole, {under} under the leaf");
}

/// A room with much in it, timed: `cargo test --release scenes_timed --
/// --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn scenes_timed() {
    let Some(dev) = device() else { return };
    eprintln!("{}", dev.description);
    let s = Scene::new();
    s.add(Some(&Mesh::plane(6.0, 5.0).unwrap()), None);
    let meshes = [
        Mesh::cuboid(0.1, 0.1, 0.1).unwrap(),
        Mesh::sphere(0.06, None).unwrap(),
        Mesh::round_box(0.12, 0.1, 0.08, 0.01, None).unwrap(),
        Mesh::cylinder(0.05, 0.1, None, None).unwrap(),
    ];
    let materials: Vec<Material3D> =
        (0..40).map(|i| Material3D::new(Some(0xFF00_0000 | (i * 0x0005_0307 + 0x40_4040)), Some(0.5), None)).collect();
    let mut nodes = Vec::new();
    for i in 0..500usize {
        let n = s.add(Some(&meshes[i % 4]), Some(&materials[i % 40]));
        n.set_position((i % 25) as f64 * 0.2 - 2.4, 0.06, (i / 25) as f64 * 0.2 - 2.0).unwrap();
        nodes.push(n);
    }
    let sun = Light::sun(0.5, 1.0, 0.4, None, None).unwrap();
    sun.set_shadow(true, None).unwrap();
    s.add_light(SObject::new(sun)).unwrap();
    let spot = Light::spot(0.0, 2.2, 0.0, 0.0, -1.0, 0.1, 100.0, 5.0, None, None).unwrap();
    spot.set_shadow(true, None).unwrap();
    s.add_light(SObject::new(spot)).unwrap();
    let mut c = Camera::perspective(50.0, 0.05, 30.0).unwrap();
    c.look_at(1.8, 1.6, 2.6, 0.0, 0.0, 0.0).unwrap();
    for (w, h) in [(640, 360), (1280, 720)] {
        let mut r = on_a_gpu(&dev);
        let view = r.new_canvas(w, h).unwrap();
        for (what, moving, read) in [("still", false, false), ("moving", true, false), ("moving, read back", true, true)] {
            let mut stats = Stats::default();
            let mut run = |n: i32| {
                let began = std::time::Instant::now();
                for i in 0..n {
                    if moving {
                        nodes[0].set_position(0.0, 0.3 + 0.01 * f64::from(i % 9), 0.0).unwrap();
                    }
                    stats = shoot(&mut r, &s, &c, view);
                    if read {
                        r.get_bytes(view, "rgb", "f").unwrap();
                    }
                }
                // SAFETY: a GL call on the current context.
                unsafe { glow::HasContext::finish(&dev.gl) };
                began.elapsed().as_secs_f64() * 1000.0 / f64::from(n)
            };
            run(5);
            let each = run(60);
            eprintln!("{w}×{h} {what}: {each:.2} ms ({stats:?})");
        }
    }
}
