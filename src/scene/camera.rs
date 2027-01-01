//! Cameras: where a view is seen from, and through what lens.

use std::cell::RefCell;
use std::rc::Weak;

use super::graph::{NodeId, SceneData};
use super::math::{Mat4, Quat, Vec3, vec3};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Lens {
    /// `fov`: how much is seen from top to bottom, in radians.
    Perspective { fov: f32 },
    /// As a camera is measured: its focal lengths and the middle of its
    /// lens, in pixels of a picture `size`.
    Measured { focal: (f32, f32), middle: (f32, f32), size: (f32, f32) },
    /// No perspective, `height` metres from top to bottom.
    Flat { height: f32 },
}

pub(crate) struct CameraData {
    pub(crate) lens: Lens,
    pub(crate) near: f32,
    pub(crate) far: f32,
    pub(crate) at: Vec3,
    /// It looks down its own -Z, +Y up.
    pub(crate) turn: Quat,
    pub(crate) on: Option<(Weak<RefCell<SceneData>>, NodeId)>,
    pub(crate) layers: u32,
    /// How a lens bends what it sees: Brown and Conrady's first two
    /// numbers, radial.
    pub(crate) bend: (f32, f32),
    /// Samples a pixel, for smooth edges; 1 for none.
    pub(crate) samples: i32,
}

/// The edges of what a camera sees, one away from it: left, right, bottom,
/// top. In metres for one with no perspective.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Edges {
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
    pub(crate) top: f32,
}

impl CameraData {
    pub(crate) fn new(lens: Lens, near: f32, far: f32) -> CameraData {
        CameraData {
            lens,
            near,
            far,
            at: Vec3::ZERO,
            turn: Quat::IDENTITY,
            on: None,
            layers: u32::MAX,
            bend: (0.0, 0.0),
            samples: 4,
        }
    }

    /// Where it is in the world, and its turn. On a node it goes where the
    /// node goes, but is not scaled by it.
    pub(crate) fn placed(&self, scene: &SceneData) -> (Vec3, Quat) {
        match self.on.as_ref().and_then(|(_, id)| scene.node(*id)) {
            Some(node) => (node.world.point(self.at), node.world.turn() * self.turn),
            None => (self.at, self.turn),
        }
    }

    /// The world to the camera's own axes.
    pub(crate) fn view(&self, scene: &SceneData) -> Mat4 {
        let (at, turn) = self.placed(scene);
        Mat4::pose(at, turn, Vec3::ONE).inverse().unwrap_or(Mat4::IDENTITY)
    }

    /// What it sees onto a picture `w` × `h`, the lens's bend aside.
    pub(crate) fn edges(&self, w: usize, h: usize) -> Edges {
        let shape = w as f32 / h.max(1) as f32;
        match self.lens {
            Lens::Perspective { fov } => {
                let top = (fov * 0.5).tan();
                Edges { left: -top * shape, right: top * shape, bottom: -top, top }
            }
            Lens::Measured { focal: (fx, fy), middle: (cx, cy), size: (sw, sh) } => Edges {
                left: -cx / fx,
                right: (sw - cx) / fx,
                bottom: -(sh - cy) / fy,
                top: cy / fy,
            },
            Lens::Flat { height } => {
                let top = height * 0.5;
                Edges { left: -top * shape, right: top * shape, bottom: -top, top }
            }
        }
    }

    pub(crate) fn flat(&self) -> bool {
        matches!(self.lens, Lens::Flat { .. })
    }

    pub(crate) fn projection(&self, e: Edges) -> Mat4 {
        if self.flat() {
            Mat4::orthographic(e.left, e.right, e.bottom, e.top, self.near, self.far)
        } else {
            Mat4::frustum(e.left, e.right, e.bottom, e.top, self.near, self.far)
        }
    }

    /// Whether the lens bends anything.
    pub(crate) fn bends(&self) -> bool {
        self.bend != (0.0, 0.0) && !self.flat()
    }

    /// Where a straight line of sight (across and up, one away) lands
    /// through the lens.
    pub(crate) fn bent(&self, x: f32, y: f32) -> (f32, f32) {
        if !self.bends() {
            return (x, y);
        }
        let r2 = x * x + y * y;
        let s = 1.0 + r2 * (self.bend.0 + r2 * self.bend.1);
        (x * s, y * s)
    }

    /// The other way: the line of sight that lands at (`x`, `y`). By steps,
    /// as there is no formula for it; the shader takes the same ones.
    pub(crate) fn straight(&self, x: f32, y: f32) -> (f32, f32) {
        if !self.bends() {
            return (x, y);
        }
        let bent = x.hypot(y);
        if bent < 1e-9 {
            return (x, y);
        }
        let (k1, k2) = self.bend;
        let mut r = bent;
        for _ in 0..8 {
            let r2 = r * r;
            let slope = (1.0 + r2 * (3.0 * k1 + 5.0 * k2 * r2)).max(0.1);
            r -= (r * (1.0 + r2 * (k1 + k2 * r2)) - bent) / slope;
            // Past where the lens folds back there is no line of sight.
            r = r.clamp(0.0, bent * 4.0);
        }
        (x * r / bent, y * r / bent)
    }

    /// Where the pixel (`x`, `y`) of a picture `w` × `h` looks: from where,
    /// and which way, in the world.
    pub(crate) fn ray(&self, scene: &SceneData, x: f32, y: f32, w: usize, h: usize) -> (Vec3, Vec3) {
        let e = self.edges(w, h);
        let across = e.left + (e.right - e.left) * x / w.max(1) as f32;
        let up = e.top - (e.top - e.bottom) * y / h.max(1) as f32;
        let (at, turn) = self.placed(scene);
        if self.flat() {
            return (at + turn.rotate(vec3(across, up, 0.0)), turn.rotate(vec3(0.0, 0.0, -1.0)));
        }
        let (across, up) = self.straight(across, up);
        (at, turn.rotate(vec3(across, up, -1.0)).unit_or(vec3(0.0, 0.0, -1.0)))
    }

    /// Where a point of the world is on a picture `w` × `h`, in pixels, and
    /// how far in front of the camera; `None` for one behind it.
    pub(crate) fn pixel(&self, scene: &SceneData, p: Vec3, w: usize, h: usize) -> Option<(f32, f32, f32)> {
        let v = self.view(scene).point(p);
        let far = -v.z;
        if far <= 0.0 {
            return None;
        }
        let (x, y) = if self.flat() { (v.x, v.y) } else { self.bent(v.x / far, v.y / far) };
        let e = self.edges(w, h);
        Some((
            (x - e.left) / (e.right - e.left) * w as f32,
            (e.top - y) / (e.top - e.bottom) * h as f32,
            far,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pixel_s_line_of_sight_lands_on_that_pixel_bent_lens_or_not() {
        let scene = SceneData::new();
        let measured = Lens::Measured { focal: (300.0, 310.0), middle: (330.0, 170.0), size: (640.0, 360.0) };
        for lens in [Lens::Perspective { fov: 1.2 }, measured, Lens::Flat { height: 2.0 }] {
            for bend in [(0.0, 0.0), (-0.28, 0.06), (0.1, 0.0)] {
                let mut c = CameraData::new(lens, 0.01, 10.0);
                c.at = vec3(1.0, 2.0, 3.0);
                c.turn = Quat::round_axis(vec3(0.3, 1.0, 0.0), 0.7);
                c.bend = bend;
                for (x, y) in [(320.0, 180.0), (5.0, 10.0), (600.0, 300.0)] {
                    let (from, way) = c.ray(&scene, x, y, 640, 360);
                    let (px, py, _) = c.pixel(&scene, from + way * 2.0, 640, 360).expect("in front");
                    assert!((px - x).abs() < 0.05 && (py - y).abs() < 0.05, "{lens:?} {bend:?}: {px} {py} for {x} {y}");
                }
            }
        }
    }
}
