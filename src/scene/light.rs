//! Lights: a sun, points and spots.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use super::graph::{NodeId, SceneData};
use super::math::Vec3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    /// The same light everywhere, from the direction the light is at.
    Sun,
    /// All round from its place, out to `range`.
    Point { range: f32 },
    /// From its place in a cone, whole within `inner` and gone past
    /// `outer`: the cosines of half its width.
    Spot { range: f32, inner: f32, outer: f32 },
}

pub(crate) struct LightData {
    pub(crate) kind: Kind,
    /// Linear light on a surface facing it, a metre away but for the sun,
    /// which is as bright anywhere.
    pub(crate) colour: [f32; 3],
    pub(crate) strength: f32,
    pub(crate) at: Vec3,
    /// Which way a spot shines, or a sun: from it, a unit long.
    pub(crate) toward: Vec3,
    /// Its place and direction are from this node, not the world.
    pub(crate) on: Option<(Weak<RefCell<SceneData>>, NodeId)>,
    pub(crate) lit: bool,
    pub(crate) shadow: bool,
    /// Pixels a side of its shadow map.
    pub(crate) detail: usize,
    /// How wide a shadow's edge is, in metres.
    pub(crate) softness: f32,
}

pub(crate) type LightRef = Rc<RefCell<LightData>>;

impl LightData {
    pub(crate) fn new(kind: Kind, at: Vec3, toward: Vec3) -> LightData {
        LightData {
            kind,
            colour: [1.0; 3],
            strength: 1.0,
            at,
            toward,
            on: None,
            lit: true,
            shadow: false,
            detail: if kind == Kind::Sun { 2048 } else { 1024 },
            softness: 0.008,
        }
    }

    /// Where it is and which way it shines in `scene`, on its node or not.
    pub(crate) fn placed(&self, scene: &SceneData) -> (Vec3, Vec3) {
        match self.on.as_ref().and_then(|(_, id)| scene.node(*id)) {
            Some(node) => (node.world.point(self.at), node.world.direction(self.toward).unit_or(self.toward)),
            None => (self.at, self.toward),
        }
    }
}
