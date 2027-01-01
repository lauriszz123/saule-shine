//! Drawing a scene into a texture: what is kept on the chip for it, the
//! shadow maps, and the pass itself.
//!
//! Made the first time a scene is drawn, on the device Shine draws on or,
//! where Shine draws on the processor, on one of its own. Whatever state a
//! pass changes is put back as the rest of Shine leaves it ([`Restore`]).

use std::cell::Ref;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::{offset_of, size_of};
use std::rc::{Rc, Weak};

use glow::HasContext;

use super::camera::CameraData;
use super::graph::SceneData;
use super::light::{Kind, LightData};
use super::material::{MaterialData, MaterialRef, TextureData, Through};
use super::math::{Frustum, Mat4, Vec3, vec3};
use super::mesh::{FLOATS, MeshData};
use super::shaders::{
    FACING, Key, MOST_LIGHTS, MOST_SPOT_SHADOWS, MOST_SUN_MAPS, PLACE, Program, ROWS, TINT, UV, View,
};
use super::shadow::{self, Ball, Map};
use crate::gpu::{Device, Texture};
use crate::raster::Surface;

/// Numbers a copy of a mesh: the three rows of its matrix, and its tint.
const COPY: usize = 16;
/// Views a target or a live picture may go unused before it is let go of.
const IDLE: u64 = 240;

/// What a view took to draw.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stats {
    pub(crate) copies: usize,
    pub(crate) draws: usize,
    pub(crate) triangles: usize,
    /// Shadow maps drawn, and not kept from the view before.
    pub(crate) shadows: usize,
}

/// A mesh on the chip.
struct Shape {
    of: Weak<MeshData>,
    array: glow::VertexArray,
    vertices: glow::Buffer,
    indices: glow::Buffer,
    count: i32,
    kind: u32,
}

struct Picture {
    of: Weak<TextureData>,
    texture: glow::Texture,
    repeat: bool,
    smooth: bool,
}

/// A canvas or image as it last was, ready to lie on a surface.
struct LivePicture {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
    w: usize,
    h: usize,
    /// Which pixels it holds: a canvas's version, or theirs hashed.
    version: u64,
    used: u64,
}

/// What a view is drawn into before the canvas gets it.
struct Target {
    w: usize,
    h: usize,
    samples: i32,
    framebuffer: glow::Framebuffer,
    colour: glow::Renderbuffer,
    depth: glow::Renderbuffer,
    /// The finished view as a texture, where a last pass bends it.
    whole: Option<Texture>,
    used: u64,
}

/// Shadow maps of one kind of light, a layer each.
struct Maps {
    texture: glow::Texture,
    side: usize,
    layers: Vec<glow::Framebuffer>,
    /// What each was drawn from, so that nothing is drawn twice.
    holds: Vec<u64>,
}

/// Something of the scene in its place, for one view.
struct Item<'a> {
    mesh: &'a Rc<MeshData>,
    material: &'a MaterialRef,
    world: Mat4,
    tint: [f32; 4],
    ball: Ball,
    casts: bool,
    layers: u32,
}

/// Copies of one mesh in one material, drawn together.
struct Run<'a> {
    item: &'a Item<'a>,
    mirrored: bool,
    first: usize,
    count: usize,
}

pub(crate) struct Drawer {
    pub(crate) dev: Rc<Device>,
    programs: HashMap<Key, Program>,
    /// By whether it has holes, and whether a texture says where.
    shadow_programs: HashMap<(bool, bool), Program>,
    copy_program: Option<Program>,
    lens_programs: HashMap<bool, Program>,
    shapes: HashMap<u64, Shape>,
    /// By its number and whether it holds colours.
    pictures: HashMap<(u64, bool), Picture>,
    live: HashMap<i64, LivePicture>,
    targets: Vec<Target>,
    sun_maps: Option<Maps>,
    spot_maps: Option<Maps>,
    view: glow::Buffer,
    copies: glow::Buffer,
    /// With nothing in it: what a pass over a whole texture is drawn with.
    bare: glow::VertexArray,
    most_samples: i32,
    /// How many ways a slanting texture is looked at; 1 where it cannot be.
    slant: f32,
    /// This chip will not copy smooth edges straight into a canvas: a pass
    /// over a texture does it. Found out by the first view.
    by_pass: Option<bool>,
    views: u64,
    scratch: Vec<f32>,
}

/// Puts back what a pass changed, however it ends: the rest of Shine sets
/// what it needs for each draw, and takes these to be so.
struct Restore<'a>(&'a Device);

impl<'a> Restore<'a> {
    /// Shapes gathered so far are drawn first.
    fn after(dev: &'a Device) -> Restore<'a> {
        crate::gpu::batch::flush(dev);
        Restore(dev)
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        let gl = &self.0.gl;
        // SAFETY: GL calls on the device's current context.
        unsafe {
            self.0.bind_own_vertex_array();
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.front_face(glow::CCW);
            gl.depth_mask(true);
            gl.depth_func(glow::LESS);
            if !self.0.es() {
                gl.disable(glow::FRAMEBUFFER_SRGB);
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }
}

/// Why `dev` cannot draw scenes; `None` where it can.
pub(crate) fn lacking(dev: &Device) -> Option<String> {
    let v = dev.gl.version();
    let enough = if v.is_embedded { v.major >= 3 } else { (v.major, v.minor) >= (3, 3) };
    (!enough).then(|| {
        format!(
            "3D needs OpenGL ES 3.0 or OpenGL 3.3, and the graphics chip has {}",
            dev.description
        )
    })
}

fn gl_error(gl: &glow::Context) -> Option<u32> {
    let mut first = None;
    // SAFETY: a query on the current context. No more than a few can wait.
    for _ in 0..16 {
        match unsafe { gl.get_error() } {
            glow::NO_ERROR => break,
            e => first = first.or(Some(e)),
        }
    }
    first
}

/// The colour as a texture holds it, red and blue the other way round, as
/// all of Shine's are.
fn swapped(c: [f32; 4]) -> [f32; 4] {
    [c[2], c[1], c[0], c[3]]
}

fn hash_of(parts: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

fn bits(m: &Mat4) -> [u32; 16] {
    m.0.map(f32::to_bits)
}

// A program is looked up again once made: making one can fail, and drawing
// with one borrows the rest.
#[allow(clippy::map_entry)]
impl Drawer {
    pub(crate) fn new(dev: Rc<Device>) -> Result<Drawer, String> {
        if let Some(why) = lacking(&dev) {
            return Err(why);
        }
        crate::gpu::batch::flush(&dev);
        let gl = &dev.gl;
        // SAFETY: GL calls on the device's current context.
        let (view, copies, bare, most_samples, slant) = unsafe {
            let slanting = gl.supported_extensions().contains("GL_EXT_texture_filter_anisotropic")
                && !crate::gpu::software_renderer(&dev.description);
            (
                gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?,
                gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?,
                gl.create_vertex_array().map_err(|e| format!("GL vertex array: {e}"))?,
                gl.get_parameter_i32(glow::MAX_SAMPLES).max(1),
                if slanting { gl.get_parameter_f32(glow::MAX_TEXTURE_MAX_ANISOTROPY_EXT).min(8.0) } else { 1.0 },
            )
        };
        gl_error(gl);
        Ok(Drawer {
            dev,
            programs: HashMap::new(),
            shadow_programs: HashMap::new(),
            copy_program: None,
            lens_programs: HashMap::new(),
            shapes: HashMap::new(),
            pictures: HashMap::new(),
            live: HashMap::new(),
            targets: Vec::new(),
            sun_maps: None,
            spot_maps: None,
            view,
            copies,
            bare,
            most_samples,
            slant,
            by_pass: None,
            views: 0,
            scratch: Vec::new(),
        })
    }

    pub(crate) fn most_samples(&self) -> i32 {
        self.most_samples
    }

    /// The canvases and images `scene`'s surfaces show, each once.
    pub(crate) fn shows(scene: &SceneData) -> Vec<i64> {
        let mut handles: Vec<i64> = scene
            .nodes()
            .filter(|n| n.shown)
            .flat_map(|n| &n.parts)
            .filter_map(|p| p.material.borrow().live.as_ref().map(|l| l.handle))
            .collect();
        handles.sort_unstable();
        handles.dedup();
        handles
    }

    /// Take canvas `handle` as it is now, from its own texture on the same
    /// chip. `version` is a number its pixels alone have.
    pub(crate) fn take_live(&mut self, handle: i64, version: u64, from: &Texture) -> Result<(), String> {
        if !self.live_room(handle, version, from.w, from.h)? {
            return Ok(());
        }
        let dev = Rc::clone(&self.dev);
        let _restore = Restore::after(&dev);
        let gl = &dev.gl;
        if self.copy_program.is_none() {
            self.copy_program = Some(Program::copy(gl, dev.es())?);
        }
        let (Some(program), Some(to)) = (&self.copy_program, self.live.get(&handle)) else { return Ok(()) };
        // SAFETY: GL calls on the current context, on objects made on it.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(to.framebuffer));
            gl.viewport(0, 0, to.w as i32, to.h as i32);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            if !dev.es() {
                gl.enable(glow::FRAMEBUFFER_SRGB);
            }
            gl.use_program(Some(program.program));
            if let Some(at) = gl.get_uniform_location(program.program, "from") {
                gl.uniform_1_i32(Some(&at), 0);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(from.texture));
            gl.bind_vertex_array(Some(self.bare));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_texture(glow::TEXTURE_2D, Some(to.texture));
            gl.generate_mipmap(glow::TEXTURE_2D);
        }
        Ok(())
    }

    /// [`Drawer::take_live`] for a canvas whose pixels are the processor's.
    pub(crate) fn take_live_pixels(&mut self, handle: i64, from: &Surface) -> Result<(), String> {
        if !self.live_room(handle, hash_of(&from.buf), from.w, from.h)? {
            return Ok(());
        }
        let Some(to) = self.live.get(&handle) else { return Ok(()) };
        let pixels = TextureData::of(from).pixels;
        crate::gpu::batch::flush(&self.dev);
        let gl = &self.dev.gl;
        // SAFETY: as above; `pixels` is the texture's size.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(to.texture));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                to.w as i32,
                to.h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
            gl.generate_mipmap(glow::TEXTURE_2D);
        }
        Ok(())
    }

    /// Room for live picture `handle`, `w` × `h`; whether its pixels are
    /// still to come.
    fn live_room(&mut self, handle: i64, version: u64, w: usize, h: usize) -> Result<bool, String> {
        if let Some(known) = self.live.get_mut(&handle) {
            known.used = self.views;
            // A canvas never changes size.
            return Ok(std::mem::replace(&mut known.version, version) != version);
        }
        crate::gpu::batch::flush(&self.dev);
        let gl = &self.dev.gl;
        // SAFETY: GL calls on the current context.
        let (texture, framebuffer) = unsafe {
            let texture = self.new_picture(w, h, None, true, true, true)?;
            let framebuffer = gl.create_framebuffer().map_err(|e| format!("GL framebuffer: {e}"))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            (texture, framebuffer)
        };
        self.live.insert(handle, LivePicture { texture, framebuffer, w, h, version, used: self.views });
        Ok(true)
    }

    /// A texture for surfaces, with room for its smaller copies made if it
    /// has no pixels yet.
    ///
    /// # Safety
    ///
    /// The device's context is current.
    unsafe fn new_picture(
        &self,
        w: usize,
        h: usize,
        pixels: Option<&[u8]>,
        colours: bool,
        repeat: bool,
        smooth: bool,
    ) -> Result<glow::Texture, String> {
        let gl = &self.dev.gl;
        crate::gpu::hand_over(gl, 0);
        // SAFETY: the caller's; `pixels` are `w` × `h` of them.
        unsafe {
            let texture = gl.create_texture().map_err(|e| format!("GL texture: {e}"))?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.set_sampling(repeat, smooth);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                (if colours { glow::SRGB8_ALPHA8 } else { glow::RGBA8 }) as i32,
                w as i32,
                h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(pixels),
            );
            gl.generate_mipmap(glow::TEXTURE_2D);
            Ok(texture)
        }
    }

    /// How the texture bound is looked at.
    ///
    /// # Safety
    ///
    /// The device's context is current, with a texture bound.
    unsafe fn set_sampling(&self, repeat: bool, smooth: bool) {
        let gl = &self.dev.gl;
        let wrap = if repeat { glow::REPEAT } else { glow::CLAMP_TO_EDGE };
        let near = if smooth { glow::LINEAR } else { glow::NEAREST };
        // SAFETY: the caller's.
        unsafe {
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR),
                (glow::TEXTURE_MAG_FILTER, near),
                (glow::TEXTURE_WRAP_S, wrap),
                (glow::TEXTURE_WRAP_T, wrap),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            if self.slant > 1.0 {
                gl.tex_parameter_f32(glow::TEXTURE_2D, glow::TEXTURE_MAX_ANISOTROPY_EXT, self.slant);
            }
        }
    }

    /// The mesh on the chip, sent there the first time.
    fn keep_shape(&mut self, mesh: &Rc<MeshData>) -> Result<(), String> {
        if self.shapes.contains_key(&mesh.id) {
            return Ok(());
        }
        let gl = &self.dev.gl;
        crate::gpu::hand_over(gl, 0);
        let small = mesh.vertices.len() / FLOATS <= 65536;
        // SAFETY: GL calls on the current context; the attributes are laid
        // out as `MeshData` has them.
        let shape = unsafe {
            let array = gl.create_vertex_array().map_err(|e| format!("GL vertex array: {e}"))?;
            gl.bind_vertex_array(Some(array));
            let vertices = gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertices));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, crate::gpu::bytes_of(&mesh.vertices), glow::STATIC_DRAW);
            let step = (FLOATS * 4) as i32;
            for (at, size, offset) in [(PLACE, 3, 0), (FACING, 3, 12), (UV, 2, 24)] {
                gl.enable_vertex_attrib_array(at);
                gl.vertex_attrib_pointer_f32(at, size, glow::FLOAT, false, step, offset);
            }
            for at in ROWS..=TINT {
                gl.enable_vertex_attrib_array(at);
                gl.vertex_attrib_divisor(at, 1);
            }
            let indices = gl.create_buffer().map_err(|e| format!("GL buffer: {e}"))?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(indices));
            if small {
                let short: Vec<u16> = mesh.indices.iter().map(|&i| i as u16).collect();
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, crate::gpu::bytes_of(&short), glow::STATIC_DRAW);
            } else {
                let long = crate::gpu::bytes_of(&mesh.indices);
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, long, glow::STATIC_DRAW);
            }
            Shape {
                of: Rc::downgrade(mesh),
                array,
                vertices,
                indices,
                count: mesh.indices.len() as i32,
                kind: if small { glow::UNSIGNED_SHORT } else { glow::UNSIGNED_INT },
            }
        };
        self.shapes.insert(mesh.id, shape);
        Ok(())
    }

    fn keep_picture(&mut self, picture: &Rc<TextureData>, colours: bool) -> Result<(), String> {
        let (repeat, smooth) = (picture.repeat.get(), picture.smooth.get());
        let key = (picture.id, colours);
        if let Some(known) = self.pictures.get(&key) {
            if (known.repeat, known.smooth) != (repeat, smooth) {
                // SAFETY: GL calls on the current context.
                unsafe {
                    self.dev.gl.active_texture(glow::TEXTURE0);
                    self.dev.gl.bind_texture(glow::TEXTURE_2D, Some(known.texture));
                    self.set_sampling(repeat, smooth);
                }
                if let Some(known) = self.pictures.get_mut(&key) {
                    (known.repeat, known.smooth) = (repeat, smooth);
                }
            }
            return Ok(());
        }
        // SAFETY: as above; the pixels are the texture's own size.
        let texture = unsafe {
            self.new_picture(picture.w, picture.h, Some(&picture.pixels), colours, repeat, smooth)
        }?;
        self.pictures.insert(key, Picture { of: Rc::downgrade(picture), texture, repeat, smooth });
        Ok(())
    }

    /// The textures `m` is drawn with, on the chip: its colour's and its
    /// glow's, which way its surface leans, and how rough and metal it is.
    fn pictures_of(&self, m: &MaterialData) -> [Option<glow::Texture>; 4] {
        let kept = |t: &Option<Rc<TextureData>>, colours: bool| {
            t.as_ref().and_then(|t| self.pictures.get(&(t.id, colours))).map(|p| p.texture)
        };
        let base = match &m.live {
            Some(live) => self.live.get(&live.handle).map(|l| l.texture),
            None => kept(&m.texture, true),
        };
        let glows = m.glow != [0.0; 3];
        let glow = kept(&m.glow_texture, true).or(base).filter(|_| glows);
        [base, kept(&m.normal_texture, false), kept(&m.rough_metal_texture, false), glow]
    }

    fn target(&mut self, w: usize, h: usize, samples: i32) -> Result<usize, String> {
        let samples = samples.clamp(1, self.most_samples);
        if let Some(i) = self.targets.iter().position(|t| (t.w, t.h, t.samples) == (w, h, samples)) {
            self.targets[i].used = self.views;
            return Ok(i);
        }
        let gl = &self.dev.gl;
        // SAFETY: GL calls on the current context.
        let target = unsafe {
            let colour = gl.create_renderbuffer().map_err(|e| format!("GL renderbuffer: {e}"))?;
            let depth = gl.create_renderbuffer().map_err(|e| format!("GL renderbuffer: {e}"))?;
            // Asked for none, a chip still smooths with the fewest it has.
            let asked = if samples == 1 { 0 } else { samples };
            for (buffer, format) in [(colour, glow::RGBA8), (depth, glow::DEPTH_COMPONENT24)] {
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
                gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, asked, format, w as i32, h as i32);
            }
            let framebuffer = gl.create_framebuffer().map_err(|e| format!("GL framebuffer: {e}"))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            for (at, buffer) in [(glow::COLOR_ATTACHMENT0, colour), (glow::DEPTH_ATTACHMENT, depth)] {
                gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, at, glow::RENDERBUFFER, Some(buffer));
            }
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            let target = Target { w, h, samples, framebuffer, colour, depth, whole: None, used: self.views };
            if status != glow::FRAMEBUFFER_COMPLETE {
                target.delete(gl);
                return Err(format!("no room for a {w} × {h} view with {samples} samples (0x{status:x})"));
            }
            target
        };
        self.targets.push(target);
        Ok(self.targets.len() - 1)
    }

    /// Room for `layers` maps `side` pixels a side; whatever was there is
    /// kept if it is enough.
    fn maps(dev: &Device, had: &mut Option<Maps>, side: usize, layers: usize) -> Result<(), String> {
        if had.as_ref().is_some_and(|m| m.side >= side && m.layers.len() >= layers) {
            return Ok(());
        }
        let (side, layers) = had.as_ref().map_or((side, layers), |m| (m.side.max(side), m.layers.len().max(layers)));
        let gl = &dev.gl;
        // In steps of a power of two, so that a view growing slowly does
        // not make them again every frame.
        let side = side.next_power_of_two();
        if let Some(old) = had.take() {
            old.delete(gl);
        }
        // SAFETY: GL calls on the current context.
        unsafe {
            let texture = gl.create_texture().map_err(|e| format!("GL texture: {e}"))?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D_ARRAY, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_COMPARE_MODE, glow::COMPARE_REF_TO_TEXTURE),
                (glow::TEXTURE_COMPARE_FUNC, glow::LEQUAL),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D_ARRAY, name, value as i32);
            }
            gl.tex_image_3d(
                glow::TEXTURE_2D_ARRAY,
                0,
                glow::DEPTH_COMPONENT24 as i32,
                side as i32,
                side as i32,
                layers as i32,
                0,
                glow::DEPTH_COMPONENT,
                glow::UNSIGNED_INT,
                glow::PixelUnpackData::Slice(None),
            );
            let mut made = Maps { texture, side, layers: Vec::new(), holds: vec![0; layers] };
            for layer in 0..layers {
                let framebuffer = gl.create_framebuffer().map_err(|e| format!("GL framebuffer: {e}"))?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_layer(
                    glow::FRAMEBUFFER,
                    glow::DEPTH_ATTACHMENT,
                    Some(texture),
                    0,
                    layer as i32,
                );
                gl.draw_buffers(&[glow::NONE]);
                gl.read_buffer(glow::NONE);
                made.layers.push(framebuffer);
            }
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                made.delete(gl);
                return Err(format!("no room for {layers} shadow maps {side} pixels a side (0x{status:x})"));
            }
            *had = Some(made);
        }
        Ok(())
    }

    /// Draw `scene` as `camera` sees it over all of `into`. The scene is
    /// settled, and the canvases it shows are taken.
    pub(crate) fn draw(&mut self, scene: &SceneData, camera: &CameraData, into: &Texture) -> Result<Stats, String> {
        self.views += 1;
        let dev = Rc::clone(&self.dev);
        let _restore = Restore::after(&dev);
        gl_error(&dev.gl);
        let stats = self.pass(scene, camera, into)?;
        self.let_go();
        match gl_error(&dev.gl) {
            Some(e) => Err(format!("OpenGL error 0x{e:x} drawing a scene")),
            None => Ok(stats),
        }
    }

    fn pass(&mut self, scene: &SceneData, camera: &CameraData, into: &Texture) -> Result<Stats, String> {
        let dev = Rc::clone(&self.dev);
        let gl = &dev.gl;
        let mut stats = Stats::default();

        // --- What the camera sees ---------------------------------------
        let (w, h) = (into.w, into.h);
        let (eye, turn) = camera.placed(scene);
        let edges = camera.edges(w, h);
        // A bent view is made from a straight one, wide enough to reach
        // its corners and as sharp as it in the middle.
        let bends = camera.bends();
        let (straight, tw, th) = if bends { straight_of(camera, edges, w, h) } else { (edges, w, h) };
        let look = Mat4::pose(Vec3::ZERO, turn, Vec3::ONE).transposed();
        let projection = camera.projection(straight);
        let from_eye = projection * look;
        let frustum = Frustum::of(&from_eye);
        let ahead = turn.rotate(vec3(0.0, 0.0, -1.0));

        let items = items_of(scene);
        let seen: Vec<&Item> = items
            .iter()
            .filter(|i| i.layers & camera.layers != 0 && i.tint[3] > 0.0)
            .filter(|i| frustum.sees(i.ball.centre - eye, i.ball.radius))
            .collect();

        // --- Everything on the chip ------------------------------------
        for item in &items {
            self.keep_shape(item.mesh)?;
            let m = item.material.borrow();
            for (picture, colours) in [
                (m.texture.as_ref().filter(|_| m.live.is_none()), true),
                (m.glow_texture.as_ref(), true),
                (m.normal_texture.as_ref(), false),
                (m.rough_metal_texture.as_ref(), false),
            ] {
                if let Some(picture) = picture {
                    self.keep_picture(picture, colours)?;
                }
            }
        }

        // --- Lights and their shadows ----------------------------------
        let lights: Vec<Ref<LightData>> = scene.lights.iter().map(|l| l.borrow()).filter(|l| l.lit).collect();
        let casters: Vec<&Item> = items
            .iter()
            .filter(|i| i.casts && !i.material.borrow().mixed())
            .collect();
        let sun = lights.iter().find(|l| l.kind == Kind::Sun);
        let sun_toward = sun.map_or(vec3(0.0, -1.0, 0.0), |l| l.placed(scene).1);
        let mut sun_views: Vec<Map> = Vec::new();
        if let Some(sun) = sun.filter(|l| l.shadow)
            && !seen.is_empty()
            && !casters.is_empty()
        {
            let balls: Vec<Ball> = casters.iter().map(|i| i.ball).collect();
            let (mut near, mut far) = (f32::INFINITY, 0.0f32);
            for item in &seen {
                let away = ahead.dot(item.ball.centre - eye);
                near = near.min(away - item.ball.radius);
                far = far.max(away + item.ball.radius);
            }
            let near = near.clamp(camera.near, camera.far);
            let far = far.clamp(near, camera.far);
            sun_views = shadow::sun_maps(
                camera,
                (eye, turn),
                straight,
                sun_toward,
                sun.softness,
                sun.detail,
                ball_round(&seen),
                (near, far),
                &balls,
            );
        }
        let mut near_lights: Vec<(&Ref<LightData>, Vec3, Vec3, f32)> = lights
            .iter()
            .filter_map(|l| {
                let range = match l.kind {
                    Kind::Sun => return None,
                    Kind::Point { range } | Kind::Spot { range, .. } => range,
                };
                let (at, toward) = l.placed(scene);
                frustum.sees(at - eye, range).then_some((l, at, toward, range))
            })
            .collect();
        // Too many to have them all: the ones that light the most here.
        let bright = |(l, at, _, _): &(&Ref<LightData>, Vec3, Vec3, f32)| {
            let c = l.colour;
            l.strength * (c[0] + c[1] + c[2]) / (*at - eye).dot(*at - eye).max(0.01)
        };
        if near_lights.len() > MOST_LIGHTS {
            near_lights.sort_by(|a, b| bright(b).total_cmp(&bright(a)));
            near_lights.truncate(MOST_LIGHTS);
        }
        let mut spot_views: Vec<Map> = Vec::new();
        let mut view = View {
            clip: (flipped() * from_eye).0,
            forward: [ahead.x, ahead.y, ahead.z, f32::from(u8::from(camera.flat()))],
            settings: [
                scene.exposure,
                f32::from(u8::from(scene.eased)),
                near_lights.len() as f32,
                sun_views.len() as f32,
            ],
            sky: four(scene.sky, 0.0),
            ground: four(scene.ground, 0.0),
            sun_toward: four((-sun_toward).array(), 0.0),
            sun_light: sun.map_or([0.0; 4], |l| four(l.colour.map(|c| c * l.strength), 1.0)),
            sun_clip: [[0.0; 16]; MOST_SUN_MAPS],
            sun_plane: [[0.0; 16]; MOST_SUN_MAPS],
            sun_size: [[0.0; 4]; MOST_SUN_MAPS],
            light_at: [[0.0; 4]; MOST_LIGHTS],
            light_colour: [[0.0; 4]; MOST_LIGHTS],
            light_toward: [[0.0; 4]; MOST_LIGHTS],
            light_cone: [[0.0; 4]; MOST_LIGHTS],
            spot_clip: [[0.0; 16]; MOST_SPOT_SHADOWS],
            spot_plane: [[0.0; 16]; MOST_SPOT_SHADOWS],
            spot_size: [[0.0; 4]; MOST_SPOT_SHADOWS],
        };
        for (i, (l, at, toward, range)) in near_lights.iter().enumerate() {
            view.light_at[i] = four((*at - eye).array(), *range);
            view.light_colour[i] = four(l.colour.map(|c| c * l.strength), -1.0);
            // A point shines every way: gone at a cosine no angle has.
            view.light_toward[i] = four(toward.array(), -3.0);
            view.light_cone[i] = [1.0, 0.0, 0.0, 0.0];
            if let Kind::Spot { inner, outer, .. } = l.kind {
                view.light_toward[i][3] = outer;
                view.light_cone[i][0] = 1.0 / (inner - outer).max(1e-4);
                if l.shadow && spot_views.len() < MOST_SPOT_SHADOWS && !casters.is_empty() {
                    view.light_colour[i][3] = spot_views.len() as f32;
                    spot_views.push(shadow::spot_map(*at, *toward, outer, *range, l.softness, l.detail));
                }
            }
        }
        for (had, views) in [(&mut self.sun_maps, &sun_views), (&mut self.spot_maps, &spot_views)] {
            if let Some(side) = views.iter().map(|m| m.side).max() {
                Drawer::maps(&dev, had, side, views.len())?;
            }
        }
        let place = |maps: &Option<Maps>, views: &[Map], clips: &mut [[f32; 16]], planes: &mut [[f32; 16]], sizes: &mut [[f32; 4]]| {
            let Some(maps) = maps else { return };
            for (i, map) in views.iter().enumerate() {
                let look = map.look(eye, maps.side);
                clips[i] = look.0;
                planes[i] = look.inverse().unwrap_or(Mat4::IDENTITY).transposed().0;
                sizes[i] = [
                    1.0 / maps.side as f32,
                    map.side as f32 / maps.side as f32,
                    map.slack,
                    map.steepest,
                ];
            }
        };
        place(&self.sun_maps, &sun_views, &mut view.sun_clip, &mut view.sun_plane, &mut view.sun_size);
        place(&self.spot_maps, &spot_views, &mut view.spot_clip, &mut view.spot_plane, &mut view.spot_size);

        // --- What is drawn, in which order ------------------------------
        let mut copies = std::mem::take(&mut self.scratch);
        copies.clear();
        let (mut solid, mut mixed): (Vec<&Item>, Vec<&Item>) =
            seen.iter().copied().partition(|i| !i.material.borrow().mixed());
        solid.sort_by_key(|i| {
            let m = i.material.borrow();
            (self.key(&m, false, false), Rc::as_ptr(i.material) as usize, i.mesh.id, mirrored(&i.world))
        });
        let away = |i: &Item| ahead.dot(i.ball.centre - eye);
        mixed.sort_by(|a, b| away(b).total_cmp(&away(a)));
        let solid = runs_of(&solid, eye, &mut copies);
        let mixed = runs_of(&mixed, eye, &mut copies);

        // Maps that would come out as they are already are left.
        let material_changes = super::material::changes();
        let mut to_cast: Vec<(bool, usize, Map, Vec<Run>)> = Vec::new();
        for (of_sun, maps, views) in
            [(true, &mut self.sun_maps, &sun_views), (false, &mut self.spot_maps, &spot_views)]
        {
            let Some(maps) = maps else { continue };
            for (i, map) in views.iter().enumerate() {
                let sides = Frustum::of(&map.clip);
                let mut under: Vec<&Item> =
                    casters.iter().copied().filter(|c| sides.sees(c.ball.centre, c.ball.radius)).collect();
                // What moved elsewhere leaves a map as it was.
                let mut hasher = DefaultHasher::new();
                (scene.id, material_changes, bits(&map.clip), map.side).hash(&mut hasher);
                for c in &under {
                    (c.mesh.id, Rc::as_ptr(c.material) as usize, bits(&c.world)).hash(&mut hasher);
                }
                let holds = hasher.finish() | 1;
                if std::mem::replace(&mut maps.holds[i], holds) == holds {
                    continue;
                }
                under.sort_by_key(|c| {
                    let m = c.material.borrow();
                    let holes = matches!(m.through, Through::Holes(_));
                    (if holes { Rc::as_ptr(c.material) as usize } else { 0 }, c.mesh.id)
                });
                to_cast.push((of_sun, i, *map, shadow_runs(&under, &mut copies)));
            }
        }

        // SAFETY: GL calls on the current context, on objects made on it;
        // every run is inside the buffer of copies sent here.
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.copies));
            crate::gpu::stream(gl, glow::ARRAY_BUFFER, crate::gpu::bytes_of(&copies));
            gl.bind_buffer(glow::UNIFORM_BUFFER, Some(self.view));
            crate::gpu::stream(gl, glow::UNIFORM_BUFFER, crate::gpu::bytes_of(std::slice::from_ref(&view)));
            gl.bind_buffer_base(glow::UNIFORM_BUFFER, 0, Some(self.view));
            gl.enable(glow::DEPTH_TEST);
            gl.depth_mask(true);
            gl.depth_func(glow::LEQUAL);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
        }
        self.scratch = copies;

        // --- Shadows -----------------------------------------------------
        // Both sides of everything: a surface is let off its own shadow by
        // its slope, not by leaving out what faces the light.
        // SAFETY: as above.
        unsafe { gl.disable(glow::CULL_FACE) };
        for (of_sun, layer, map, runs) in &to_cast {
            let maps = if *of_sun { &self.sun_maps } else { &self.spot_maps };
            let Some(framebuffer) = maps.as_ref().map(|m| m.layers[*layer]) else { continue };
            // SAFETY: as above.
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.viewport(0, 0, map.side as i32, map.side as i32);
                gl.clear_depth_f32(1.0);
                gl.clear(glow::DEPTH_BUFFER_BIT);
            }
            self.cast(runs, map, &mut stats)?;
            stats.shadows += 1;
        }

        // --- The view -----------------------------------------------------
        let index = self.target(tw, th, camera.samples)?;
        // SAFETY: as above.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.targets[index].framebuffer));
            gl.viewport(0, 0, tw as i32, th as i32);
            let [r, g, b, a] = scene.background;
            let [r, g, b, a] = swapped([r * a, g * a, b * a, a]);
            gl.clear_color(r, g, b, a);
            gl.clear_depth_f32(1.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
            for (unit, maps, views) in [(4, &self.sun_maps, &sun_views), (5, &self.spot_maps, &spot_views)] {
                if let Some(maps) = maps.as_ref().filter(|_| !views.is_empty()) {
                    gl.active_texture(glow::TEXTURE0 + unit);
                    gl.bind_texture(glow::TEXTURE_2D_ARRAY, Some(maps.texture));
                }
            }
        }
        let shadowed = (!sun_views.is_empty(), !spot_views.is_empty());
        self.surfaces(&solid, shadowed, &mut stats)?;
        if !mixed.is_empty() {
            // SAFETY: as above.
            unsafe {
                gl.depth_mask(false);
                gl.enable(glow::BLEND);
                gl.blend_equation(glow::FUNC_ADD);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
            self.surfaces(&mixed, shadowed, &mut stats)?;
            // SAFETY: as above.
            unsafe {
                gl.disable(glow::BLEND);
                gl.depth_mask(true);
            }
        }

        // --- Into the canvas ----------------------------------------------
        let clear = scene.background[3] < 1.0;
        let direct = !bends && !clear && self.by_pass != Some(true);
        if direct {
            self.resolve(index, into.framebuffer());
            if self.by_pass.is_none() {
                self.by_pass = Some(gl_error(gl).is_some());
            }
        }
        if !direct || self.by_pass == Some(true) {
            if self.targets[index].whole.is_none() {
                self.targets[index].whole = Some(Texture::new(&dev, tw, th)?);
            }
            let whole = self.targets[index].whole.as_ref().map(|t| (t.framebuffer(), t.texture));
            if let Some((framebuffer, texture)) = whole {
                self.resolve(index, framebuffer);
                self.through_lens(texture, camera, edges, straight, clear, into)?;
            }
        }
        // SAFETY: as above.
        unsafe {
            if dev.es() {
                // Not needed again: a chip that draws in tiles need not
                // write them out.
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.targets[index].framebuffer));
                gl.invalidate_framebuffer(
                    glow::READ_FRAMEBUFFER,
                    &[glow::COLOR_ATTACHMENT0, glow::DEPTH_ATTACHMENT],
                );
            }
        }
        Ok(stats)
    }

    /// Which shader `m` takes.
    fn key(&self, m: &MaterialData, sun_shadow: bool, spot_shadow: bool) -> Key {
        let [base, normal, rough_metal, glow] = self.pictures_of(m).map(|p| p.is_some());
        let lit = !m.unlit;
        Key {
            base,
            normal: normal && lit,
            rough_metal: rough_metal && lit,
            glow,
            unlit: m.unlit,
            holes: matches!(m.through, Through::Holes(_)),
            sun_shadow: sun_shadow && lit,
            spot_shadow: spot_shadow && lit,
        }
    }

    /// The copies of a run, for the mesh bound.
    ///
    /// # Safety
    ///
    /// The device's context is current, and the run's copies are in
    /// `self.copies`.
    unsafe fn draw_run(&self, run: &Run, stats: &mut Stats) {
        let Some(shape) = self.shapes.get(&run.item.mesh.id) else { return };
        let gl = &self.dev.gl;
        // SAFETY: the caller's.
        unsafe {
            gl.bind_vertex_array(Some(shape.array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.copies));
            for i in 0..4u32 {
                let offset = (run.first * COPY + i as usize * 4) * 4;
                gl.vertex_attrib_pointer_f32(ROWS + i, 4, glow::FLOAT, false, (COPY * 4) as i32, offset as i32);
            }
            gl.draw_elements_instanced(glow::TRIANGLES, shape.count, shape.kind, 0, run.count as i32);
        }
        stats.copies += run.count;
        stats.draws += 1;
        stats.triangles += run.count * shape.count as usize / 3;
    }

    fn cast(&mut self, runs: &[Run], map: &Map, stats: &mut Stats) -> Result<(), String> {
        let dev = Rc::clone(&self.dev);
        let gl = &dev.gl;
        for run in runs {
            let m = run.item.material.borrow();
            let [base, ..] = self.pictures_of(&m);
            let holes = match m.through {
                Through::Holes(under) => Some(under),
                _ => None,
            };
            let key = (holes.is_some(), holes.is_some() && base.is_some());
            if !self.shadow_programs.contains_key(&key) {
                let made = Program::shadow(gl, dev.es(), key.0, key.1)?;
                self.shadow_programs.insert(key, made);
            }
            let program = &self.shadow_programs[&key];
            let mut unseen = Stats::default();
            // SAFETY: GL calls on the current context.
            unsafe {
                gl.use_program(Some(program.program));
                gl.uniform_matrix_4_f32_slice(program.at("lightClip"), false, &map.clip.0);
                if let Some(under) = holes {
                    gl.uniform_2_f32(program.at("uvScale"), m.uv_scale.0, m.uv_scale.1);
                    gl.uniform_4_f32_slice(program.at("colour"), &m.colour);
                    gl.uniform_4_f32(program.at("surface"), 0.0, 0.0, 0.0, under);
                    gl.active_texture(glow::TEXTURE0);
                    gl.bind_texture(glow::TEXTURE_2D, base);
                }
                self.draw_run(run, &mut unseen);
            }
            stats.draws += unseen.draws;
            stats.triangles += unseen.triangles;
        }
        Ok(())
    }

    fn surfaces(&mut self, runs: &[Run], shadowed: (bool, bool), stats: &mut Stats) -> Result<(), String> {
        let dev = Rc::clone(&self.dev);
        let gl = &dev.gl;
        let mut last: Option<(*const std::cell::RefCell<MaterialData>, bool)> = None;
        for run in runs {
            let of = Rc::as_ptr(run.item.material);
            if last != Some((of, run.mirrored)) {
                last = Some((of, run.mirrored));
                let m = run.item.material.borrow();
                let key = self.key(&m, shadowed.0, shadowed.1);
                if !self.programs.contains_key(&key) {
                    let made = Program::surface(gl, dev.es(), key)?;
                    self.programs.insert(key, made);
                }
                let program = &self.programs[&key];
                let under = match m.through {
                    Through::Solid => -1.0,
                    Through::Holes(under) => under,
                    Through::Mixed => 0.0,
                };
                // SAFETY: GL calls on the current context.
                unsafe {
                    gl.use_program(Some(program.program));
                    gl.uniform_2_f32(program.at("uvScale"), m.uv_scale.0, m.uv_scale.1);
                    gl.uniform_4_f32_slice(program.at("colour"), &m.colour);
                    gl.uniform_4_f32(program.at("glow"), m.glow[0], m.glow[1], m.glow[2], 0.0);
                    gl.uniform_4_f32(program.at("surface"), m.roughness, m.metalness, m.occlusion, under);
                    gl.uniform_1_f32(program.at("normalStrength"), m.normal_strength);
                    for (unit, picture) in self.pictures_of(&m).into_iter().enumerate() {
                        if let Some(picture) = picture {
                            gl.active_texture(glow::TEXTURE0 + unit as u32);
                            gl.bind_texture(glow::TEXTURE_2D, Some(picture));
                        }
                    }
                    if m.two_sided {
                        gl.disable(glow::CULL_FACE);
                    } else {
                        gl.enable(glow::CULL_FACE);
                        gl.cull_face(glow::BACK);
                    }
                    // The picture is drawn upside down, its top row first,
                    // which turns every triangle round.
                    gl.front_face(if run.mirrored { glow::CCW } else { glow::CW });
                }
            }
            // SAFETY: as above.
            unsafe { self.draw_run(run, stats) };
        }
        Ok(())
    }

    /// The view drawn, its samples mixed, into a framebuffer its size.
    fn resolve(&self, index: usize, into: glow::Framebuffer) {
        let t = &self.targets[index];
        let (w, h) = (t.w as i32, t.h as i32);
        let gl = &self.dev.gl;
        // SAFETY: GL calls on the current context.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(t.framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(into));
            gl.blit_framebuffer(0, 0, w, h, 0, 0, w, h, glow::COLOR_BUFFER_BIT, glow::NEAREST);
        }
    }

    fn through_lens(
        &mut self,
        from: glow::Texture,
        camera: &CameraData,
        edges: super::camera::Edges,
        straight: super::camera::Edges,
        clear: bool,
        into: &Texture,
    ) -> Result<(), String> {
        let dev = Rc::clone(&self.dev);
        let gl = &dev.gl;
        if !self.lens_programs.contains_key(&clear) {
            self.lens_programs.insert(clear, Program::lens(gl, dev.es(), clear)?);
        }
        let program = &self.lens_programs[&clear];
        let spans = |e: super::camera::Edges| [e.left, e.top, e.right - e.left, e.bottom - e.top];
        let bend = if camera.bends() { camera.bend } else { (0.0, 0.0) };
        // SAFETY: GL calls on the current context.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(into.framebuffer()));
            gl.viewport(0, 0, into.w as i32, into.h as i32);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::BLEND);
            gl.use_program(Some(program.program));
            gl.uniform_4_f32_slice(program.at("spans"), &spans(edges));
            gl.uniform_4_f32_slice(program.at("straight"), &spans(straight));
            gl.uniform_2_f32(program.at("bend"), bend.0, bend.1);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(from));
            gl.bind_vertex_array(Some(self.bare));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
        Ok(())
    }

    /// Let go of whatever nothing uses any more.
    fn let_go(&mut self) {
        let gl = &self.dev.gl;
        let now = self.views;
        self.shapes.retain(|_, s| {
            let kept = s.of.strong_count() > 0;
            if !kept {
                s.delete(gl);
            }
            kept
        });
        self.pictures.retain(|_, p| {
            let kept = p.of.strong_count() > 0;
            if !kept {
                // SAFETY: made on this context, current.
                unsafe { gl.delete_texture(p.texture) };
            }
            kept
        });
        self.live.retain(|_, l| {
            let kept = now.saturating_sub(l.used) < IDLE;
            if !kept {
                l.delete(gl);
            }
            kept
        });
        self.targets.retain(|t| {
            let kept = now.saturating_sub(t.used) < IDLE;
            if !kept {
                t.delete(gl);
            }
            kept
        });
    }
}

impl Shape {
    fn delete(&self, gl: &glow::Context) {
        // SAFETY: made on this context, current.
        unsafe {
            gl.delete_vertex_array(self.array);
            gl.delete_buffer(self.vertices);
            gl.delete_buffer(self.indices);
        }
    }
}

impl LivePicture {
    fn delete(&self, gl: &glow::Context) {
        // SAFETY: as above.
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_texture(self.texture);
        }
    }
}

impl Target {
    fn delete(&self, gl: &glow::Context) {
        // SAFETY: as above.
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_renderbuffer(self.colour);
            gl.delete_renderbuffer(self.depth);
        }
    }
}

impl Maps {
    fn delete(&self, gl: &glow::Context) {
        // SAFETY: as above.
        unsafe {
            for framebuffer in &self.layers {
                gl.delete_framebuffer(*framebuffer);
            }
            gl.delete_texture(self.texture);
        }
    }
}

impl Drop for Drawer {
    fn drop(&mut self) {
        // A device of its own may not be the one in use.
        self.dev.make_current();
        crate::gpu::batch::flush(&self.dev);
        let gl = &self.dev.gl;
        self.shapes.values().for_each(|s| s.delete(gl));
        self.live.values().for_each(|l| l.delete(gl));
        self.targets.iter().for_each(|t| t.delete(gl));
        self.sun_maps.iter().chain(&self.spot_maps).for_each(|m| m.delete(gl));
        let programs = self
            .programs
            .values()
            .chain(self.shadow_programs.values())
            .chain(&self.copy_program)
            .chain(self.lens_programs.values());
        // SAFETY: made on this context, current.
        unsafe {
            for p in self.pictures.values() {
                gl.delete_texture(p.texture);
            }
            for program in programs {
                gl.delete_program(program.program);
            }
            gl.delete_buffer(self.view);
            gl.delete_buffer(self.copies);
            gl.delete_vertex_array(self.bare);
        }
    }
}

/// Everything in `scene` with something to draw, in its place.
fn items_of(scene: &SceneData) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    for node in scene.nodes().filter(|n| n.shown && !n.parts.is_empty()) {
        let mut put = |world: Mat4| {
            let scale = world.largest_scale();
            for part in &node.parts {
                let ball = Ball { centre: world.point(part.mesh.centre), radius: part.mesh.radius * scale };
                if ball.centre.is_finite() && ball.radius.is_finite() {
                    items.push(Item {
                        mesh: &part.mesh,
                        material: &part.material,
                        world,
                        tint: node.tint,
                        ball,
                        casts: node.casts,
                        layers: node.seen_on,
                    });
                }
            }
        };
        match &node.copies {
            None => put(node.world),
            Some(copies) => copies.iter().for_each(|pose| put(node.world * pose.matrix())),
        }
    }
    items
}

/// A ball round all of `items`.
fn ball_round(items: &[&Item]) -> Ball {
    let (mut least, mut most) = (Vec3::ONE * f32::INFINITY, Vec3::ONE * f32::NEG_INFINITY);
    for item in items {
        let r = Vec3::ONE * item.ball.radius;
        (least, most) = (least.min(item.ball.centre - r), most.max(item.ball.centre + r));
    }
    Ball { centre: (least + most) * 0.5, radius: (most - least).length() * 0.5 }
}

fn mirrored(world: &Mat4) -> bool {
    world.column(0).dot(world.column(1).cross(world.column(2))) < 0.0
}

/// `items`, in their order, as runs of the same mesh in the same material,
/// and their copies, placed from `eye`, put at the end of `copies`.
fn runs_of<'a>(items: &[&'a Item<'a>], eye: Vec3, copies: &mut Vec<f32>) -> Vec<Run<'a>> {
    gather(items, eye, copies, |a, b| Rc::ptr_eq(a.material, b.material) && mirrored(&a.world) == mirrored(&b.world))
}

/// The same for a shadow, in which materials matter only for their holes.
fn shadow_runs<'a>(items: &[&'a Item<'a>], copies: &mut Vec<f32>) -> Vec<Run<'a>> {
    let holes = |i: &Item| matches!(i.material.borrow().through, Through::Holes(_));
    gather(items, Vec3::ZERO, copies, |a, b| Rc::ptr_eq(a.material, b.material) || (!holes(a) && !holes(b)))
}

fn gather<'a>(
    items: &[&'a Item<'a>],
    eye: Vec3,
    copies: &mut Vec<f32>,
    alike: impl Fn(&Item, &Item) -> bool,
) -> Vec<Run<'a>> {
    let mut runs: Vec<Run> = Vec::new();
    for &item in items {
        let first = copies.len() / COPY;
        for (row, off) in [eye.x, eye.y, eye.z].into_iter().enumerate() {
            let [x, y, z, w] = item.world.row(row);
            copies.extend_from_slice(&[x, y, z, w - off]);
        }
        copies.extend_from_slice(&item.tint);
        match runs.last_mut() {
            Some(run) if Rc::ptr_eq(run.item.mesh, item.mesh) && alike(run.item, item) => run.count += 1,
            _ => runs.push(Run { item, mirrored: mirrored(&item.world), first, count: 1 }),
        }
    }
    runs
}

/// The straight view a bent one, `w` × `h` over `e`, is made from: what it
/// spans, and its size in pixels.
fn straight_of(camera: &CameraData, e: super::camera::Edges, w: usize, h: usize) -> (super::camera::Edges, usize, usize) {
    let mut out = super::camera::Edges { left: 0.0, right: 0.0, bottom: 0.0, top: 0.0 };
    for i in 0..=16 {
        let t = i as f32 / 16.0;
        let (x, y) = (e.left + (e.right - e.left) * t, e.bottom + (e.top - e.bottom) * t);
        for (x, y) in [(x, e.bottom), (x, e.top), (e.left, y), (e.right, y)] {
            // No wider than a flat picture can sensibly be.
            let (x, y) = camera.straight(x, y);
            let (x, y) = (x.clamp(-6.0, 6.0), y.clamp(-6.0, 6.0));
            out.left = out.left.min(x);
            out.right = out.right.max(x);
            out.bottom = out.bottom.min(y);
            out.top = out.top.max(y);
        }
    }
    let grown = |now: f32, was: f32, pixels: usize| {
        let ratio = (now / was).clamp(1.0, 2.5);
        ((pixels as f32 * ratio).ceil() as usize).min(8192)
    };
    let (tw, th) = (grown(out.right - out.left, e.right - e.left, w), grown(out.top - out.bottom, e.top - e.bottom, h));
    (out, tw, th)
}

/// Upside down: a texture's first row is the top of the picture in it.
fn flipped() -> Mat4 {
    Mat4::pose(Vec3::ZERO, super::math::Quat::IDENTITY, vec3(1.0, -1.0, 1.0))
}

fn four(v: [f32; 3], w: f32) -> [f32; 4] {
    [v[0], v[1], v[2], w]
}

// The shaders' `View` has no gaps, and neither has this one.
const _: () = assert!(size_of::<View>() == offset_of!(View, spot_size) + 16 * MOST_SPOT_SHADOWS);
