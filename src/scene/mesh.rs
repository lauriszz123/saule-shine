//! Shapes: their corners and triangles, made in code or given as tables.
//! They are kept here and go to the graphics chip the first time a view
//! needs them (`draw::Meshes`).

use std::sync::atomic::{AtomicU64, Ordering};

use super::math::{Vec3, vec3};

/// Floats a corner: its place, the way its surface faces, and where on a
/// texture it is.
pub(crate) const FLOATS: usize = 8;

/// Each thing kept on the chip has a number of its own, which nothing made
/// later is given.
pub(crate) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct MeshData {
    pub(crate) id: u64,
    /// [`FLOATS`] a corner.
    pub(crate) vertices: Vec<f32>,
    /// Three a triangle, anticlockwise seen from outside.
    pub(crate) indices: Vec<u32>,
    pub(crate) least: Vec3,
    pub(crate) most: Vec3,
    /// A ball round all of it.
    pub(crate) centre: Vec3,
    pub(crate) radius: f32,
}

/// A mesh as it is put together.
#[derive(Default)]
struct Build {
    vertices: Vec<f32>,
    indices: Vec<u32>,
}

impl Build {
    fn corner(&mut self, at: Vec3, facing: Vec3, u: f32, v: f32) -> u32 {
        let index = (self.vertices.len() / FLOATS) as u32;
        self.vertices.extend_from_slice(&[at.x, at.y, at.z, facing.x, facing.y, facing.z, u, v]);
        index
    }

    /// Two triangles between four corners, anticlockwise from outside.
    fn quad(&mut self, a: u32, b: u32, c: u32, d: u32) {
        self.indices.extend_from_slice(&[a, b, c, a, c, d]);
    }

    /// A surface turned round +Y from an outline (`(radius, height, facing
    /// out, facing up)`, from the bottom up), `around` steps to a turn.
    fn turned(&mut self, outline: &[(f32, f32, f32, f32)], around: u32) {
        let first = (self.vertices.len() / FLOATS) as u32;
        // How far along the outline each point is, for the texture.
        let mut far = vec![0.0f32];
        for pair in outline.windows(2) {
            let step = (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
            far.push(far[far.len() - 1] + step);
        }
        let whole = far[far.len() - 1].max(1e-12);
        for (&(radius, height, out, up), along) in outline.iter().zip(&far) {
            for i in 0..=around {
                let turn = i as f32 / around as f32;
                let (s, c) = (turn * std::f32::consts::TAU).sin_cos();
                self.corner(
                    vec3(radius * c, height, -radius * s),
                    vec3(out * c, up, -out * s).unit_or(Vec3::UP),
                    turn,
                    1.0 - along / whole,
                );
            }
        }
        let wide = around + 1;
        for (row, pair) in outline.windows(2).enumerate() {
            for i in 0..around {
                let a = first + row as u32 * wide + i;
                let (b, c, d) = (a + 1, a + wide + 1, a + wide);
                // No triangle where the outline meets the axis.
                if pair[0].0 > 0.0 {
                    self.indices.extend_from_slice(&[a, b, c]);
                }
                if pair[1].0 > 0.0 {
                    self.indices.extend_from_slice(&[a, c, d]);
                }
            }
        }
    }

    /// A flat round, facing `up` (1) or down (-1), at `height`.
    fn disc(&mut self, radius: f32, height: f32, up: f32, around: u32) {
        let facing = vec3(0.0, up, 0.0);
        let middle = self.corner(vec3(0.0, height, 0.0), facing, 0.5, 0.5);
        for i in 0..=around {
            let (s, c) = (i as f32 / around as f32 * std::f32::consts::TAU).sin_cos();
            self.corner(vec3(radius * c, height, -radius * s), facing, 0.5 + 0.5 * c, 0.5 - 0.5 * s * up);
        }
        for i in 1..=around {
            let (a, b) = (middle + i, middle + i + 1);
            if up > 0.0 {
                self.indices.extend_from_slice(&[middle, a, b]);
            } else {
                self.indices.extend_from_slice(&[middle, b, a]);
            }
        }
    }

    fn done(self) -> MeshData {
        MeshData::of(self.vertices, self.indices)
    }
}

/// The six ways a box faces: out, across and up, `across` × `up` = `out`.
const FACES: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
    ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
    ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
    ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
    ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
    ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
    ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
];

impl MeshData {
    fn of(vertices: Vec<f32>, indices: Vec<u32>) -> MeshData {
        let (mut least, mut most) = (Vec3::ONE * f32::INFINITY, Vec3::ONE * f32::NEG_INFINITY);
        for v in vertices.chunks_exact(FLOATS) {
            let at = vec3(v[0], v[1], v[2]);
            (least, most) = (least.min(at), most.max(at));
        }
        let centre = (least + most) * 0.5;
        let radius = vertices
            .chunks_exact(FLOATS)
            .map(|v| (vec3(v[0], v[1], v[2]) - centre).length())
            .fold(0.0, f32::max);
        MeshData { id: next_id(), vertices, indices, least, most, centre, radius }
    }

    /// A box `w` × `h` × `d`, its middle at the origin.
    pub(crate) fn cuboid(w: f32, h: f32, d: f32) -> MeshData {
        let half = vec3(w, h, d) * 0.5;
        let mut b = Build::default();
        for (out, across, up) in FACES.map(|(o, a, u)| (Vec3::from(o), Vec3::from(a), Vec3::from(u))) {
            let at = |s: f32, t: f32| (out + across * s + up * t).times(half);
            let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                .map(|(s, t)| b.corner(at(s, t), out, (s + 1.0) * 0.5, (1.0 - t) * 0.5));
            b.quad(corners[0], corners[1], corners[2], corners[3]);
        }
        b.done()
    }

    /// A box with every edge and corner rounded to `radius`, in `steps`
    /// pieces a quarter turn.
    pub(crate) fn round_cuboid(w: f32, h: f32, d: f32, radius: f32, steps: u32) -> MeshData {
        let half = vec3(w, h, d) * 0.5;
        let radius = radius.min(half.x).min(half.y).min(half.z);
        if radius <= 0.0 {
            return MeshData::cuboid(w, h, d);
        }
        let inner = half - Vec3::ONE * radius;
        let mut b = Build::default();
        // Each face is a grid, close together where it curves: `steps`
        // pieces over the eighth of a turn at each end that is its half of
        // the edge, and one across the flat between.
        let half_steps = steps.div_ceil(2).max(1);
        // Along one side of a face: how much of the flat (-1 or 1) and how
        // far round the curve.
        let mut line: Vec<(f32, f32)> = Vec::new();
        for i in 0..=half_steps {
            let angle = (1.0 - i as f32 / half_steps as f32) * std::f32::consts::FRAC_PI_4;
            line.push((-1.0, -angle.tan()));
        }
        for i in 0..=half_steps {
            line.push((1.0, (i as f32 / half_steps as f32 * std::f32::consts::FRAC_PI_4).tan()));
        }
        let wide = line.len() as u32;
        for (out, across, up) in FACES.map(|(o, a, u)| (Vec3::from(o), Vec3::from(a), Vec3::from(u))) {
            let size = |axis: Vec3, of: Vec3| axis.dot(axis.times(of)).abs();
            let first = (b.vertices.len() / FLOATS) as u32;
            for &(flat_t, bend_t) in &line {
                for &(flat_s, bend_s) in &line {
                    let facing = (out + across * bend_s + up * bend_t).unit_or(out);
                    let at = (out + across * flat_s + up * flat_t).times(inner) + facing * radius;
                    let u = 0.5 + across.dot(at) / (2.0 * size(across, half));
                    let v = 0.5 - up.dot(at) / (2.0 * size(up, half));
                    b.corner(at, facing, u, v);
                }
            }
            for row in 0..wide - 1 {
                for i in 0..wide - 1 {
                    let a = first + row * wide + i;
                    b.quad(a, a + 1, a + wide + 1, a + wide);
                }
            }
        }
        b.done()
    }

    pub(crate) fn sphere(radius: f32, around: u32) -> MeshData {
        let rows = (around / 2).max(2);
        let outline: Vec<_> = (0..=rows)
            .map(|i| {
                let angle = (i as f32 / rows as f32 - 0.5) * std::f32::consts::PI;
                let (s, c) = angle.sin_cos();
                let c = if i == 0 || i == rows { 0.0 } else { c };
                (radius * c, radius * s, c, s)
            })
            .collect();
        let mut b = Build::default();
        b.turned(&outline, around);
        b.done()
    }

    /// Standing on Y, its middle at the origin; `top` its radius up there,
    /// 0 for a cone.
    pub(crate) fn cylinder(radius: f32, top: f32, height: f32, around: u32) -> MeshData {
        let half = height * 0.5;
        let mut b = Build::default();
        let (out, up) = (height, radius - top);
        b.turned(&[(radius, -half, out, up), (top, half, out, up)], around);
        if top > 0.0 {
            b.disc(top, half, 1.0, around);
        }
        if radius > 0.0 {
            b.disc(radius, -half, -1.0, around);
        }
        b.done()
    }

    /// A cylinder `height` long between two half balls, standing on Y.
    pub(crate) fn capsule(radius: f32, height: f32, around: u32) -> MeshData {
        let (half, rows) = (height * 0.5, (around / 4).max(2));
        let mut outline = Vec::new();
        for end in [-1.0f32, 1.0] {
            for i in 0..=rows {
                let from_flat = if end < 0.0 { rows - i } else { i };
                let (s, c) = (from_flat as f32 / rows as f32 * std::f32::consts::FRAC_PI_2).sin_cos();
                let c = if from_flat == rows { 0.0 } else { c };
                outline.push((radius * c, end * (half + radius * s), c, end * s));
            }
        }
        let mut b = Build::default();
        b.turned(&outline, around);
        b.done()
    }

    /// A level rectangle facing up.
    pub(crate) fn plane(w: f32, d: f32) -> MeshData {
        let mut b = Build::default();
        let corners = [(-0.5, 0.5), (0.5, 0.5), (0.5, -0.5), (-0.5, -0.5)]
            .map(|(x, z)| b.corner(vec3(x * w, 0.0, z * d), Vec3::UP, x + 0.5, z + 0.5));
        b.quad(corners[0], corners[1], corners[2], corners[3]);
        b.done()
    }

    /// From lists: three numbers a corner in `positions`, three in `normals`
    /// (none: worked out from the triangles), two in `uvs` (none: all 0), and
    /// three corners a triangle in `indices`, counted from 0 (none: each
    /// three corners are one).
    pub(crate) fn from_lists(
        positions: &[f32],
        normals: &[f32],
        uvs: &[f32],
        indices: &[u32],
    ) -> Result<MeshData, String> {
        let count = positions.len() / 3;
        if count == 0 || !positions.len().is_multiple_of(3) {
            return Err("positions must hold three numbers for each corner".into());
        }
        if !normals.is_empty() && normals.len() != count * 3 {
            return Err(format!("{count} corners need {} numbers of normals, not {}", count * 3, normals.len()));
        }
        if !uvs.is_empty() && uvs.len() != count * 2 {
            return Err(format!("{count} corners need {} numbers of uvs, not {}", count * 2, uvs.len()));
        }
        if positions.iter().chain(normals).chain(uvs).any(|v| !v.is_finite()) {
            return Err("every number must be finite".into());
        }
        let indices: Vec<u32> = if indices.is_empty() { (0..count as u32).collect() } else { indices.to_vec() };
        if !indices.len().is_multiple_of(3) {
            return Err(format!("{} indices are not three to a triangle", indices.len()));
        }
        if let Some(past) = indices.iter().find(|&&i| i as usize >= count) {
            return Err(format!("index {past} is past the {count} corners (they are counted from 0)"));
        }
        let at = |i: usize| vec3(positions[i * 3], positions[i * 3 + 1], positions[i * 3 + 2]);
        let mut facing = vec![Vec3::ZERO; count];
        if normals.is_empty() {
            // Each corner faces as the triangles round it do, by their size.
            for t in indices.chunks_exact(3) {
                let [a, b, c] = [t[0], t[1], t[2]].map(|i| i as usize);
                let out = (at(b) - at(a)).cross(at(c) - at(a));
                for i in [a, b, c] {
                    facing[i] = facing[i] + out;
                }
            }
        } else {
            for (i, n) in normals.chunks_exact(3).enumerate() {
                facing[i] = vec3(n[0], n[1], n[2]);
            }
        }
        let mut b = Build { vertices: Vec::with_capacity(count * FLOATS), indices };
        for (i, facing) in facing.into_iter().enumerate() {
            let (u, v) = if uvs.is_empty() { (0.0, 0.0) } else { (uvs[i * 2], uvs[i * 2 + 1]) };
            b.corner(at(i), facing.unit_or(Vec3::UP), u, v);
        }
        Ok(b.done())
    }

    pub(crate) fn triangles(&self) -> usize {
        self.indices.len() / 3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every triangle faces the way its corners say, none is a sliver, and
    /// the whole encloses `volume` (within a part in fifty: round shapes are
    /// made of flat pieces).
    fn sound(name: &str, mesh: &MeshData, volume: f32) {
        let at = |i: u32| {
            let v = &mesh.vertices[i as usize * FLOATS..];
            (vec3(v[0], v[1], v[2]), vec3(v[3], v[4], v[5]))
        };
        let mut six = 0.0;
        for t in mesh.indices.chunks_exact(3) {
            let [(a, na), (b, nb), (c, nc)] = [at(t[0]), at(t[1]), at(t[2])];
            let out = (b - a).cross(c - a);
            assert!(out.length() > 0.0, "{name}: a triangle with no size");
            assert!(out.dot(na + nb + nc) > 0.0, "{name}: a triangle faces inward at {a:?}");
            six += a.dot(b.cross(c));
        }
        let got = six / 6.0;
        assert!((got - volume).abs() <= volume * 0.02, "{name}: encloses {got}, not {volume}");
    }

    #[test]
    fn shapes_are_closed_and_face_outward() {
        use std::f32::consts::PI;
        sound("box", &MeshData::cuboid(1.0, 2.0, 3.0), 6.0);
        sound("sphere", &MeshData::sphere(0.5, 48), 4.0 / 3.0 * PI * 0.125);
        sound("cylinder", &MeshData::cylinder(0.5, 0.5, 2.0, 48), PI * 0.5);
        sound("cone", &MeshData::cylinder(0.5, 0.0, 3.0, 48), PI * 0.25);
        sound("capsule", &MeshData::capsule(0.5, 1.0, 48), PI * 0.25 + 4.0 / 3.0 * PI * 0.125);
        let r = 0.1f32;
        let (a, b, c) = (0.8, 1.8, 2.8);
        let round = a * b * c
            + 2.0 * r * (a * b + b * c + a * c)
            + PI * r * r * (a + b + c)
            + 4.0 / 3.0 * PI * r * r * r;
        sound("round box", &MeshData::round_cuboid(1.0, 2.0, 3.0, r, 6), round);
    }

    #[test]
    fn a_round_box_is_as_large_as_asked() {
        let m = MeshData::round_cuboid(1.0, 2.0, 3.0, 0.2, 4);
        assert!((m.most - vec3(0.5, 1.0, 1.5)).length() < 1e-5, "{:?}", m.most);
        // Rounder than it is thick: a radius no larger than half of that.
        let pill = MeshData::round_cuboid(0.2, 1.0, 1.0, 5.0, 4);
        assert!((pill.most - vec3(0.1, 0.5, 0.5)).length() < 1e-5, "{:?}", pill.most);
    }

    #[test]
    fn lists_are_checked_and_missing_normals_worked_out() {
        let flat = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let m = MeshData::from_lists(&flat, &[], &[], &[]).unwrap();
        assert_eq!(&m.vertices[3..6], &[0.0, 0.0, 1.0]);
        assert_eq!(m.triangles(), 1);
        assert!(MeshData::from_lists(&flat, &[], &[], &[0, 1, 3]).is_err());
        assert!(MeshData::from_lists(&flat, &[0.0], &[], &[]).is_err());
        assert!(MeshData::from_lists(&[0.0, 1.0], &[], &[], &[]).is_err());
    }
}
