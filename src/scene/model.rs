//! Models from glTF files (`.glb`, or `.gltf` with its files beside it):
//! the tree of nodes with its names, meshes, materials and textures.
//!
//! Left out: animations, skins and morph targets, the file's own cameras
//! and lights, colours a corner, and points and lines.

use std::cell::{OnceCell, RefCell};
use std::path::Path;
use std::rc::Rc;

use gltf::buffer::Source as BufferSource;
use gltf::image::Source as ImageSource;
use gltf::material::AlphaMode;
use gltf::mesh::Mode;

use super::graph::{NodeData, NodeId, Part, Pose, SceneData};
use super::material::{MaterialData, MaterialRef, TextureData, Through};
use super::math::{Quat, Vec3};
use super::mesh::MeshData;

struct Reading<'a> {
    /// The folder the file is in: what others it names are found from.
    beside: &'a Path,
    buffers: Vec<Vec<u8>>,
    /// By the file's own numbers, each made once however often it is used.
    meshes: Vec<OnceCell<Vec<Part>>>,
    materials: Vec<OnceCell<MaterialRef>>,
    /// A material for what names none.
    plain: MaterialRef,
    images: Vec<OnceCell<Rc<TextureData>>>,
}

/// Read the model at `path` into `scene`, all of it under one new node,
/// which is named after the file.
pub(crate) fn load(scene: &mut SceneData, path: &str) -> Result<NodeId, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let file = Path::new(path);
    let name = file.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    read(scene, &bytes, file.parent().unwrap_or(Path::new("")), &name).map_err(|e| format!("{path}: {e}"))
}

pub(crate) fn read(scene: &mut SceneData, bytes: &[u8], beside: &Path, name: &str) -> Result<NodeId, String> {
    let gltf::Gltf { document, blob } = gltf::Gltf::from_slice(bytes).map_err(|e| e.to_string())?;
    let mut blob = blob;
    let buffers = document
        .buffers()
        .map(|b| {
            let bytes = match b.source() {
                BufferSource::Bin => blob.take().ok_or("it has no data of its own")?,
                BufferSource::Uri(uri) => fetch(uri, beside)?,
            };
            if bytes.len() < b.length() {
                return Err(format!("buffer {} is cut short", b.index()));
            }
            Ok(bytes)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let empty = |n: usize| (0..n).map(|_| ()).collect::<Vec<()>>();
    let reading = Reading {
        beside,
        buffers,
        meshes: empty(document.meshes().len()).iter().map(|()| OnceCell::new()).collect(),
        materials: empty(document.materials().len()).iter().map(|()| OnceCell::new()).collect(),
        plain: Rc::new(RefCell::new(MaterialData { roughness: 1.0, metalness: 1.0, ..MaterialData::default() })),
        images: empty(document.images().len()).iter().map(|()| OnceCell::new()).collect(),
    };
    let top = document
        .default_scene()
        .or_else(|| document.scenes().next())
        .ok_or("there is no scene in it")?;
    // All read before any of it is in the scene: a file with a mistake in
    // it leaves nothing behind.
    for mesh in document.meshes() {
        reading.parts(&mesh)?;
    }
    let root = scene.add(NodeData::new(name), None);
    let mut todo: Vec<(gltf::Node, NodeId)> = top.nodes().map(|n| (n, root)).collect();
    // Last in, first out: turned round so that children keep their order.
    todo.reverse();
    while let Some((node, parent)) = todo.pop() {
        let (at, turn, scale) = node.transform().decomposed();
        let mut data = NodeData::new(node.name().unwrap_or(""));
        data.pose = Pose {
            at: Vec3::from(at),
            turn: Quat::new(turn[0], turn[1], turn[2], turn[3]),
            scale: Vec3::from(scale),
        };
        if let Some(mesh) = node.mesh() {
            data.parts = reading.parts(&mesh)?;
        }
        let id = scene.add(data, Some(parent));
        let children: Vec<_> = node.children().map(|c| (c, id)).collect();
        todo.extend(children.into_iter().rev());
    }
    Ok(root)
}

/// What `uri` names: bytes written out in it, or a file beside the model.
fn fetch(uri: &str, beside: &Path) -> Result<Vec<u8>, String> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (_, data) = rest.split_once(";base64,").ok_or("data in a form not known")?;
        return crate::image::from_base64(data);
    }
    let path = beside.join(unescaped(uri));
    std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

/// A file's name as an address has it, `%20` for a space.
fn unescaped(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = uri.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Reading<'_> {
    fn parts(&self, mesh: &gltf::Mesh) -> Result<Vec<Part>, String> {
        let kept = &self.meshes[mesh.index()];
        if let Some(parts) = kept.get() {
            return Ok(parts.clone());
        }
        let mut parts = Vec::new();
        for primitive in mesh.primitives() {
            let reader = primitive.reader(|b| self.buffers.get(b.index()).map(Vec::as_slice));
            let Some(positions) = reader.read_positions() else { continue };
            let positions: Vec<f32> = positions.flatten().collect();
            let count = positions.len() as u32 / 3;
            let listed: Vec<u32> =
                reader.read_indices().map_or_else(|| (0..count).collect(), |i| i.into_u32().collect());
            let indices: Vec<u32> = match primitive.mode() {
                Mode::Triangles => listed,
                // Every other triangle of a strip goes the other way round.
                Mode::TriangleStrip => listed
                    .windows(3)
                    .enumerate()
                    .flat_map(|(i, t)| if i % 2 == 0 { [t[0], t[1], t[2]] } else { [t[1], t[0], t[2]] })
                    .collect(),
                Mode::TriangleFan => {
                    listed.windows(2).skip(1).flat_map(|t| [listed[0], t[0], t[1]]).collect()
                }
                _ => continue,
            };
            let normals: Vec<f32> = reader.read_normals().map_or_else(Vec::new, |n| n.flatten().collect());
            let uvs: Vec<f32> =
                reader.read_tex_coords(0).map_or_else(Vec::new, |t| t.into_f32().flatten().collect());
            if indices.is_empty() {
                continue;
            }
            let data = MeshData::from_lists(&positions, &normals, &uvs, &indices)
                .map_err(|e| format!("mesh {}: {e}", mesh.name().unwrap_or("with no name")))?;
            parts.push(Part { mesh: Rc::new(data), material: self.material(&primitive.material())? });
        }
        Ok(kept.get_or_init(|| parts).clone())
    }

    fn material(&self, m: &gltf::Material) -> Result<MaterialRef, String> {
        let Some(index) = m.index() else { return Ok(Rc::clone(&self.plain)) };
        let kept = &self.materials[index];
        if let Some(material) = kept.get() {
            return Ok(Rc::clone(material));
        }
        let pbr = m.pbr_metallic_roughness();
        let picture = |t: Option<gltf::Texture>| t.map(|t| self.image(&t)).transpose();
        let base = pbr.base_color_texture();
        // One size for all of a material's textures: its colour's.
        let uv_scale = base
            .as_ref()
            .and_then(|b| b.texture_transform())
            .map_or((1.0, 1.0), |t| (t.scale()[0], t.scale()[1]));
        let strength = m.emissive_strength().unwrap_or(1.0);
        let rough_metal = pbr.metallic_roughness_texture().map(|t| t.texture());
        let occlusion = m.occlusion_texture();
        // How open a surface is to the light around it is only read where
        // it is in the same picture as roughness, as it nearly always is.
        let together = |o: &gltf::material::OcclusionTexture| {
            rough_metal.as_ref().is_some_and(|r| r.source().index() == o.texture().source().index())
        };
        let data = MaterialData {
            name: m.name().unwrap_or("").to_string(),
            colour: pbr.base_color_factor(),
            roughness: pbr.roughness_factor(),
            metalness: pbr.metallic_factor(),
            glow: m.emissive_factor().map(|c| c * strength),
            texture: picture(base.map(|t| t.texture()))?,
            live: None,
            glow_texture: picture(m.emissive_texture().map(|t| t.texture()))?,
            normal_strength: m.normal_texture().map_or(1.0, |n| n.scale()),
            normal_texture: picture(m.normal_texture().map(|t| t.texture()))?,
            occlusion: occlusion.filter(together).map_or(0.0, |o| o.strength()),
            rough_metal_texture: picture(rough_metal)?,
            uv_scale,
            through: match m.alpha_mode() {
                AlphaMode::Opaque => Through::Solid,
                AlphaMode::Mask => Through::Holes(m.alpha_cutoff().unwrap_or(0.5)),
                AlphaMode::Blend => Through::Mixed,
            },
            unlit: m.unlit(),
            two_sided: m.double_sided(),
        };
        Ok(Rc::clone(kept.get_or_init(|| Rc::new(RefCell::new(data)))))
    }

    fn image(&self, texture: &gltf::Texture) -> Result<Rc<TextureData>, String> {
        let source = texture.source();
        let kept = &self.images[source.index()];
        if let Some(image) = kept.get() {
            return Ok(Rc::clone(image));
        }
        let name = source.name().unwrap_or("a picture in it").to_string();
        let fetched;
        let bytes = match source.source() {
            ImageSource::View { view, .. } => self
                .buffers
                .get(view.buffer().index())
                .and_then(|b| b.get(view.offset()..view.offset() + view.length()))
                .ok_or_else(|| format!("{name} is cut short"))?,
            ImageSource::Uri { uri, .. } => {
                fetched = fetch(uri, self.beside)?;
                &fetched
            }
        };
        let data = TextureData::of(&crate::image::decode(bytes, &name)?);
        data.repeat.set(texture.sampler().wrap_s() != gltf::texture::WrappingMode::ClampToEdge);
        data.smooth.set(texture.sampler().mag_filter() != Some(gltf::texture::MagFilter::Nearest));
        Ok(Rc::clone(kept.get_or_init(|| Rc::new(data))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One triangle under two nodes, its data written out in the file: the
    /// least a glTF can be with a tree in it.
    fn small() -> Vec<u8> {
        let places: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let bytes: Vec<u8> = places.iter().flat_map(|v| v.to_le_bytes()).collect();
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let data: String = bytes
            .chunks(3)
            .flat_map(|c| {
                let v = u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2]);
                [18, 12, 6, 0].map(|s| LETTERS[(v >> s) as usize & 63] as char)
            })
            .collect();
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"name":"body","children":[1],"translation":[1,2,3]}},{{"name":"arm","mesh":0,"scale":[2,2,2]}}],
            "materials":[{{"name":"red","pbrMetallicRoughness":{{"baseColorFactor":[1,0,0,1],"roughnessFactor":0.25}}}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"material":0}}]}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}}],
            "bufferViews":[{{"buffer":0,"byteLength":36}}],
            "buffers":[{{"byteLength":36,"uri":"data:application/octet-stream;base64,{data}"}}]}}"#
        )
        .into_bytes()
    }

    #[test]
    fn a_model_keeps_its_tree_its_names_and_its_materials() {
        let mut scene = SceneData::new();
        let root = read(&mut scene, &small(), Path::new(""), "thing").unwrap();
        assert_eq!(scene.node(root).unwrap().name, "thing");
        let arm = scene.find(Some(root), "arm").expect("found by name");
        assert_eq!(scene.world(arm).unwrap().point(Vec3::from([1.0, 0.0, 0.0])).array(), [3.0, 2.0, 3.0]);
        let part = &scene.node(arm).unwrap().parts[0];
        assert_eq!(part.mesh.triangles(), 1);
        let material = part.material.borrow();
        assert_eq!((material.name.as_str(), material.roughness), ("red", 0.25));
    }

    #[test]
    fn a_bad_file_is_an_error_and_leaves_nothing() {
        let mut scene = SceneData::new();
        assert!(read(&mut scene, b"not a model", Path::new(""), "x").is_err());
        assert!(load(&mut scene, "/no/such/file.glb").unwrap_err().contains("/no/such/file.glb"));
        assert_eq!(scene.nodes().count(), 0);
    }

    #[test]
    fn names_are_read_as_addresses_have_them() {
        assert_eq!(unescaped("oak%20wood.png"), "oak wood.png");
        assert_eq!(unescaped("100%.png"), "100%.png");
    }
}
