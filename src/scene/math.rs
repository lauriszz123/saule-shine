//! Just the vector mathematics a 3D scene needs: three-part vectors,
//! quaternions (x, y, z, w) and 4 × 4 matrices, in single precision.
//!
//! Right-handed, +Y up. A matrix is kept a column after another, as OpenGL
//! takes it, and multiplies a point standing to its right.

use std::ops::{Add, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Vec3 {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) z: f32,
}

pub(crate) const fn vec3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

impl Vec3 {
    pub(crate) const ZERO: Vec3 = vec3(0.0, 0.0, 0.0);
    pub(crate) const ONE: Vec3 = vec3(1.0, 1.0, 1.0);
    pub(crate) const UP: Vec3 = vec3(0.0, 1.0, 0.0);

    pub(crate) fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub(crate) fn cross(self, o: Vec3) -> Vec3 {
        vec3(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    pub(crate) fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    /// One long, or `or` for a vector with no length.
    pub(crate) fn unit_or(self, or: Vec3) -> Vec3 {
        let length = self.length();
        if length > 1e-12 && length.is_finite() { self * (1.0 / length) } else { or }
    }

    pub(crate) fn min(self, o: Vec3) -> Vec3 {
        vec3(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    pub(crate) fn max(self, o: Vec3) -> Vec3 {
        vec3(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }

    /// Each part by the other's.
    pub(crate) fn times(self, o: Vec3) -> Vec3 {
        vec3(self.x * o.x, self.y * o.y, self.z * o.z)
    }

    pub(crate) fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub(crate) fn array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
}

impl From<[f32; 3]> for Vec3 {
    fn from([x, y, z]: [f32; 3]) -> Vec3 {
        vec3(x, y, z)
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, o: Vec3) -> Vec3 {
        vec3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, o: Vec3) -> Vec3 {
        vec3(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl Mul<f32> for Vec3 {
    type Output = Vec3;
    fn mul(self, s: f32) -> Vec3 {
        vec3(self.x * s, self.y * s, self.z * s)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        self * -1.0
    }
}

/// A turn, as a quaternion of length one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Quat {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) z: f32,
    pub(crate) w: f32,
}

impl Quat {
    pub(crate) const IDENTITY: Quat = Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

    /// Made one long; no turn at all from numbers that are none.
    pub(crate) fn new(x: f32, y: f32, z: f32, w: f32) -> Quat {
        let length = (x * x + y * y + z * z + w * w).sqrt();
        if !length.is_finite() || length < 1e-12 {
            return Quat::IDENTITY;
        }
        Quat { x: x / length, y: y / length, z: z / length, w: w / length }
    }

    /// `angle` radians round `axis`, anticlockwise seen from its tip.
    pub(crate) fn round_axis(axis: Vec3, angle: f32) -> Quat {
        let axis = axis.unit_or(Vec3::UP);
        let (s, c) = (angle * 0.5).sin_cos();
        Quat::new(axis.x * s, axis.y * s, axis.z * s, c)
    }

    /// The turn whose axes are `x`, `y`, `z`, each one long and square to
    /// the others.
    pub(crate) fn from_axes(x: Vec3, y: Vec3, z: Vec3) -> Quat {
        let trace = x.x + y.y + z.z;
        if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Quat::new((y.z - z.y) / s, (z.x - x.z) / s, (x.y - y.x) / s, 0.25 * s)
        } else if x.x > y.y && x.x > z.z {
            let s = (1.0 + x.x - y.y - z.z).sqrt() * 2.0;
            Quat::new(0.25 * s, (y.x + x.y) / s, (z.x + x.z) / s, (y.z - z.y) / s)
        } else if y.y > z.z {
            let s = (1.0 + y.y - x.x - z.z).sqrt() * 2.0;
            Quat::new((y.x + x.y) / s, 0.25 * s, (z.y + y.z) / s, (z.x - x.z) / s)
        } else {
            let s = (1.0 + z.z - x.x - y.y).sqrt() * 2.0;
            Quat::new((z.x + x.z) / s, (z.y + y.z) / s, 0.25 * s, (x.y - y.x) / s)
        }
    }

    pub(crate) fn rotate(self, v: Vec3) -> Vec3 {
        let q = vec3(self.x, self.y, self.z);
        let t = q.cross(v) * 2.0;
        v + t * self.w + q.cross(t)
    }
}

impl Mul for Quat {
    type Output = Quat;
    /// The turn `o`, then this one.
    fn mul(self, o: Quat) -> Quat {
        Quat {
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        }
    }
}

/// A 4 × 4 matrix, a column after another.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mat4(pub(crate) [f32; 16]);

impl Mat4 {
    pub(crate) const IDENTITY: Mat4 = Mat4([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);

    /// Scaled, then turned, then moved.
    pub(crate) fn pose(at: Vec3, turn: Quat, scale: Vec3) -> Mat4 {
        let x = turn.rotate(vec3(scale.x, 0.0, 0.0));
        let y = turn.rotate(vec3(0.0, scale.y, 0.0));
        let z = turn.rotate(vec3(0.0, 0.0, scale.z));
        Mat4([
            x.x, x.y, x.z, 0.0, y.x, y.y, y.z, 0.0, z.x, z.y, z.z, 0.0, at.x, at.y, at.z, 1.0,
        ])
    }

    /// Column `i`'s first three.
    pub(crate) fn column(&self, i: usize) -> Vec3 {
        vec3(self.0[i * 4], self.0[i * 4 + 1], self.0[i * 4 + 2])
    }

    /// Row `i`.
    pub(crate) fn row(&self, i: usize) -> [f32; 4] {
        [self.0[i], self.0[i + 4], self.0[i + 8], self.0[i + 12]]
    }

    pub(crate) fn point(&self, p: Vec3) -> Vec3 {
        self.column(0) * p.x + self.column(1) * p.y + self.column(2) * p.z + self.column(3)
    }

    /// A direction: turned and scaled, not moved.
    pub(crate) fn direction(&self, d: Vec3) -> Vec3 {
        self.column(0) * d.x + self.column(1) * d.y + self.column(2) * d.z
    }

    /// A point through a projection: its place before the division, whose
    /// divisor comes last.
    #[cfg(test)]
    pub(crate) fn project(&self, p: Vec3) -> [f32; 4] {
        std::array::from_fn(|i| {
            let r = self.row(i);
            r[0] * p.x + r[1] * p.y + r[2] * p.z + r[3]
        })
    }

    /// The most a length grows through it.
    pub(crate) fn largest_scale(&self) -> f32 {
        (0..3).map(|i| self.column(i).length()).fold(0.0, f32::max)
    }

    /// The turn in it, whatever it scales by.
    pub(crate) fn turn(&self) -> Quat {
        let x = self.column(0).unit_or(vec3(1.0, 0.0, 0.0));
        let y = self.column(1);
        let y = (y - x * x.dot(y)).unit_or(Vec3::UP);
        Quat::from_axes(x, y, x.cross(y))
    }

    pub(crate) fn transposed(&self) -> Mat4 {
        Mat4(std::array::from_fn(|i| self.0[(i % 4) * 4 + i / 4]))
    }

    /// The matrix that undoes this one, `None` where nothing does. Worked
    /// out in double precision: a shadow's projection has numbers very far
    /// apart in it.
    pub(crate) fn inverse(&self) -> Option<Mat4> {
        let m = self.0.map(f64::from);
        let s = [
            m[0] * m[5] - m[4] * m[1],
            m[0] * m[9] - m[8] * m[1],
            m[0] * m[13] - m[12] * m[1],
            m[4] * m[9] - m[8] * m[5],
            m[4] * m[13] - m[12] * m[5],
            m[8] * m[13] - m[12] * m[9],
        ];
        let c = [
            m[2] * m[7] - m[6] * m[3],
            m[2] * m[11] - m[10] * m[3],
            m[2] * m[15] - m[14] * m[3],
            m[6] * m[11] - m[10] * m[7],
            m[6] * m[15] - m[14] * m[7],
            m[10] * m[15] - m[14] * m[11],
        ];
        let det = s[0] * c[5] - s[1] * c[4] + s[2] * c[3] + s[3] * c[2] - s[4] * c[1] + s[5] * c[0];
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let d = 1.0 / det;
        Some(Mat4(
            [
                (m[5] * c[5] - m[9] * c[4] + m[13] * c[3]) * d,
                (-m[1] * c[5] + m[9] * c[2] - m[13] * c[1]) * d,
                (m[1] * c[4] - m[5] * c[2] + m[13] * c[0]) * d,
                (-m[1] * c[3] + m[5] * c[1] - m[9] * c[0]) * d,
                (-m[4] * c[5] + m[8] * c[4] - m[12] * c[3]) * d,
                (m[0] * c[5] - m[8] * c[2] + m[12] * c[1]) * d,
                (-m[0] * c[4] + m[4] * c[2] - m[12] * c[0]) * d,
                (m[0] * c[3] - m[4] * c[1] + m[8] * c[0]) * d,
                (m[7] * s[5] - m[11] * s[4] + m[15] * s[3]) * d,
                (-m[3] * s[5] + m[11] * s[2] - m[15] * s[1]) * d,
                (m[3] * s[4] - m[7] * s[2] + m[15] * s[0]) * d,
                (-m[3] * s[3] + m[7] * s[1] - m[11] * s[0]) * d,
                (-m[6] * s[5] + m[10] * s[4] - m[14] * s[3]) * d,
                (m[2] * s[5] - m[10] * s[2] + m[14] * s[1]) * d,
                (-m[2] * s[4] + m[6] * s[2] - m[14] * s[0]) * d,
                (m[2] * s[3] - m[6] * s[1] + m[10] * s[0]) * d,
            ]
            .map(|v| v as f32),
        ))
    }

    /// Everything between `left`..`right`, `bottom`..`top` one away from the
    /// eye, out to `far`, onto clip space.
    pub(crate) fn frustum(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
        let (w, h, d) = (right - left, top - bottom, far - near);
        Mat4([
            2.0 / w,
            0.0,
            0.0,
            0.0,
            0.0,
            2.0 / h,
            0.0,
            0.0,
            (right + left) / w,
            (top + bottom) / h,
            -(far + near) / d,
            -1.0,
            0.0,
            0.0,
            -2.0 * far * near / d,
            0.0,
        ])
    }

    /// A box, with no perspective, onto clip space.
    pub(crate) fn orthographic(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
        let (w, h, d) = (right - left, top - bottom, far - near);
        Mat4([
            2.0 / w,
            0.0,
            0.0,
            0.0,
            0.0,
            2.0 / h,
            0.0,
            0.0,
            0.0,
            0.0,
            -2.0 / d,
            0.0,
            -(right + left) / w,
            -(top + bottom) / h,
            -(far + near) / d,
            1.0,
        ])
    }
}

impl Mul for Mat4 {
    type Output = Mat4;
    /// `o`, then this one.
    fn mul(self, o: Mat4) -> Mat4 {
        Mat4(std::array::from_fn(|i| {
            let (column, row) = (i / 4, i % 4);
            (0..4).map(|k| self.0[k * 4 + row] * o.0[column * 4 + k]).sum()
        }))
    }
}

/// The turn that looks from `eye` at `target` down its own -Z, its +Y as
/// near `up` as that leaves it.
pub(crate) fn looking(eye: Vec3, target: Vec3, up: Vec3) -> Quat {
    let back = (eye - target).unit_or(vec3(0.0, 0.0, 1.0));
    // Straight up or down, any way across will do.
    let spare = if back.x.abs() < 0.9 { vec3(1.0, 0.0, 0.0) } else { vec3(0.0, 0.0, 1.0) };
    let mut right = up.cross(back);
    if right.length() < 1e-5 {
        right = spare - back * back.dot(spare);
    }
    let right = right.unit_or(spare);
    Quat::from_axes(right, back.cross(right), back)
}

/// The six sides of what a camera sees, each a plane whose inside is above 0.
pub(crate) struct Frustum([[f32; 4]; 6]);

impl Frustum {
    pub(crate) fn of(view_projection: &Mat4) -> Frustum {
        let rows: [[f32; 4]; 4] = std::array::from_fn(|i| view_projection.row(i));
        let side = |i: usize, sign: f32| {
            let p: [f32; 4] = std::array::from_fn(|k| rows[3][k] + sign * rows[i][k]);
            let length = vec3(p[0], p[1], p[2]).length().max(1e-20);
            p.map(|v| v / length)
        };
        Frustum([side(0, 1.0), side(0, -1.0), side(1, 1.0), side(1, -1.0), side(2, 1.0), side(2, -1.0)])
    }

    /// Whether any of a ball may be seen.
    pub(crate) fn sees(&self, centre: Vec3, radius: f32) -> bool {
        self.0.iter().all(|p| p[0] * centre.x + p[1] * centre.y + p[2] * centre.z + p[3] >= -radius)
    }
}

/// A colour's part as a screen has it (sRGB, 0 to 1) to how much light it
/// is.
pub(crate) fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// A packed `0xAARRGGBB` colour as light: linear red, green, blue, and alpha.
pub(crate) fn light_of(argb: i64) -> [f32; 4] {
    let part = |shift: u32| ((argb >> shift) & 0xFF) as f32 / 255.0;
    [to_linear(part(16)), to_linear(part(8)), to_linear(part(0)), part(24)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    #[test]
    fn a_pose_scales_then_turns_then_moves() {
        let quarter = Quat::round_axis(Vec3::UP, std::f32::consts::FRAC_PI_2);
        let m = Mat4::pose(vec3(1.0, 2.0, 3.0), quarter, vec3(2.0, 1.0, 1.0));
        // Along +X, twice as far, turned to -Z.
        assert!(near(m.point(vec3(1.0, 0.0, 0.0)), vec3(1.0, 2.0, 1.0)));
        assert!(near(m.turn().rotate(vec3(1.0, 0.0, 0.0)), vec3(0.0, 0.0, -1.0)));
        let back = m.inverse().expect("can be undone");
        assert!(near(back.point(vec3(1.0, 2.0, 1.0)), vec3(1.0, 0.0, 0.0)));
    }

    #[test]
    fn a_turn_out_of_a_matrix_is_the_one_put_in() {
        for (axis, angle) in [
            (vec3(1.0, 0.0, 0.0), 3.0),
            (vec3(0.0, 1.0, 0.0), 3.1),
            (vec3(0.0, 0.0, 1.0), -3.1),
            (vec3(1.0, 2.0, -0.5), 1.2),
        ] {
            let q = Quat::round_axis(axis, angle);
            let out = Mat4::pose(Vec3::ZERO, q, Vec3::ONE).turn();
            let v = vec3(0.3, -0.7, 0.2);
            assert!(near(q.rotate(v), out.rotate(v)), "{axis:?} {angle}");
        }
    }

    #[test]
    fn a_camera_looks_where_it_is_told_straight_down_too() {
        for target in [vec3(4.0, 0.0, 0.0), vec3(0.0, -3.0, 0.0), vec3(1.0, 2.0, -3.0)] {
            let q = looking(Vec3::ZERO, target, Vec3::UP);
            assert!(near(q.rotate(vec3(0.0, 0.0, -1.0)), target.unit_or(Vec3::UP)), "{target:?}");
        }
    }

    #[test]
    fn what_is_behind_a_camera_is_not_seen() {
        let p = Mat4::frustum(-1.0, 1.0, -1.0, 1.0, 0.1, 10.0);
        let f = Frustum::of(&p);
        assert!(f.sees(vec3(0.0, 0.0, -5.0), 0.1));
        assert!(!f.sees(vec3(0.0, 0.0, 5.0), 0.1));
        assert!(!f.sees(vec3(9.0, 0.0, -5.0), 0.1));
        assert!(f.sees(vec3(9.0, 0.0, -5.0), 4.0), "a large one reaches in");
    }

    #[test]
    fn colours_are_turned_into_light() {
        let [r, g, b, a] = light_of(0x80FF_8000);
        assert_eq!(r, 1.0);
        assert!((g - 0.2158).abs() < 1e-3, "{g}");
        assert_eq!(b, 0.0);
        assert!((a - 0.502).abs() < 1e-3);
    }
}
