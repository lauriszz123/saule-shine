//! Drawing a 3D scene into a canvas (`crate::scene`), on whichever device
//! there is for it: the one Shine draws on; else the one the window shows
//! frames through; else one with no window, made for scenes alone, whose
//! pixels are read back into the canvas.

use std::rc::Rc;

use super::*;
use crate::gpu::{Device, Texture};
use crate::scene::camera::CameraData;
use crate::scene::draw::{Drawer, Stats};
use crate::scene::graph::SceneRef;

/// What scenes are drawn with, kept from the first one on.
pub(crate) struct Scenes {
    /// Or why there is none: tried once a window.
    drawer: Result<Drawer, String>,
    /// Where a view goes that is then read back.
    out: Option<Texture>,
    /// What went wrong with the last view drawn, if anything did.
    failed: Option<String>,
}

impl Renderer {
    /// Shine draws on `dev` from now on, and scenes with it: a device made
    /// for them alone is let go of.
    pub(super) fn scenes_follow(&mut self, dev: &Rc<Device>) {
        let elsewhere = |s: &Scenes| s.drawer.as_ref().map_or(true, |d| !Rc::ptr_eq(&d.dev, dev));
        if self.scenes.as_deref().is_some_and(elsewhere) {
            self.scenes = None;
            dev.make_current();
        }
    }

    /// The device scenes are drawn on, `showing` being the one the window
    /// shows frames through; made for them if there is neither.
    fn scene_device(&self, showing: Option<Rc<Device>>) -> Result<Rc<Device>, String> {
        if let Some(dev) = self.gpu.as_ref().map(|g| Rc::clone(&g.dev)).or(showing) {
            return Ok(dev);
        }
        #[cfg(target_os = "linux")]
        return Device::headless().map(Rc::new).map_err(|e| format!("no OpenGL for 3D: {e}"));
        #[cfg(not(target_os = "linux"))]
        Err("no OpenGL for 3D: the window has none".into())
    }

    /// Why scenes cannot be drawn, or why the last one was not; `None` where
    /// all is well.
    pub(crate) fn scene_problem(&mut self, showing: Option<Rc<Device>>) -> Option<String> {
        let scenes = self.start_scenes(showing);
        match &scenes.drawer {
            Ok(_) => scenes.failed.clone(),
            Err(why) => Some(why.clone()),
        }
    }

    /// The chip scenes are drawn on, and the most samples a pixel it takes.
    pub(crate) fn scene_chip(&mut self, showing: Option<Rc<Device>>) -> Option<(String, i64)> {
        let drawer = self.start_scenes(showing).drawer.as_ref().ok()?;
        Some((drawer.dev.description.clone(), i64::from(drawer.most_samples())))
    }

    fn start_scenes(&mut self, showing: Option<Rc<Device>>) -> &mut Scenes {
        if self.scenes.is_none() {
            let drawer = self.scene_device(showing).and_then(Drawer::new);
            if let (Err(why), true) = (&drawer, crate::gpu::tracing()) {
                eprintln!("shine: {why}");
            }
            self.scenes = Some(Box::new(Scenes { drawer, out: None, failed: None }));
        }
        self.scenes.as_deref_mut().expect("made above")
    }

    /// Draw `scene` as `camera` sees it over all of canvas `handle`.
    /// `Ok(None)` where it could not be: [`Renderer::scene_problem`] says
    /// why.
    pub(crate) fn render_scene(
        &mut self,
        scene: &SceneRef,
        camera: &CameraData,
        handle: i64,
        showing: Option<Rc<Device>>,
    ) -> Result<Option<Stats>, String> {
        let idx = self.canvas_index(handle, "Scene.render")?;
        if self.canvases[idx].value.is_none() {
            return Err("Scene.render: the canvas is on loan to a draw call".into());
        }
        self.start_scenes(showing);
        // Lifted out while it draws: it is given the renderer's textures.
        let Some(mut scenes) = self.scenes.take() else { return Ok(None) };
        let Scenes { drawer, out, failed } = &mut *scenes;
        let drawn = match drawer {
            Ok(drawer) => {
                let drawn = self.render_with(drawer, out, scene, camera, idx);
                *failed = drawn.as_ref().err().cloned();
                drawn.ok()
            }
            Err(_) => None,
        };
        self.scenes = Some(scenes);
        Ok(drawn)
    }

    fn render_with(
        &mut self,
        drawer: &mut Drawer,
        out: &mut Option<Texture>,
        scene: &SceneRef,
        camera: &CameraData,
        idx: usize,
    ) -> Result<Stats, String> {
        scene.borrow_mut().settle();
        let scene = scene.borrow();
        let here = self.gpu.as_ref().is_some_and(|g| Rc::ptr_eq(&g.dev, &drawer.dev));

        // The canvases it shows, as they are now. One released since is
        // left as it was last seen.
        for shown in Drawer::shows(&scene) {
            let Ok(source) = self.canvas_index(shown, "Scene.render") else { continue };
            if here {
                self.sync_gpu(Which::Canvas(source), false)?;
                let version = self.pixels_version(source).unwrap_or(0);
                if let Some(texture) = self.texture(Which::Canvas(source)) {
                    drawer.take_live(shown, version, texture)?;
                }
            } else {
                self.sync_cpu(Which::Canvas(source));
                if let Some(surface) = self.canvases[source].value.as_ref() {
                    drawer.take_live_pixels(shown, surface)?;
                }
            }
        }

        let into = Which::Canvas(idx);
        if here {
            self.prepare_target(into);
            self.sync_gpu(into, true)?;
            let texture = self.texture(into).ok_or("the canvas has no texture")?;
            let drawn = drawer.draw(&scene, camera, texture);
            self.touched_gpu(into);
            return drawn;
        }
        self.touch_cpu(into);
        let Some(surface) = self.canvases[idx].value.as_mut() else {
            return Err("the canvas is on loan to a draw call".into());
        };
        let texture = match out {
            Some(t) if (t.w, t.h) == (surface.w, surface.h) => t,
            _ => out.insert(Texture::new(&drawer.dev, surface.w, surface.h)?),
        };
        let stats = drawer.draw(&scene, camera, texture)?;
        texture.read(&mut surface.buf);
        Ok(stats)
    }
}
