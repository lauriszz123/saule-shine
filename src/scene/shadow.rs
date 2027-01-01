//! Where a shadow map looks: the sun's, spread over what the camera sees,
//! and a spot's, over its cone.

use super::camera::{CameraData, Edges};
use super::math::{Mat4, Quat, Vec3, looking, vec3};
use super::shaders::MOST_SUN_MAPS;

/// Texels of a map its soft edge spreads over (`past` in the shader).
const EDGE: f32 = 2.5;
/// Texels kept free round a map for the edge to reach into.
const MARGIN: f32 = 4.0;

/// A ball round something.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ball {
    pub(crate) centre: Vec3,
    pub(crate) radius: f32,
}

/// One map: what it is drawn through, and how a surface looks itself up.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Map {
    /// The world onto the map's clip space.
    pub(crate) clip: Mat4,
    /// Pixels a side in use.
    pub(crate) side: usize,
    /// The depth a surface is let off, and the steepest slope followed.
    pub(crate) slack: f32,
    pub(crate) steepest: f32,
}

impl Map {
    /// The world, counted from `eye`, onto the map as a texture `whole`
    /// pixels a side: 0 to 1 across it and in depth.
    pub(crate) fn look(&self, eye: Vec3, whole: usize) -> Mat4 {
        let used = self.side as f32 / whole as f32;
        let onto = Mat4::pose(
            vec3(0.5 * used, 0.5 * used, 0.5),
            Quat::IDENTITY,
            vec3(0.5 * used, 0.5 * used, 0.5),
        );
        onto * self.clip * Mat4::pose(eye, Quat::IDENTITY, Vec3::ONE)
    }
}

/// A ball round what the camera sees between `from` and `to` away from it.
fn slice(eye: Vec3, turn: Quat, flat: bool, e: Edges, from: f32, to: f32) -> Ball {
    let ahead = turn.rotate(vec3(0.0, 0.0, -1.0));
    let corner = e.left.abs().max(e.right.abs()).hypot(e.bottom.abs().max(e.top.abs()));
    let (far, radius) = if flat {
        ((from + to) * 0.5, corner.hypot((to - from) * 0.5))
    } else {
        let k2 = corner * corner;
        let far = ((from + to) * 0.5 * (1.0 + k2)).min(to);
        (far, (to - far).hypot(to * corner).max((far - from).hypot(from * corner)))
    };
    Ball { centre: eye + ahead * far, radius }
}

/// Rounded up to one of a few sizes, so that a map keeps its texels where
/// they are while what it covers changes a little.
fn steady(v: f32, steps: f32) -> f32 {
    ((v.max(1e-6).log2() * steps).ceil() / steps).exp2()
}

/// The sun's maps for a view: one, where its texels are as fine as the
/// shadow's edge needs over all there is to see; three otherwise, each
/// further away and coarser.
///
/// `toward`: the way the sun shines. `seen`: everything the camera sees,
/// with how far away it is, nearest and furthest. `casters`: whatever may
/// throw a shadow there.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sun_maps(
    camera: &CameraData,
    (eye, turn): (Vec3, Quat),
    edges: Edges,
    toward: Vec3,
    softness: f32,
    detail: usize,
    seen: Ball,
    (near, far): (f32, f32),
    casters: &[Ball],
) -> Vec<Map> {
    let finest = softness / EDGE;
    let texels = detail as f32 - 2.0 * MARGIN;
    let near = 1.0 / steady(1.0 / near.max(1e-4), 4.0);
    let far = steady(far, 4.0).max(near * 1.01);
    let cover = |from: f32, to: f32| {
        let ball = slice(eye, turn, camera.flat(), edges, from, to);
        if seen.radius < ball.radius { seen } else { ball }
    };
    let whole = cover(near, far);
    let mut parts = vec![whole];
    if 2.0 * whole.radius / texels > finest * 1.5 {
        parts.clear();
        // Closer together near the camera: mostly even in how much further
        // each reaches than the last.
        let split = |i: usize| {
            let t = i as f32 / MOST_SUN_MAPS as f32;
            let start = near.max(far * 0.002);
            0.75 * start * (far / start).powf(t) + 0.25 * (near + (far - near) * t)
        };
        for i in 0..MOST_SUN_MAPS {
            let from = if i == 0 { near } else { split(i) };
            parts.push(cover(from, split(i + 1)));
        }
    }
    let rotate = looking(Vec3::ZERO, toward, Vec3::UP);
    let into = Mat4::pose(Vec3::ZERO, rotate, Vec3::ONE).transposed();
    parts
        .into_iter()
        .map(|ball| {
            let radius = steady(ball.radius, 8.0);
            let texel = (2.0 * radius / texels).max(finest);
            let side = ((2.0 * radius / texel).ceil() + 2.0 * MARGIN).min(detail as f32);
            let half = side * texel * 0.5;
            let c = into.point(ball.centre);
            // Moved by whole texels only, or edges would crawl.
            let (x, y) = ((c.x / texel).round() * texel, (c.y / texel).round() * texel);
            // As near the sun as anything that may be in its way.
            let mut top = c.z + ball.radius;
            for caster in casters {
                let at = into.point(caster.centre);
                if (at.x - x).abs() < half + caster.radius && (at.y - y).abs() < half + caster.radius {
                    top = top.max(at.z + caster.radius);
                }
            }
            let bottom = c.z - ball.radius;
            let depth = (top - bottom).max(1e-4);
            // A little to spare, and in steps, for the same reason.
            let depth = steady(depth * 1.02, 4.0);
            let clip = Mat4::orthographic(x - half, x + half, y - half, y + half, -(bottom + depth), -bottom) * into;
            Map {
                clip,
                side: side as usize,
                slack: 0.05 * texel / depth + 2e-7,
                steepest: 12.0 * detail as f32 * texel / depth,
            }
        })
        .collect()
}

/// A spot's map: its cone, from its place out to `range`.
pub(crate) fn spot_map(at: Vec3, toward: Vec3, outer: f32, range: f32, softness: f32, detail: usize) -> Map {
    let half = (outer.clamp(-1.0, 1.0).acos() + 0.02).min(1.5);
    let near = (range * 0.005).max(0.001);
    let edge = half.tan() * near;
    let tan = half.tan();
    // As fine as the edge needs part of the way out: shadows widen with
    // the light, as they do.
    let side = (2.0 * tan * range * 0.4 / (softness / EDGE)).clamp(128.0, detail as f32);
    let into = Mat4::pose(at, looking(Vec3::ZERO, toward, Vec3::UP), Vec3::ONE)
        .inverse()
        .unwrap_or(Mat4::IDENTITY);
    let e = edge / near;
    Map {
        clip: Mat4::frustum(-e, e, -e, e, near, range) * into,
        side: side as usize,
        slack: 4e-7,
        steepest: 1e3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::camera::Lens;

    #[test]
    fn a_small_view_needs_one_map_and_a_large_one_three() {
        let camera = CameraData::new(Lens::Perspective { fov: 1.0 }, 0.01, 100.0);
        let edges = camera.edges(640, 360);
        let maps = |radius: f32, far: f32| {
            let seen = Ball { centre: vec3(0.0, 0.0, -far * 0.5), radius };
            sun_maps(&camera, (Vec3::ZERO, Quat::IDENTITY), edges, vec3(0.3, -1.0, 0.2), 0.008, 2048, seen, (0.05, far), &[seen])
        };
        let one = maps(0.2, 1.0);
        assert_eq!(one.len(), 1);
        assert!(one[0].side < 300, "no larger than it need be: {}", one[0].side);
        assert_eq!(maps(50.0, 100.0).len(), 3);
    }

    #[test]
    fn what_is_seen_is_on_the_map() {
        let camera = CameraData::new(Lens::Perspective { fov: 1.0 }, 0.01, 10.0);
        let edges = camera.edges(640, 360);
        let eye = vec3(3.0, 1.0, -2.0);
        let seen = Ball { centre: eye, radius: 50.0 };
        let maps = sun_maps(&camera, (eye, Quat::IDENTITY), edges, vec3(0.3, -1.0, 0.2), 0.008, 1024, seen, (0.05, 10.0), &[seen]);
        for (map, away) in maps.iter().zip([0.1, 1.5, 9.0]) {
            let p = vec3(edges.right * away * 0.99, edges.top * away * 0.99, -away);
            let q = map.look(eye, 1024).project(p);
            let used = map.side as f32 / 1024.0;
            assert!(q[0] > 0.0 && q[0] < used && q[1] > 0.0 && q[1] < used && q[2] > 0.0 && q[2] < 1.0, "{q:?}");
        }
    }
}
