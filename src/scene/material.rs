//! What a surface is made of, and the pictures laid on it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use saule_sdk::prelude::SAnyObject;

use super::mesh::next_id;
use crate::raster::Surface;

/// A picture for materials: with smaller copies of itself for far away, and
/// repeated past its edges.
pub(crate) struct TextureData {
    pub(crate) id: u64,
    pub(crate) w: usize,
    pub(crate) h: usize,
    /// Red, green, blue, alpha, a byte each, the top row first.
    pub(crate) pixels: Vec<u8>,
    /// Repeated past its edges, and not its edge kept to.
    pub(crate) repeat: Cell<bool>,
    /// Mixed between its pixels, and not the nearest one.
    pub(crate) smooth: Cell<bool>,
}

impl TextureData {
    pub(crate) fn of(surface: &Surface) -> TextureData {
        let pixels = surface
            .buf
            .iter()
            .flat_map(|px| {
                let [b, g, r, a] = px.to_le_bytes();
                [r, g, b, a]
            })
            .collect();
        TextureData {
            id: next_id(),
            w: surface.w,
            h: surface.h,
            pixels,
            repeat: Cell::new(true),
            smooth: Cell::new(true),
        }
    }
}

thread_local! {
    /// Changes to any material since the program began: a shadow kept from
    /// the frame before is only good while nothing that casts one has
    /// changed.
    static CHANGES: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn changes() -> u64 {
    CHANGES.get()
}

/// A canvas or image laid on a surface as it is when the view is drawn, kept
/// for as long as the material is.
pub(crate) struct Live {
    pub(crate) handle: i64,
    pub(crate) _kept: SAnyObject,
}

/// How a surface lets through what is behind it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Through {
    /// Not at all: its alpha means nothing.
    Solid,
    /// Where its alpha is under this, wholly; elsewhere not at all.
    Holes(f32),
    /// As much as its alpha says.
    Mixed,
}

/// The metal-roughness model, glTF's.
pub(crate) struct MaterialData {
    pub(crate) name: String,
    /// Linear light, and alpha.
    pub(crate) colour: [f32; 4],
    pub(crate) roughness: f32,
    pub(crate) metalness: f32,
    /// Linear light given off, its strength in it.
    pub(crate) glow: [f32; 3],
    pub(crate) texture: Option<Rc<TextureData>>,
    /// In place of `texture`. Either colours the glow too, where that has no
    /// texture of its own.
    pub(crate) live: Option<Live>,
    pub(crate) glow_texture: Option<Rc<TextureData>>,
    pub(crate) normal_texture: Option<Rc<TextureData>>,
    pub(crate) normal_strength: f32,
    /// Occlusion in red, roughness in green, metalness in blue.
    pub(crate) rough_metal_texture: Option<Rc<TextureData>>,
    /// How much of the texture's red counts: 0 where it holds none.
    pub(crate) occlusion: f32,
    pub(crate) uv_scale: (f32, f32),
    pub(crate) through: Through,
    /// Its colour as it is, no light on it.
    pub(crate) unlit: bool,
    /// Seen from behind too.
    pub(crate) two_sided: bool,
}

pub(crate) type MaterialRef = Rc<RefCell<MaterialData>>;

impl Default for MaterialData {
    fn default() -> Self {
        MaterialData {
            name: String::new(),
            colour: [1.0; 4],
            roughness: 0.6,
            metalness: 0.0,
            glow: [0.0; 3],
            texture: None,
            live: None,
            glow_texture: None,
            normal_texture: None,
            normal_strength: 1.0,
            rough_metal_texture: None,
            occlusion: 0.0,
            uv_scale: (1.0, 1.0),
            through: Through::Solid,
            unlit: false,
            two_sided: false,
        }
    }
}

impl MaterialData {
    /// To be called by whatever changes how much of it lets light through.
    pub(crate) fn changed() {
        CHANGES.set(CHANGES.get() + 1);
    }

    /// Drawn after what is solid, from the back forward.
    pub(crate) fn mixed(&self) -> bool {
        self.through == Through::Mixed
    }
}
