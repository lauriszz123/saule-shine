//! 3D: a [`Scene`] of nodes with meshes, materials and lights, drawn as a
//! [`Camera`] sees it into an ordinary `Canvas`.
//!
//! Metres, right-handed, +Y up; a camera looks down its own -Z; turns are
//! quaternions (x, y, z, w). Colours are packed `0xAARRGGBB`, as elsewhere
//! in Shine; the light in between is worked out in linear numbers.
//!
//! Nothing here touches the graphics chip but [`draw`], which is made the
//! first time a scene is drawn (`render::scene`): a program with no scenes
//! pays nothing for them, and scenes, meshes and materials can be made
//! before there is a window.

pub(crate) mod camera;
pub(crate) mod draw;
pub(crate) mod graph;
pub(crate) mod light;
pub(crate) mod material;
pub(crate) mod math;
pub(crate) mod mesh;
mod model;
mod shaders;
mod shadow;

#[cfg(all(test, target_os = "linux"))]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use saule_sdk::prelude::*;

use crate::objects::{Canvas, Image};
use crate::state::{self, Engine};
use camera::{CameraData, Lens};
use draw::Stats;
use graph::{NodeData, NodeId, Part, Pose, SceneData, SceneRef};
use light::{Kind, LightData, LightRef};
use material::{Live, MaterialData, MaterialRef, TextureData, Through};
use math::{Mat4, Quat, Vec3, light_of, looking, vec3};
use mesh::MeshData;

/// Numbers a pose in a table: x, y, z, then the turn's x, y, z, w.
const POSE: usize = 7;

/// Numbers of a call as a place, an error naming `func` for ones that are
/// none.
fn place(x: f64, y: f64, z: f64, func: &str) -> Result<Vec3, String> {
    let v = vec3(x as f32, y as f32, z as f32);
    if v.is_finite() { Ok(v) } else { Err(format!("{func}: every number must be finite")) }
}

fn positive(v: f64, what: &str, func: &str) -> Result<f32, String> {
    if v.is_finite() && v > 0.0 { Ok(v as f32) } else { Err(format!("{func}: {what} must be above 0")) }
}

/// How many pieces a round shape's turn is in.
fn pieces(segments: Option<i64>, func: &str) -> Result<u32, String> {
    match segments {
        None => Ok(32),
        Some(n @ 3..=512) => Ok(n as u32),
        Some(n) => Err(format!("{func}: segments must be 3 to 512, not {n}")),
    }
}

fn pose_of(v: &[f64]) -> Pose {
    let [x, y, z, a, b, c, d] = std::array::from_fn(|i| v[i] as f32);
    Pose { at: vec3(x, y, z), turn: Quat::new(a, b, c, d), scale: Vec3::ONE }
}

fn part(v: f64) -> f32 {
    if v.is_finite() { v as f32 } else { 0.0 }
}

// ---------------------------------------------------------------------------
// Mesh
// ---------------------------------------------------------------------------

/// A 3D shape: its corners and triangles. One mesh can be on any number of
/// nodes, in any material.
#[saule_class]
pub struct Mesh {
    data: Rc<MeshData>,
}

impl Mesh {
    fn of(data: MeshData) -> Mesh {
        Mesh { data: Rc::new(data) }
    }
}

#[saule_methods]
impl Mesh {
    /// `Mesh.box(w, h, d)`: a box `w` along X, `h` along Y and `d` along Z,
    /// its middle at the origin.
    #[saule(name = "box")]
    pub fn cuboid(w: f64, h: f64, d: f64) -> Result<Mesh, String> {
        let [w, h, d] = [positive(w, "w", "Mesh.box")?, positive(h, "h", "Mesh.box")?, positive(d, "d", "Mesh.box")?];
        Ok(Mesh::of(MeshData::cuboid(w, h, d)))
    }

    /// `Mesh.roundBox(w, h, d, radius[, segments])`: a box with its edges
    /// and corners rounded to `radius`, each quarter turn in `segments`
    /// pieces (6).
    pub fn round_box(w: f64, h: f64, d: f64, radius: f64, segments: Option<i64>) -> Result<Mesh, String> {
        const F: &str = "Mesh.roundBox";
        let steps = segments.unwrap_or(6).clamp(1, 64) as u32;
        let radius = if radius.is_finite() { radius.max(0.0) as f32 } else { 0.0 };
        let [w, h, d] = [positive(w, "w", F)?, positive(h, "h", F)?, positive(d, "d", F)?];
        Ok(Mesh::of(MeshData::round_cuboid(w, h, d, radius, steps)))
    }

    /// `Mesh.sphere(r[, segments])`: a ball, `segments` pieces round (32).
    pub fn sphere(r: f64, segments: Option<i64>) -> Result<Mesh, String> {
        const F: &str = "Mesh.sphere";
        Ok(Mesh::of(MeshData::sphere(positive(r, "r", F)?, pieces(segments, F)?)))
    }

    /// `Mesh.cylinder(r, h[, segments, top])`: standing on Y, its middle at
    /// the origin. `top` is its radius up there, if another: 0 for a cone.
    pub fn cylinder(r: f64, h: f64, segments: Option<i64>, top: Option<f64>) -> Result<Mesh, String> {
        const F: &str = "Mesh.cylinder";
        let r = positive(r, "r", F)?;
        let top = match top {
            None => r,
            Some(t) if t.is_finite() && t >= 0.0 => t as f32,
            Some(_) => return Err(format!("{F}: top must be 0 or more")),
        };
        Ok(Mesh::of(MeshData::cylinder(r, top, positive(h, "h", F)?, pieces(segments, F)?)))
    }

    /// `Mesh.capsule(r, h[, segments])`: a cylinder `h` long between two
    /// half balls, standing on Y: `h + 2r` from end to end.
    pub fn capsule(r: f64, h: f64, segments: Option<i64>) -> Result<Mesh, String> {
        const F: &str = "Mesh.capsule";
        Ok(Mesh::of(MeshData::capsule(positive(r, "r", F)?, positive(h, "h", F)?, pieces(segments, F)?)))
    }

    /// `Mesh.plane(w, d)`: a flat rectangle facing up, `w` along X and `d`
    /// along Z. Seen from above only, unless its material is two-sided.
    pub fn plane(w: f64, d: f64) -> Result<Mesh, String> {
        Ok(Mesh::of(MeshData::plane(positive(w, "w", "Mesh.plane")?, positive(d, "d", "Mesh.plane")?)))
    }

    /// `Mesh.fromTables(positions[, normals, uvs, indices])`: three numbers
    /// a corner, three for the way it faces (worked out if there are none),
    /// two for where on a texture it is (0, 0 the top left), and three
    /// corners a triangle, counted from 0, anticlockwise from outside (each
    /// three corners one, if there are none).
    pub fn from_tables(
        positions: Vec<f64>,
        normals: Option<Vec<f64>>,
        uvs: Option<Vec<f64>>,
        indices: Option<Vec<i64>>,
    ) -> Result<Mesh, String> {
        let floats = |v: Vec<f64>| v.into_iter().map(|v| v as f32).collect::<Vec<f32>>();
        let indices = indices
            .unwrap_or_default()
            .into_iter()
            .map(|i| u32::try_from(i).map_err(|_| format!("Mesh.fromTables: {i} is no index")))
            .collect::<Result<Vec<_>, _>>()?;
        MeshData::from_lists(
            &floats(positions),
            &floats(normals.unwrap_or_default()),
            &floats(uvs.unwrap_or_default()),
            &indices,
        )
        .map(Mesh::of)
        .map_err(|e| format!("Mesh.fromTables: {e}"))
    }

    /// How many triangles it has.
    pub fn get_triangle_count(&self) -> i64 {
        self.data.triangles() as i64
    }

    /// The box it fits in: least x, y, z, then most x, y, z.
    pub fn get_bounds(&self) -> (f64, f64, f64, f64, f64, f64) {
        let (a, b) = (self.data.least, self.data.most);
        (a.x.into(), a.y.into(), a.z.into(), b.x.into(), b.y.into(), b.z.into())
    }
}

// ---------------------------------------------------------------------------
// Texture3D
// ---------------------------------------------------------------------------

/// A picture for materials, repeated past its edges and kept smooth far
/// away.
#[saule_class]
pub struct Texture3D {
    data: Rc<TextureData>,
}

#[saule_methods]
impl Texture3D {
    /// `Texture3D.load(path)`: from a PNG or JPEG file.
    pub fn load(path: &str) -> Result<Texture3D, String> {
        let surface = crate::image::load(path)?;
        Ok(Texture3D { data: Rc::new(TextureData::of(&surface)) })
    }

    /// `Texture3D.fromBytes(bytes, w, h, format)`: from pixels, the top row
    /// first: `"gray"`, `"rgb"` or `"rgba"`, one, three or four bytes each.
    pub fn from_bytes(bytes: SBytes, w: i64, h: i64, format: &str) -> Result<Texture3D, String> {
        let surface = crate::render::surface_from_bytes(bytes.as_slice(), w, h, format, "Texture3D.fromBytes")?;
        Ok(Texture3D { data: Rc::new(TextureData::of(&surface)) })
    }

    /// `texture.setRepeat(on)`: whether it is repeated past its edges (it
    /// is), or goes on in the colour there.
    pub fn set_repeat(&self, on: bool) {
        self.data.repeat.set(on);
    }

    /// `texture.setSmooth(on)`: whether its pixels are mixed close up (they
    /// are), or seen as squares.
    pub fn set_smooth(&self, on: bool) {
        self.data.smooth.set(on);
    }

    /// `local w, h = texture.getDimensions()`, in pixels.
    pub fn get_dimensions(&self) -> (i64, i64) {
        (self.data.w as i64, self.data.h as i64)
    }
}

// ---------------------------------------------------------------------------
// Material3D
// ---------------------------------------------------------------------------

/// What a surface is made of. One material can be on any number of nodes; a
/// change to it shows on all of them.
#[saule_class]
pub struct Material3D {
    data: MaterialRef,
}

impl Material3D {
    fn change(&self, f: impl FnOnce(&mut MaterialData)) {
        f(&mut self.data.borrow_mut());
        MaterialData::changed();
    }

    fn set_live(&self, live: Option<Live>) {
        self.change(|m| m.live = live);
    }
}

/// A texture handed over, as a material keeps it.
fn kept(texture: Option<&Texture3D>) -> Option<Rc<TextureData>> {
    texture.map(|t| Rc::clone(&t.data))
}

#[saule_methods]
impl Material3D {
    /// `Material3D([argb, roughness, metalness])`: a colour (white), from
    /// polished (0) to matt (1; 0.6 if left out), and from anything else (0)
    /// to metal (1).
    pub fn new(argb: Option<i64>, roughness: Option<f64>, metalness: Option<f64>) -> Self {
        let mut data = MaterialData::default();
        if let Some(argb) = argb {
            data.colour = light_of(argb);
            if data.colour[3] < 1.0 {
                data.through = Through::Mixed;
            }
        }
        if let Some(r) = roughness {
            data.roughness = part(r).clamp(0.0, 1.0);
        }
        if let Some(m) = metalness {
            data.metalness = part(m).clamp(0.0, 1.0);
        }
        Material3D { data: Rc::new(RefCell::new(data)) }
    }

    /// `Material3D.unlit([argb])`: a colour or picture shown as it is, no
    /// light or shadow on it.
    pub fn unlit(argb: Option<i64>) -> Material3D {
        let material = Material3D::new(argb, None, None);
        material.data.borrow_mut().unlit = true;
        material
    }

    /// `material.setColor(argb)`: a texture is multiplied by it. With an
    /// alpha under `0xFF`, what is behind shows through.
    pub fn set_color(&self, argb: i64) {
        self.change(|m| {
            m.colour = light_of(argb);
            if m.colour[3] < 1.0 && m.through == Through::Solid {
                m.through = Through::Mixed;
            }
        });
    }

    /// `material.setRoughness(v)`: 0 polished, 1 matt.
    pub fn set_roughness(&self, v: f64) {
        self.change(|m| m.roughness = part(v).clamp(0.0, 1.0));
    }

    /// `material.setMetalness(v)`: 0 for anything but metal, 1 for metal.
    pub fn set_metalness(&self, v: f64) {
        self.change(|m| m.metalness = part(v).clamp(0.0, 1.0));
    }

    /// `material.setTexture([texture])`: its colour, a picture; none for
    /// one colour again.
    pub fn set_texture(&self, texture: Option<&Texture3D>) {
        let texture = kept(texture);
        self.change(|m| {
            m.texture = texture;
            m.live = None;
        });
    }

    /// `material.setCanvas([canvas])`: its colour, whatever `canvas` shows
    /// when a view is drawn: a screen in the scene. The glow has the
    /// picture's colours too, where it has no texture of its own.
    pub fn set_canvas(&self, canvas: Option<SObject<Canvas>>) -> Result<(), String> {
        let live = match canvas {
            Some(c) => Some(Live { handle: c.borrow()?.handle, _kept: c.clone().into() }),
            None => None,
        };
        self.set_live(live);
        Ok(())
    }

    /// `material.setImage([image])`: the same with an image, for a picture
    /// worked out in the program (`image.setBytes`).
    pub fn set_image(&self, image: Option<SObject<Image>>) -> Result<(), String> {
        let live = match image {
            Some(i) => Some(Live { handle: i.borrow()?.handle, _kept: i.clone().into() }),
            None => None,
        };
        self.set_live(live);
        Ok(())
    }

    /// `material.setGlow(argb[, strength])`: the light it gives off by
    /// itself, whatever falls on it. It lights nothing else: that takes a
    /// `Light`.
    pub fn set_glow(&self, argb: i64, strength: Option<f64>) {
        let strength = strength.map_or(1.0, part).max(0.0);
        let [r, g, b, _] = light_of(argb);
        // No shadow is any different for it, so none is drawn again.
        self.data.borrow_mut().glow = [r, g, b].map(|c| c * strength);
    }

    /// `material.setGlowTexture([texture])`: where it glows, and in which
    /// colours; the glow's own colour multiplies it.
    pub fn set_glow_texture(&self, texture: Option<&Texture3D>) {
        let texture = kept(texture);
        self.change(|m| m.glow_texture = texture);
    }

    /// `material.setNormalTexture([texture, strength])`: small dents and
    /// bumps, as a picture of the way the surface leans (glTF's kind, green
    /// up).
    pub fn set_normal_texture(&self, texture: Option<&Texture3D>, strength: Option<f64>) {
        let texture = kept(texture);
        self.change(|m| {
            m.normal_texture = texture;
            m.normal_strength = strength.map_or(1.0, part);
        });
    }

    /// `material.setRoughMetalTexture([texture])`: roughness in its green
    /// and metalness in its blue, each multiplied by the material's own.
    pub fn set_rough_metal_texture(&self, texture: Option<&Texture3D>) {
        let texture = kept(texture);
        self.change(|m| m.rough_metal_texture = texture);
    }

    /// `material.setUvScale(u, v)`: how many times its textures are laid
    /// across and down the mesh.
    pub fn set_uv_scale(&self, u: f64, v: f64) {
        self.change(|m| m.uv_scale = (part(u), part(v)));
    }

    /// `material.setTransparent(on)`: whether its alpha lets what is behind
    /// show through. Such a surface throws no shadow.
    pub fn set_transparent(&self, on: bool) {
        self.change(|m| m.through = if on { Through::Mixed } else { Through::Solid });
    }

    /// `material.setCutoff([alpha])`: holes where its alpha is under
    /// `alpha` (0.5), whole everywhere else: leaves, a fence.
    pub fn set_cutoff(&self, alpha: Option<f64>) {
        self.change(|m| m.through = Through::Holes(alpha.map_or(0.5, part)));
    }

    /// `material.setTwoSided(on)`: whether it is seen from behind too.
    pub fn set_two_sided(&self, on: bool) {
        self.change(|m| m.two_sided = on);
    }

    /// Its name in the file it was loaded from; `""` for one made here.
    pub fn get_name(&self) -> String {
        self.data.borrow().name.clone()
    }
}

// ---------------------------------------------------------------------------
// Light
// ---------------------------------------------------------------------------

/// A light, once it is added to a scene (`scene.addLight`).
#[saule_class]
pub struct Light {
    data: LightRef,
}

impl Light {
    fn of(kind: Kind, at: Vec3, toward: Vec3, argb: Option<i64>, strength: Option<f64>) -> Light {
        let mut data = LightData::new(kind, at, toward);
        if let Some(argb) = argb {
            let [r, g, b, _] = light_of(argb);
            data.colour = [r, g, b];
        }
        data.strength = strength.map_or(1.0, part).max(0.0);
        Light { data: Rc::new(RefCell::new(data)) }
    }
}

#[saule_methods]
impl Light {
    /// `Light.sun(x, y, z[, argb, strength])`: from far away, in the
    /// direction (x, y, z), as (0, 1, 0) for straight overhead. At strength
    /// 1 a white surface facing it is just white.
    pub fn sun(x: f64, y: f64, z: f64, argb: Option<i64>, strength: Option<f64>) -> Result<Light, String> {
        let from = place(x, y, z, "Light.sun")?;
        if from.length() < 1e-9 {
            return Err("Light.sun: x, y, z must point somewhere".into());
        }
        Ok(Light::of(Kind::Sun, Vec3::ZERO, -from.unit_or(Vec3::UP), argb, strength))
    }

    /// `Light.point(x, y, z, range[, argb, strength])`: all round from a
    /// place, none left `range` metres away. `strength` is for a surface a
    /// metre away, and four times that at half a metre.
    pub fn point(
        x: f64,
        y: f64,
        z: f64,
        range: f64,
        argb: Option<i64>,
        strength: Option<f64>,
    ) -> Result<Light, String> {
        const F: &str = "Light.point";
        let kind = Kind::Point { range: positive(range, "range", F)? };
        Ok(Light::of(kind, place(x, y, z, F)?, -Vec3::UP, argb, strength))
    }

    /// `Light.spot(x, y, z, dx, dy, dz, angle, range[, argb, strength])`:
    /// from a place in the direction (dx, dy, dz), in a cone `angle`
    /// degrees wide. Strength as for `Light.point`.
    #[allow(clippy::too_many_arguments)]
    pub fn spot(
        x: f64,
        y: f64,
        z: f64,
        dx: f64,
        dy: f64,
        dz: f64,
        angle: f64,
        range: f64,
        argb: Option<i64>,
        strength: Option<f64>,
    ) -> Result<Light, String> {
        const F: &str = "Light.spot";
        if !(1.0..=160.0).contains(&angle) {
            return Err(format!("{F}: angle must be 1 to 160 degrees"));
        }
        let half = (angle as f32).to_radians() * 0.5;
        let kind = Kind::Spot { range: positive(range, "range", F)?, inner: (half * 0.7).cos(), outer: half.cos() };
        let toward = place(dx, dy, dz, F)?;
        if toward.length() < 1e-9 {
            return Err(format!("{F}: dx, dy, dz must point somewhere"));
        }
        Ok(Light::of(kind, place(x, y, z, F)?, toward.unit_or(-Vec3::UP), argb, strength))
    }

    /// `light.setColor(argb)`.
    pub fn set_color(&self, argb: i64) {
        let [r, g, b, _] = light_of(argb);
        self.data.borrow_mut().colour = [r, g, b];
    }

    /// `light.setStrength(v)`.
    pub fn set_strength(&self, v: f64) {
        self.data.borrow_mut().strength = part(v).max(0.0);
    }

    /// `light.setOn(on)`.
    pub fn set_on(&self, on: bool) {
        self.data.borrow_mut().lit = on;
    }

    /// `light.setPosition(x, y, z)`: where a point or spot is, from its node
    /// if it is on one.
    pub fn set_position(&self, x: f64, y: f64, z: f64) -> Result<(), String> {
        self.data.borrow_mut().at = place(x, y, z, "Light.setPosition")?;
        Ok(())
    }

    /// `light.setDirection(x, y, z)`: as the light was made: where a sun is
    /// seen, which way a spot shines.
    pub fn set_direction(&self, x: f64, y: f64, z: f64) -> Result<(), String> {
        let way = place(x, y, z, "Light.setDirection")?;
        if way.length() < 1e-9 {
            return Err("Light.setDirection: x, y, z must point somewhere".into());
        }
        let mut data = self.data.borrow_mut();
        let way = way.unit_or(Vec3::UP);
        data.toward = if data.kind == Kind::Sun { -way } else { way };
        Ok(())
    }

    /// `light.setShadow(on[, size])`: whether things throw a shadow in it;
    /// `size`, the most pixels a side of the map that takes (2048 for a sun,
    /// 1024 for a spot). A point light has none.
    pub fn set_shadow(&self, on: bool, size: Option<i64>) -> Result<(), String> {
        let mut data = self.data.borrow_mut();
        if on && matches!(data.kind, Kind::Point { .. }) {
            return Err("Light.setShadow: a point light throws no shadows; a spot does".into());
        }
        data.shadow = on;
        if let Some(size) = size {
            if !(128..=8192).contains(&size) {
                return Err("Light.setShadow: size must be 128 to 8192".into());
            }
            data.detail = size as usize;
        }
        Ok(())
    }

    /// `light.setSoftness(metres)`: how wide a shadow's edge is (0.008).
    /// Smaller takes a larger map, and stops where that is as large as
    /// `setShadow` lets it be.
    pub fn set_softness(&self, metres: f64) -> Result<(), String> {
        self.data.borrow_mut().softness = positive(metres, "metres", "Light.setSoftness")?.clamp(1e-4, 100.0);
        Ok(())
    }

    /// `light.attachTo([node])`: its place and direction go with `node` from
    /// now on; none for the world's again.
    pub fn attach_to(&self, node: Option<&Node>) {
        self.data.borrow_mut().on = node.map(Node::hook);
    }
}

// ---------------------------------------------------------------------------
// Camera
// ---------------------------------------------------------------------------

/// Where a scene is seen from: `scene.render(camera, canvas)`. It looks
/// down its own -Z, +Y up.
#[saule_class]
pub struct Camera {
    data: CameraData,
}

fn depth_range(near: f64, far: f64, func: &str) -> Result<(f32, f32), String> {
    let (near, far) = (positive(near, "near", func)?, positive(far, "far", func)?);
    if far > near { Ok((near, far)) } else { Err(format!("{func}: far must be past near")) }
}

#[saule_methods]
impl Camera {
    /// `Camera.perspective(fov, near, far)`: `fov` degrees from top to
    /// bottom, showing what is `near` to `far` metres away.
    pub fn perspective(fov_degrees: f64, near: f64, far: f64) -> Result<Camera, String> {
        const F: &str = "Camera.perspective";
        if !(1.0..=170.0).contains(&fov_degrees) {
            return Err(format!("{F}: the angle must be 1 to 170 degrees"));
        }
        let (near, far) = depth_range(near, far, F)?;
        Ok(Camera { data: CameraData::new(Lens::Perspective { fov: (fov_degrees as f32).to_radians() }, near, far) })
    }

    /// `Camera.orthographic(height, near, far)`: no perspective, `height`
    /// metres from top to bottom.
    pub fn orthographic(height: f64, near: f64, far: f64) -> Result<Camera, String> {
        const F: &str = "Camera.orthographic";
        let (near, far) = depth_range(near, far, F)?;
        Ok(Camera { data: CameraData::new(Lens::Flat { height: positive(height, "height", F)? }, near, far) })
    }

    /// `Camera.measured(fx, fy, cx, cy, width, height, near, far)`: as a
    /// real camera is measured: its focal lengths and the middle of its
    /// lens, in pixels of a picture `width` × `height`.
    #[allow(clippy::too_many_arguments)]
    pub fn measured(
        fx: f64,
        fy: f64,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        near: f64,
        far: f64,
    ) -> Result<Camera, String> {
        const F: &str = "Camera.measured";
        let (near, far) = depth_range(near, far, F)?;
        let lens = Lens::Measured {
            focal: (positive(fx, "fx", F)?, positive(fy, "fy", F)?),
            middle: (part(cx), part(cy)),
            size: (positive(width, "width", F)?, positive(height, "height", F)?),
        };
        Ok(Camera { data: CameraData::new(lens, near, far) })
    }

    /// `camera.setPosition(x, y, z)`: from its node if it is on one.
    pub fn set_position(&mut self, x: f64, y: f64, z: f64) -> Result<(), String> {
        self.data.at = place(x, y, z, "Camera.setPosition")?;
        Ok(())
    }

    /// `camera.setRotation(x, y, z, w)`.
    pub fn set_rotation(&mut self, x: f64, y: f64, z: f64, w: f64) {
        self.data.turn = Quat::new(x as f32, y as f32, z as f32, w as f32);
    }

    /// `camera.lookAt(x, y, z, tx, ty, tz)`: from (x, y, z) toward (tx, ty,
    /// tz), +Y up.
    pub fn look_at(&mut self, x: f64, y: f64, z: f64, tx: f64, ty: f64, tz: f64) -> Result<(), String> {
        const F: &str = "Camera.lookAt";
        let (eye, target) = (place(x, y, z, F)?, place(tx, ty, tz, F)?);
        self.data.at = eye;
        self.data.turn = looking(eye, target, Vec3::UP);
        Ok(())
    }

    /// `camera.attachTo([node])`: it goes where `node` goes from now on, its
    /// position and rotation counted from there; none for the world's again.
    pub fn attach_to(&mut self, node: Option<&Node>) {
        self.data.on = node.map(Node::hook);
    }

    /// `camera.setLayers(bits)`: which nodes it sees: those with a layer of
    /// the same bits (`node.setLayer`). All, to begin with.
    pub fn set_layers(&mut self, bits: i64) {
        self.data.layers = bits as u32;
    }

    /// `camera.setDistortion(k1[, k2])`: how its lens bends straight lines,
    /// Brown and Conrady's radial numbers, as OpenCV has them: `k1` below 0
    /// for a barrel. 0 for a perfect lens.
    pub fn set_distortion(&mut self, k1: f64, k2: Option<f64>) {
        self.data.bend = (part(k1), k2.map_or(0.0, part));
    }

    /// `camera.setAntialiasing(samples)`: samples a pixel, for smooth edges
    /// (4); 1 for none. As many as the graphics chip has, at most.
    pub fn set_antialiasing(&mut self, samples: i64) {
        self.data.samples = samples.clamp(1, 16) as i32;
    }

    /// `local x, y, away = camera.project(scene, px, py, pz, w, h)`: where a
    /// point of the world is on a picture `w` × `h`, in pixels, and how many
    /// metres in front of the camera; `away` is 0 for one behind it.
    #[allow(clippy::too_many_arguments)]
    pub fn project(
        &self,
        scene: &Scene,
        px: f64,
        py: f64,
        pz: f64,
        w: i64,
        h: i64,
    ) -> Result<(f64, f64, f64), String> {
        let p = place(px, py, pz, "Camera.project")?;
        let data = self.settled(scene, "Camera.project")?;
        let at = self.data.pixel(&data, p, w.max(1) as usize, h.max(1) as usize);
        Ok(at.map_or((0.0, 0.0, 0.0), |(x, y, away)| (x.into(), y.into(), away.into())))
    }

    /// `local x, y, z, dx, dy, dz = camera.getRay(scene, px, py, w, h)`:
    /// where the pixel (px, py) of a picture `w` × `h` looks from, and which
    /// way: for picking what is under the pointer.
    pub fn get_ray(
        &self,
        scene: &Scene,
        px: f64,
        py: f64,
        w: i64,
        h: i64,
    ) -> Result<(f64, f64, f64, f64, f64, f64), String> {
        let data = self.settled(scene, "Camera.getRay")?;
        let (a, d) = self.data.ray(&data, part(px), part(py), w.max(1) as usize, h.max(1) as usize);
        Ok((a.x.into(), a.y.into(), a.z.into(), d.x.into(), d.y.into(), d.z.into()))
    }
}

impl Camera {
    /// `scene`, everything in it in its place, for this camera to look at.
    fn settled<'a>(&self, scene: &'a Scene, func: &str) -> Result<std::cell::Ref<'a, SceneData>, String> {
        on_scene(&self.data.on, &scene.data, "the camera", func)?;
        scene.data.borrow_mut().settle();
        Ok(scene.data.borrow())
    }
}

/// An error where `what` is on a node of some other scene.
fn on_scene(
    on: &Option<(Weak<RefCell<SceneData>>, NodeId)>,
    scene: &SceneRef,
    what: &str,
    func: &str,
) -> Result<(), String> {
    match on {
        Some((of, _)) if !std::ptr::eq(of.as_ptr(), Rc::as_ptr(scene)) => {
            Err(format!("{func}: {what} is attached to a node of another scene"))
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

/// Something in a scene: a place, what is drawn there, and the nodes that
/// go with it. Made by `scene.add`, `scene.load` and the like.
#[saule_class]
#[derive(Clone)]
pub struct Node {
    scene: SceneRef,
    id: NodeId,
}

impl Node {
    fn hook(&self) -> (Weak<RefCell<SceneData>>, NodeId) {
        (Rc::downgrade(&self.scene), self.id)
    }

    fn change<R>(&self, func: &str, f: impl FnOnce(&mut NodeData) -> R) -> Result<R, String> {
        let mut scene = self.scene.borrow_mut();
        scene.node_mut(self.id).map(f).ok_or_else(|| gone(func))
    }

    fn read<R>(&self, func: &str, f: impl FnOnce(&NodeData) -> R) -> Result<R, String> {
        self.scene.borrow().node(self.id).map(f).ok_or_else(|| gone(func))
    }

    fn world(&self, func: &str) -> Result<Mat4, String> {
        self.scene.borrow_mut().world(self.id).ok_or_else(|| gone(func))
    }

    fn other(&self, id: NodeId) -> Node {
        Node { scene: Rc::clone(&self.scene), id }
    }
}

fn gone(func: &str) -> String {
    format!("{func}: the node has been removed from its scene")
}

#[saule_methods]
impl Node {
    /// `node.setPosition(x, y, z)`, in metres from its parent.
    pub fn set_position(&self, x: f64, y: f64, z: f64) -> Result<(), String> {
        let at = place(x, y, z, "Node.setPosition")?;
        self.change("Node.setPosition", |n| n.pose.at = at)
    }

    /// `node.setRotation(x, y, z, w)`: its turn from its parent's, a
    /// quaternion.
    pub fn set_rotation(&self, x: f64, y: f64, z: f64, w: f64) -> Result<(), String> {
        let turn = Quat::new(x as f32, y as f32, z as f32, w as f32);
        self.change("Node.setRotation", |n| n.pose.turn = turn)
    }

    /// `node.setTurn(x, y, z, degrees)`: the same as an angle round an axis,
    /// anticlockwise seen from its tip.
    pub fn set_turn(&self, x: f64, y: f64, z: f64, degrees: f64) -> Result<(), String> {
        let axis = place(x, y, z, "Node.setTurn")?;
        let turn = Quat::round_axis(axis, part(degrees).to_radians());
        self.change("Node.setTurn", |n| n.pose.turn = turn)
    }

    /// `node.setScale(x[, y, z])`: `x` every way, if it is alone.
    pub fn set_scale(&self, x: f64, y: Option<f64>, z: Option<f64>) -> Result<(), String> {
        let scale = place(x, y.unwrap_or(x), z.unwrap_or(x), "Node.setScale")?;
        self.change("Node.setScale", |n| n.pose.scale = scale)
    }

    /// `local x, y, z = node.getPosition()`, from its parent.
    pub fn get_position(&self) -> Result<(f64, f64, f64), String> {
        self.read("Node.getPosition", |n| (n.pose.at.x.into(), n.pose.at.y.into(), n.pose.at.z.into()))
    }

    /// `local x, y, z, w = node.getRotation()`, from its parent.
    pub fn get_rotation(&self) -> Result<(f64, f64, f64, f64), String> {
        self.read("Node.getRotation", |n| {
            let q = n.pose.turn;
            (q.x.into(), q.y.into(), q.z.into(), q.w.into())
        })
    }

    /// `local x, y, z = node.getWorldPosition()`: where it is in the end,
    /// everything it hangs on counted.
    pub fn get_world_position(&self) -> Result<(f64, f64, f64), String> {
        let at = self.world("Node.getWorldPosition")?.column(3);
        Ok((at.x.into(), at.y.into(), at.z.into()))
    }

    /// `local x, y, z, w = node.getWorldRotation()`.
    pub fn get_world_rotation(&self) -> Result<(f64, f64, f64, f64), String> {
        let q = self.world("Node.getWorldRotation")?.turn();
        Ok((q.x.into(), q.y.into(), q.z.into(), q.w.into()))
    }

    /// `node.setParent([other])`: hang it on `other`, whose place its own is
    /// counted from now on; none for the scene itself.
    pub fn set_parent(&self, other: Option<&Node>) -> Result<(), String> {
        const F: &str = "Node.setParent";
        if let Some(other) = other {
            if !Rc::ptr_eq(&other.scene, &self.scene) {
                return Err(format!("{F}: the two nodes are of different scenes"));
            }
            other.read(F, |_| ())?;
        }
        self.read(F, |_| ())?;
        self.scene.borrow_mut().hang(self.id, other.map(|o| o.id)).map_err(|e| format!("{F}: {e}"))
    }

    /// The node it hangs on; `nil` for one on the scene itself.
    pub fn get_parent(&self) -> Result<Option<Node>, String> {
        Ok(self.read("Node.getParent", |n| n.parent)?.map(|id| self.other(id)))
    }

    /// The nodes that hang on it, as a table.
    pub fn get_children(&self) -> Result<Vec<SObject<Node>>, String> {
        let children = self.read("Node.getChildren", |n| n.children.clone())?;
        Ok(children.into_iter().map(|id| SObject::new(self.other(id))).collect())
    }

    /// `node.find(name)`: the nearest node of that name on it, it among
    /// them; `nil` for none.
    pub fn find(&self, name: &str) -> Result<Option<Node>, String> {
        self.read("Node.find", |_| ())?;
        Ok(self.scene.borrow().find(Some(self.id), name).map(|id| self.other(id)))
    }

    /// Its name: what the file it was loaded from calls it, or
    /// `setName` did.
    pub fn get_name(&self) -> Result<String, String> {
        self.read("Node.getName", |n| n.name.clone())
    }

    /// `node.setName(name)`.
    pub fn set_name(&self, name: &str) -> Result<(), String> {
        self.change("Node.setName", |n| n.name = name.to_string())
    }

    /// `node.setVisible(on)`: whether it, and all that hangs on it, is drawn
    /// and throws shadows.
    pub fn set_visible(&self, on: bool) -> Result<(), String> {
        self.change("Node.setVisible", |n| n.visible = on)
    }

    /// `node.setLayer(bits)`: which cameras see it: those with one of these
    /// bits (`camera.setLayers`). What hangs on it goes with it, unless it
    /// has its own. 1 to begin with. Its shadow falls for every camera.
    pub fn set_layer(&self, bits: i64) -> Result<(), String> {
        self.change("Node.setLayer", |n| n.layers = Some(bits as u32))
    }

    /// `node.setShadow(on)`: whether it, and what hangs on it, throws
    /// shadows. It does.
    pub fn set_shadow(&self, on: bool) -> Result<(), String> {
        self.change("Node.setShadow", |n| n.shadow = Some(on))
    }

    /// `node.setTint(argb)`: its material's colour multiplied by this, for
    /// this node alone.
    pub fn set_tint(&self, argb: i64) -> Result<(), String> {
        self.change("Node.setTint", |n| n.tint = light_of(argb))
    }

    /// `node.setMaterial(material)`, on all of its own mesh.
    pub fn set_material(&self, material: &Material3D) -> Result<(), String> {
        self.change("Node.setMaterial", |n| {
            for part in &mut n.parts {
                part.material = Rc::clone(&material.data);
            }
        })
    }

    /// Its material, the first if its mesh has several; `nil` with no mesh.
    /// Other nodes may have the same one.
    pub fn get_material(&self) -> Result<Option<Material3D>, String> {
        self.read("Node.getMaterial", |n| n.parts.first().map(|p| Material3D { data: Rc::clone(&p.material) }))
    }

    /// `node.setMesh(mesh)`: another shape, in the material it has.
    pub fn set_mesh(&self, mesh: &Mesh) -> Result<(), String> {
        let mesh = Rc::clone(&mesh.data);
        self.change("Node.setMesh", |n| {
            let material = n.parts.first().map(|p| Rc::clone(&p.material)).unwrap_or_default();
            n.parts = vec![Part { mesh, material }];
        })
    }

    /// `node.setInstances(values)`: for a node of `scene.addInstances`, seven
    /// numbers a copy: x, y, z and the turn's x, y, z, w, from the node.
    pub fn set_instances(&self, values: Vec<f64>) -> Result<(), String> {
        const F: &str = "Node.setInstances";
        if !values.len().is_multiple_of(POSE) {
            return Err(format!("{F}: {} numbers are not seven a copy", values.len()));
        }
        if values.iter().any(|v| !v.is_finite()) {
            return Err(format!("{F}: every number must be finite"));
        }
        let copies: Vec<Pose> = values.chunks_exact(POSE).map(pose_of).collect();
        self.change(F, |n| n.copies = Some(copies))
    }

    /// `node.remove()`: out of the scene, with all that hangs on it.
    pub fn remove(&self) {
        self.scene.borrow_mut().remove(self.id);
    }
}

// ---------------------------------------------------------------------------
// Scene
// ---------------------------------------------------------------------------

/// Things in space, and the lights on them. Metres, right-handed, +Y up.
#[saule_class]
pub struct Scene {
    data: SceneRef,
    stats: Stats,
}

impl Default for Scene {
    fn default() -> Self {
        Scene { data: Rc::new(RefCell::new(SceneData::new())), stats: Stats::default() }
    }
}

impl Scene {
    fn put(&self, node: NodeData) -> Node {
        let id = self.data.borrow_mut().add(node, None);
        Node { scene: Rc::clone(&self.data), id }
    }
}

fn with_engine<R>(f: impl FnOnce(&mut Engine) -> R) -> Result<R, String> {
    state::with(f).map_err(|e| format!("3D: {e}"))
}

#[saule_methods]
impl Scene {
    /// `Scene()`: empty, with a little light from all around.
    pub fn new() -> Self {
        Scene::default()
    }

    /// `scene.add([mesh, material])`: a new node with `mesh` on it, at the
    /// origin; with neither, a node to hang others on.
    pub fn add(&self, mesh: Option<&Mesh>, material: Option<&Material3D>) -> Node {
        let mut node = NodeData::new("");
        if let Some(mesh) = mesh {
            let material = material.map(|m| Rc::clone(&m.data)).unwrap_or_default();
            node.parts.push(Part { mesh: Rc::clone(&mesh.data), material });
        }
        self.put(node)
    }

    /// `scene.addInstances(mesh, material, count)`: one node that draws
    /// `mesh` `count` times, each where `node.setInstances` puts it: for
    /// thousands of the same thing.
    pub fn add_instances(&self, mesh: &Mesh, material: &Material3D, count: i64) -> Result<Node, String> {
        if !(0..=1_000_000).contains(&count) {
            return Err("Scene.addInstances: count must be 0 to 1000000".into());
        }
        let mut node = NodeData::new("");
        node.parts.push(Part { mesh: Rc::clone(&mesh.data), material: Rc::clone(&material.data) });
        node.copies = Some(vec![Pose::default(); count as usize]);
        Ok(self.put(node))
    }

    /// `scene.load(path)`: a glTF model (`.glb` or `.gltf`), as one node
    /// with the file's own on it by their names (`node.find`).
    pub fn load(&self, path: &str) -> Result<Node, String> {
        let id = model::load(&mut self.data.borrow_mut(), path).map_err(|e| format!("Scene.load: {e}"))?;
        Ok(Node { scene: Rc::clone(&self.data), id })
    }

    /// `scene.find(name)`: the node of that name nearest the top; `nil` for
    /// none.
    pub fn find(&self, name: &str) -> Option<Node> {
        let id = self.data.borrow().find(None, name)?;
        Some(Node { scene: Rc::clone(&self.data), id })
    }

    /// `scene.setPoses(nodes, values)`: place many nodes at once, seven
    /// numbers each: x, y, z and the turn's x, y, z, w, from its parent.
    pub fn set_poses(&self, nodes: Vec<SObject<Node>>, values: Vec<f64>) -> Result<(), String> {
        const F: &str = "Scene.setPoses";
        if values.len() != nodes.len() * POSE {
            return Err(format!("{F}: {} nodes need {} numbers, not {}", nodes.len(), nodes.len() * POSE, values.len()));
        }
        let mut data = self.data.borrow_mut();
        for (i, (node, v)) in nodes.iter().zip(values.chunks_exact(POSE)).enumerate() {
            let node = node.borrow()?;
            if !Rc::ptr_eq(&node.scene, &self.data) {
                return Err(format!("{F}: node {} is of another scene", i + 1));
            }
            if v.iter().any(|v| !v.is_finite()) {
                return Err(format!("{F}: the numbers of node {} must be finite", i + 1));
            }
            let into = data.node_mut(node.id).ok_or_else(|| gone(F))?;
            into.pose = Pose { scale: into.pose.scale, ..pose_of(v) };
        }
        Ok(())
    }

    /// `scene.addLight(light)`: hands `light` back. One sun counts, the
    /// first; of points and spots, the eight brightest where the camera is.
    pub fn add_light(&self, light: SObject<Light>) -> Result<SObject<Light>, String> {
        let data = Rc::clone(&light.borrow()?.data);
        let mut scene = self.data.borrow_mut();
        if !scene.lights.iter().any(|l| Rc::ptr_eq(l, &data)) {
            scene.lights.push(data);
        }
        drop(scene);
        Ok(light)
    }

    /// `scene.removeLight(light)`.
    pub fn remove_light(&self, light: &Light) {
        self.data.borrow_mut().lights.retain(|l| !Rc::ptr_eq(l, &light.data));
    }

    /// `scene.setAmbient(sky[, ground, strength])`: the light from all
    /// around, one colour from above and one from below (the same, if it is
    /// left out).
    pub fn set_ambient(&self, sky: i64, ground: Option<i64>, strength: Option<f64>) {
        let strength = strength.map_or(1.0, part).max(0.0);
        let light = |argb: i64| {
            let [r, g, b, _] = light_of(argb);
            [r, g, b].map(|c| c * strength)
        };
        let mut data = self.data.borrow_mut();
        data.sky = light(sky);
        data.ground = light(ground.unwrap_or(sky));
    }

    /// `scene.setBackground(argb)`: what is behind everything (black). With
    /// an alpha under `0xFF` the canvas is see-through there.
    pub fn set_background(&self, argb: i64) {
        let part = |shift: u32| ((argb >> shift) & 0xFF) as f32 / 255.0;
        self.data.borrow_mut().background = [part(16), part(8), part(0), part(24)];
    }

    /// `scene.setExposure(v[, eased])`: all light multiplied by `v` (1), as a
    /// camera's exposure does. `eased` is whether light past white is eased
    /// into it, as it is, or cut off.
    pub fn set_exposure(&self, v: f64, eased: Option<bool>) {
        let mut data = self.data.borrow_mut();
        data.exposure = part(v).max(0.0);
        data.eased = eased.unwrap_or(data.eased);
    }

    /// `scene.render(camera, canvas)`: draw the scene as `camera` sees it
    /// over all of `canvas`. `false` where 3D cannot be drawn:
    /// `Scene.getProblem` says why.
    pub fn render(&mut self, camera: &Camera, canvas: &Canvas) -> Result<bool, String> {
        const F: &str = "Scene.render";
        on_scene(&camera.data.on, &self.data, "the camera", F)?;
        for light in &self.data.borrow().lights {
            on_scene(&light.borrow().on, &self.data, "a light", F)?;
        }
        let drawn = with_engine(|e| {
            let showing = e.backend.gpu_device();
            e.r.render_scene(&self.data, &camera.data, canvas.handle, showing)
        })??;
        self.stats = drawn.unwrap_or_default();
        Ok(drawn.is_some())
    }

    /// What the last `render` took: `local things, draws, triangles, shadows
    /// = scene.getStats()`: meshes seen, draw calls, triangles (shadows' in
    /// both), and shadow maps drawn.
    pub fn get_stats(&self) -> (i64, i64, i64, i64) {
        let s = self.stats;
        (s.copies as i64, s.draws as i64, s.triangles as i64, s.shadows as i64)
    }

    /// `Scene.getProblem()`: why 3D cannot be drawn here, or why the last
    /// view was not; `nil` where all is well. Needs a window.
    pub fn get_problem() -> Option<String> {
        match with_engine(|e| {
            let showing = e.backend.gpu_device();
            e.r.scene_problem(showing)
        }) {
            Ok(problem) => problem,
            Err(e) => Some(e),
        }
    }

    /// `Scene.getLimits()`: a table of the most there can be: `lights` and
    /// `spotShadows` in one view, and `samples` a pixel (0 with no 3D).
    pub fn get_limits() -> HashMap<String, i64> {
        let samples = with_engine(|e| {
            let showing = e.backend.gpu_device();
            e.r.scene_chip(showing)
        });
        HashMap::from([
            ("lights".to_string(), shaders::MOST_LIGHTS as i64),
            ("spotShadows".to_string(), shaders::MOST_SPOT_SHADOWS as i64),
            ("samples".to_string(), samples.ok().flatten().map_or(0, |(_, n)| n)),
        ])
    }

    /// `Scene.getChip()`: what 3D is drawn on; `nil` where nothing can.
    pub fn get_chip() -> Option<String> {
        with_engine(|e| {
            let showing = e.backend.gpu_device();
            e.r.scene_chip(showing)
        })
        .ok()
        .flatten()
        .map(|(chip, _)| chip)
    }
}
