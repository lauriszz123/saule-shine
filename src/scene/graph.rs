//! A scene: a tree of nodes, each with a place and perhaps something to
//! draw there, and the lights on them.

use std::cell::RefCell;
use std::rc::Rc;

use super::light::LightRef;
use super::material::MaterialRef;
use super::math::{Mat4, Quat, Vec3};
use super::mesh::{MeshData, next_id};

/// A node by its slot, and which of the nodes that slot has held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId {
    slot: u32,
    made: u32,
}

/// Where a thing is, from what it hangs on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pose {
    pub(crate) at: Vec3,
    pub(crate) turn: Quat,
    pub(crate) scale: Vec3,
}

impl Default for Pose {
    fn default() -> Self {
        Pose { at: Vec3::ZERO, turn: Quat::IDENTITY, scale: Vec3::ONE }
    }
}

impl Pose {
    pub(crate) fn matrix(&self) -> Mat4 {
        Mat4::pose(self.at, self.turn, self.scale)
    }
}

/// A mesh in a material: a node may have several, as a glTF one does.
#[derive(Clone)]
pub(crate) struct Part {
    pub(crate) mesh: Rc<MeshData>,
    pub(crate) material: MaterialRef,
}

pub(crate) struct NodeData {
    pub(crate) name: String,
    pub(crate) parent: Option<NodeId>,
    pub(crate) children: Vec<NodeId>,
    pub(crate) pose: Pose,
    pub(crate) parts: Vec<Part>,
    /// Drawn once at each of these, from the node, and not at the node.
    pub(crate) copies: Option<Vec<Pose>>,
    pub(crate) visible: bool,
    /// Which cameras see it, a bit a layer; its parent's where not said.
    pub(crate) layers: Option<u32>,
    /// Whether it throws a shadow; as its parent where not said.
    pub(crate) shadow: Option<bool>,
    /// Its colour multiplied by this: linear light, and alpha.
    pub(crate) tint: [f32; 4],
    /// What `parent` and all above it make of it, as of the last
    /// [`SceneData::settle`].
    pub(crate) world: Mat4,
    pub(crate) shown: bool,
    pub(crate) seen_on: u32,
    pub(crate) casts: bool,
}

impl NodeData {
    pub(crate) fn new(name: &str) -> NodeData {
        NodeData {
            name: name.to_string(),
            parent: None,
            children: Vec::new(),
            pose: Pose::default(),
            parts: Vec::new(),
            copies: None,
            visible: true,
            layers: None,
            shadow: None,
            tint: [1.0; 4],
            world: Mat4::IDENTITY,
            shown: true,
            seen_on: 1,
            casts: true,
        }
    }
}

#[derive(Default)]
struct Slot {
    made: u32,
    node: Option<NodeData>,
}

pub(crate) struct SceneData {
    pub(crate) id: u64,
    slots: Vec<Slot>,
    free: Vec<u32>,
    roots: Vec<NodeId>,
    pub(crate) lights: Vec<LightRef>,
    /// The light from everywhere: from above and from below, linear.
    pub(crate) sky: [f32; 3],
    pub(crate) ground: [f32; 3],
    /// Behind everything: straight alpha, as on a screen.
    pub(crate) background: [f32; 4],
    pub(crate) exposure: f32,
    /// Whether light past white is eased into it, or cut off there.
    pub(crate) eased: bool,
    /// Whether a node has changed since [`SceneData::settle`].
    unsettled: bool,
    /// Counts the changes to anything that casts a shadow.
    pub(crate) version: u64,
}

pub(crate) type SceneRef = Rc<RefCell<SceneData>>;

impl SceneData {
    pub(crate) fn new() -> SceneData {
        SceneData {
            id: next_id(),
            slots: Vec::new(),
            free: Vec::new(),
            roots: Vec::new(),
            lights: Vec::new(),
            sky: [0.32, 0.36, 0.42],
            ground: [0.16, 0.14, 0.12],
            background: [0.0, 0.0, 0.0, 1.0],
            exposure: 1.0,
            eased: true,
            unsettled: false,
            version: 0,
        }
    }

    pub(crate) fn add(&mut self, node: NodeData, parent: Option<NodeId>) -> NodeId {
        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push(Slot::default());
            self.slots.len() as u32 - 1
        });
        let into = &mut self.slots[slot as usize];
        into.made += 1;
        into.node = Some(NodeData { parent, ..node });
        let id = NodeId { slot, made: into.made };
        match parent {
            Some(parent) => self.expect(parent).children.push(id),
            None => self.roots.push(id),
        }
        self.unsettled = true;
        id
    }

    pub(crate) fn node(&self, id: NodeId) -> Option<&NodeData> {
        let slot = self.slots.get(id.slot as usize)?;
        slot.node.as_ref().filter(|_| slot.made == id.made)
    }

    /// The node, to be changed: everything's place is worked out again
    /// before the next view.
    pub(crate) fn node_mut(&mut self, id: NodeId) -> Option<&mut NodeData> {
        self.unsettled = true;
        let slot = self.slots.get_mut(id.slot as usize)?;
        slot.node.as_mut().filter(|_| slot.made == id.made)
    }

    /// A node known to be there: one of another's children, or its parent.
    fn expect(&mut self, id: NodeId) -> &mut NodeData {
        self.node_mut(id).expect("a node's parent and children are in its scene")
    }

    /// Take a node away, and all that hangs on it.
    pub(crate) fn remove(&mut self, id: NodeId) {
        let Some(parent) = self.node(id).map(|n| n.parent) else { return };
        self.unhook(id, parent);
        let mut gone = vec![id];
        while let Some(id) = gone.pop() {
            let slot = &mut self.slots[id.slot as usize];
            if let Some(node) = slot.node.take() {
                gone.extend(node.children);
                self.free.push(id.slot);
            }
        }
        self.unsettled = true;
    }

    fn unhook(&mut self, id: NodeId, parent: Option<NodeId>) {
        match parent {
            Some(parent) => self.expect(parent).children.retain(|&c| c != id),
            None => self.roots.retain(|&c| c != id),
        }
    }

    /// Hang `id` on `parent`, or on nothing. An error for one that hangs on
    /// `id` itself.
    pub(crate) fn hang(&mut self, id: NodeId, parent: Option<NodeId>) -> Result<(), String> {
        let mut above = parent;
        while let Some(at) = above {
            if at == id {
                return Err("a node cannot hang on itself, nor on what hangs on it".into());
            }
            above = self.node(at).and_then(|n| n.parent);
        }
        let Some(old) = self.node(id).map(|n| n.parent) else { return Ok(()) };
        self.unhook(id, old);
        match parent {
            Some(parent) => self.expect(parent).children.push(id),
            None => self.roots.push(id),
        }
        self.expect(id).parent = parent;
        Ok(())
    }

    /// The first node called `name` under `id` (it among them), or in the
    /// whole scene, nearest the top first.
    pub(crate) fn find(&self, under: Option<NodeId>, name: &str) -> Option<NodeId> {
        let mut row: Vec<NodeId> = under.map_or_else(|| self.roots.clone(), |id| vec![id]);
        while !row.is_empty() {
            let mut next = Vec::new();
            for id in row {
                let node = self.node(id)?;
                if node.name == name {
                    return Some(id);
                }
                next.extend_from_slice(&node.children);
            }
            row = next;
        }
        None
    }

    /// Work out where everything is, if anything has changed.
    pub(crate) fn settle(&mut self) {
        if !std::mem::take(&mut self.unsettled) {
            return;
        }
        self.version += 1;
        let mut todo: Vec<(NodeId, Mat4, bool, u32, bool)> =
            self.roots.iter().map(|&id| (id, Mat4::IDENTITY, true, 1, true)).collect();
        while let Some((id, above, shown, layers, casts)) = todo.pop() {
            let Some(node) = self.slots[id.slot as usize].node.as_mut() else { continue };
            node.world = above * node.pose.matrix();
            node.shown = shown && node.visible;
            node.seen_on = node.layers.unwrap_or(layers);
            node.casts = node.shadow.unwrap_or(casts);
            for &child in &node.children {
                todo.push((child, node.world, node.shown, node.seen_on, node.casts));
            }
        }
    }

    /// Every node there is.
    pub(crate) fn nodes(&self) -> impl Iterator<Item = &NodeData> {
        self.slots.iter().filter_map(|slot| slot.node.as_ref())
    }

    /// Where a node is in the world, everything above it counted.
    pub(crate) fn world(&mut self, id: NodeId) -> Option<Mat4> {
        self.settle();
        self.node(id).map(|n| n.world)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::math::vec3;

    fn at(x: f32) -> Pose {
        Pose { at: vec3(x, 0.0, 0.0), ..Pose::default() }
    }

    #[test]
    fn a_child_goes_where_its_parent_goes() {
        let mut s = SceneData::new();
        let a = s.add(NodeData::new("a"), None);
        let b = s.add(NodeData::new("b"), Some(a));
        s.node_mut(a).unwrap().pose = at(1.0);
        s.node_mut(b).unwrap().pose = at(2.0);
        assert_eq!(s.world(b).unwrap().column(3).x, 3.0);
        s.hang(b, None).unwrap();
        assert_eq!(s.world(b).unwrap().column(3).x, 2.0);
        s.hang(a, Some(b)).unwrap();
        assert!(s.hang(b, Some(a)).is_err(), "a ring of nodes");
        assert!(s.hang(b, Some(b)).is_err());
    }

    #[test]
    fn a_removed_node_is_gone_with_all_on_it_and_its_place_is_another_s() {
        let mut s = SceneData::new();
        let a = s.add(NodeData::new("a"), None);
        let b = s.add(NodeData::new("b"), Some(a));
        assert_eq!(s.find(None, "b"), Some(b));
        s.remove(a);
        assert!(s.node(a).is_none() && s.node(b).is_none());
        let c = s.add(NodeData::new("c"), None);
        assert!(s.node(c).is_some());
        assert!(s.node(a).is_none() && s.node(b).is_none(), "an old name for a new node");
        s.remove(b);
        assert!(s.node(c).is_some());
    }

    #[test]
    fn what_a_node_does_not_say_is_its_parent_s() {
        let mut s = SceneData::new();
        let a = s.add(NodeData::new("a"), None);
        let b = s.add(NodeData::new("b"), Some(a));
        let c = s.add(NodeData::new("c"), Some(b));
        s.node_mut(a).unwrap().layers = Some(2);
        s.node_mut(b).unwrap().visible = false;
        s.node_mut(c).unwrap().layers = Some(4);
        s.settle();
        assert_eq!(s.node(b).unwrap().seen_on, 2);
        assert_eq!(s.node(c).unwrap().seen_on, 4);
        assert!(!s.node(c).unwrap().shown && s.node(a).unwrap().shown);
    }
}
