//! Drawing on the bare screen through the GPU: OpenGL on GBM.
//!
//! The renderer draws the frame into the screen's texture on the GPU (see
//! `render::mirror`); here it is drawn once more onto a GBM surface — the
//! window, on a machine with no windows — whose buffers the display
//! controller can show. After the buffers swap, the one just finished is
//! locked, given a DRM framebuffer (once per buffer) and flipped to, the way
//! the dumb buffers are flipped when the CPU draws. No pixel of the frame
//! passes through the CPU.
//!
//! GBM is Mesa's, loaded at run time like OpenGL itself: a system without it
//! (an image with no driver pack) never gets here and draws on the CPU.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;

use libloading::Library;

use drm::control::Device as _;

use super::card::Card;
use super::display::Display;
use super::spread;
use crate::displays::View;
use crate::gpu::{self, Device, OtherSurface, Part, Parts, Texture};

/// `GBM_FORMAT_XRGB8888`: the screen's own format, as the dumb buffers use.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
/// `GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING`.
const SCANOUT_AND_RENDERING: u32 = 1 | (1 << 2);

/// The few GBM entry points used, looked up in `libgbm.so.1`.
struct Gbm {
    create_device: unsafe extern "C" fn(i32) -> *mut c_void,
    device_destroy: unsafe extern "C" fn(*mut c_void),
    surface_create: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void,
    surface_destroy: unsafe extern "C" fn(*mut c_void),
    lock_front_buffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    release_buffer: unsafe extern "C" fn(*mut c_void, *mut c_void),
    bo_get_handle: unsafe extern "C" fn(*mut c_void) -> u64,
    bo_get_stride: unsafe extern "C" fn(*mut c_void) -> u32,
    _library: Library,
}

impl Gbm {
    fn load() -> Result<Gbm, String> {
        // SAFETY: loading Mesa's GBM, whose initialisers have no
        // preconditions; each symbol is GBM's documented C signature.
        unsafe {
            let library = Library::new("libgbm.so.1").map_err(|e| format!("no GBM: {e}"))?;
            macro_rules! sym {
                ($name:literal) => {
                    *library
                        .get($name)
                        .map_err(|e| format!("GBM lacks {}: {e}", String::from_utf8_lossy($name)))?
                };
            }
            Ok(Gbm {
                create_device: sym!(b"gbm_create_device"),
                device_destroy: sym!(b"gbm_device_destroy"),
                surface_create: sym!(b"gbm_surface_create"),
                surface_destroy: sym!(b"gbm_surface_destroy"),
                lock_front_buffer: sym!(b"gbm_surface_lock_front_buffer"),
                release_buffer: sym!(b"gbm_surface_release_buffer"),
                bo_get_handle: sym!(b"gbm_bo_get_handle"),
                bo_get_stride: sym!(b"gbm_bo_get_stride"),
                _library: library,
            })
        }
    }
}

pub(super) struct ConsoleGpu {
    // The device first, so the context goes before the GBM objects it was
    // made on.
    dev: Option<Rc<Device>>,
    parts: Parts,
    /// The first display's, once its mode is not the one it started with:
    /// `sheet`, which the device was made on, is that size for good.
    resized: Option<OtherSheet>,
    gbm: Rc<Gbm>,
    sheet: Sheet,
    device: GbmDevice,
}

/// A display's buffers for the GPU to draw into: a GBM surface, the window
/// on a machine with no windows.
struct Sheet {
    gbm: Rc<Gbm>,
    surface: NonNull<c_void>,
    width: usize,
    height: usize,
    /// A DRM framebuffer for each GBM buffer shown so far, by its handle:
    /// a surface has only a few buffers, which come round again.
    framebuffers: HashMap<u32, drm::control::framebuffer::Handle>,
    /// The buffer on screen, and the one waiting to be (flipped to, its
    /// flip not yet landed): each released back to GBM once the next is
    /// showing.
    shown: Option<NonNull<c_void>>,
    pending: Option<NonNull<c_void>>,
}

/// Another display's, on the same chip and drawn on by the same device.
pub(super) struct OtherSheet {
    // OpenGL's surface first: it goes before the GBM one it is over.
    window: OtherSurface,
    sheet: Sheet,
    card: Rc<Card>,
}

impl Sheet {
    /// Buffers of `width` by `height` on GBM's `device`.
    ///
    /// # Safety
    ///
    /// `device` is a live GBM device, and outlives the sheet.
    unsafe fn new(gbm: &Rc<Gbm>, device: NonNull<c_void>, (width, height): (usize, usize)) -> Option<Sheet> {
        // SAFETY: the caller's.
        let surface = unsafe {
            (gbm.surface_create)(device.as_ptr(), width as u32, height as u32, XRGB8888, SCANOUT_AND_RENDERING)
        };
        Some(Sheet {
            gbm: Rc::clone(gbm),
            surface: NonNull::new(surface)?,
            width,
            height,
            framebuffers: HashMap::new(),
            shown: None,
            pending: None,
        })
    }

    /// Put the buffer OpenGL has just finished on `display`.
    fn flip(&mut self, display: &mut Display) -> Result<(), String> {
        // SAFETY: GBM calls on this sheet's surface, after the swap gave
        // it a finished buffer.
        let buffer = unsafe { (self.gbm.lock_front_buffer)(self.surface.as_ptr()) };
        let buffer = NonNull::new(buffer).ok_or("GBM gave no finished buffer")?;
        // SAFETY: `buffer` is a live GBM buffer.
        let (handle, stride) = unsafe {
            (
                (self.gbm.bo_get_handle)(buffer.as_ptr()) as u32,
                (self.gbm.bo_get_stride)(buffer.as_ptr()),
            )
        };
        let framebuffer = match self.framebuffers.get(&handle) {
            Some(&fb) => fb,
            None => {
                let fb = display
                    .add_framebuffer(handle, stride, self.width as u32, self.height as u32)
                    .map_err(|e| format!("the screen won't show the GPU's buffer: {e}"))?;
                self.framebuffers.insert(handle, fb);
                fb
            }
        };

        // The last flip landed (the display waits for it), so the buffer
        // shown before it is free again.
        display.flip_to(framebuffer);
        if let Some(old) = self.shown.take() {
            // SAFETY: a buffer this surface gave out, no longer on screen.
            unsafe { (self.gbm.release_buffer)(self.surface.as_ptr(), old.as_ptr()) };
        }
        self.shown = self.pending.take();
        self.pending = Some(buffer);
        Ok(())
    }
}

impl Drop for OtherSheet {
    fn drop(&mut self) {
        // The kernel's hold on the buffers, which would outlast them: the
        // display shows something else by now, or nothing.
        for (_, fb) in self.sheet.framebuffers.drain() {
            let _ = self.card.destroy_framebuffer(fb);
        }
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        // SAFETY: the buffers came from this surface, and nothing uses
        // either after this: OpenGL's surface over it is gone (the sheet's
        // owners drop it first).
        unsafe {
            for buffer in [self.shown.take(), self.pending.take()].into_iter().flatten() {
                (self.gbm.release_buffer)(self.surface.as_ptr(), buffer.as_ptr());
            }
            (self.gbm.surface_destroy)(self.surface.as_ptr());
        }
    }
}

impl ConsoleGpu {
    /// OpenGL on `display`'s DRM device, at its size.
    pub(super) fn new(display: &Display) -> Result<ConsoleGpu, String> {
        if let Some(why) = gpu::turned_off() {
            return Err(why.into());
        }
        // The system's own Mesa for its chips, where it keeps one apart
        // (`SHINE_GL_DIR`): GBM and EGL both start inside.
        gpu::libraries::with_own(|| ConsoleGpu::start(display))
    }

    fn start(display: &Display) -> Result<ConsoleGpu, String> {
        let gbm = Rc::new(Gbm::load()?);
        let (width, height) = display.size();
        // SAFETY: GBM calls with the card's open descriptor, which outlives
        // the GBM device (the console drops this before the display).
        unsafe {
            let device = NonNull::new((gbm.create_device)(display.card().fd()))
                .ok_or("GBM can't use the screen's device")?;
            // Its owner from here on: it goes last, whatever fails.
            let device = GbmDevice(Rc::clone(&gbm), device);
            let sheet =
                Sheet::new(&gbm, device.1, (width, height)).ok_or("GBM can't make a screen-sized surface")?;
            let dev = Device::on_gbm(device.1, sheet.surface, width, height)?;
            Ok(ConsoleGpu { dev: Some(Rc::new(dev)), parts: Parts::default(), resized: None, gbm, sheet, device })
        }
    }

    /// Let go of a GPU that was tried and is not wanted (Mesa's software
    /// renderer): the device, then its EGL display, which would otherwise
    /// keep the driver's memory for good (see `gpu::end_display`), then
    /// GBM's surface and device (`Drop`).
    pub(super) fn give_up(mut self) {
        let display = self.dev.as_ref().map(|dev| dev.display());
        self.dev = None;
        if let Some(display) = display {
            // SAFETY: the device made on it is gone, and nothing else in
            // this process made one on this screen.
            unsafe { gpu::end_display(display) };
        }
    }

    /// The GPU, for the renderer to draw on.
    pub(super) fn device(&self) -> Option<Rc<Device>> {
        self.dev.clone()
    }

    /// Put `texture` (the screen the renderer drew) on the screen.
    pub(super) fn present(&mut self, display: &mut Display, texture: &Texture, turns: u8) -> Result<(), String> {
        let dev = self.dev.as_ref().ok_or("the GPU is gone")?;
        gpu::show(dev, texture, self.sheet.width, self.sheet.height, turns)?;
        self.sheet.flip(display)
    }

    /// Buffers for another display on the same chip.
    pub(super) fn sheet_for(&self, display: &Display) -> Result<OtherSheet, String> {
        let dev = self.dev.as_ref().ok_or("the GPU is gone")?;
        let (width, height) = display.size();
        // SAFETY: the GBM device lives as long as this, which the console
        // drops after its other displays.
        unsafe {
            let sheet =
                Sheet::new(&self.gbm, self.device.1, (width, height)).ok_or("GBM can't make a screen-sized surface")?;
            let window = dev.another_surface(sheet.surface, width, height)?;
            Ok(OtherSheet { window, sheet, card: Rc::clone(display.card()) })
        }
    }

    /// The first display's mode has changed: buffers its size.
    pub(super) fn resize(&mut self, display: &Display) -> Result<(), String> {
        let now = self.resized.as_ref().map_or(&self.sheet, |r| &r.sheet);
        if (now.width, now.height) == display.size() {
            return Ok(());
        }
        self.resized = None;
        if (self.sheet.width, self.sheet.height) != display.size() {
            self.resized = Some(self.sheet_for(display)?);
        }
        Ok(())
    }

    /// Put the part `view` of `texture` on the first display, as large as
    /// fits, turned `turns` quarter turns.
    pub(super) fn present_part(
        &mut self,
        display: &mut Display,
        texture: &Texture,
        view: View,
        turns: u8,
    ) -> Result<(), String> {
        let ConsoleGpu { dev, parts, resized, sheet, .. } = self;
        let dev = dev.as_ref().ok_or("the GPU is gone")?;
        let (window, sheet) = match resized {
            Some(OtherSheet { window, sheet, .. }) => (Some(&*window), sheet),
            None => (None, sheet),
        };
        parts.show(dev, window, texture, &placed(view, (sheet.width, sheet.height), turns))?;
        sheet.flip(display)
    }

    /// The same on another.
    pub(super) fn present_other(
        &mut self,
        other: &mut OtherSheet,
        display: &mut Display,
        texture: &Texture,
        view: View,
    ) -> Result<(), String> {
        let dev = self.dev.as_ref().ok_or("the GPU is gone")?;
        let panel = (other.sheet.width, other.sheet.height);
        self.parts.show(dev, Some(&other.window), texture, &placed(view, panel, 0))?;
        other.sheet.flip(display)
    }

    /// The part `view` of `texture` read back into `into` at the size it has
    /// on a panel `panel` big, for a display this chip does not drive: a
    /// laptop's socket on its other chip. How many pixels wide and high.
    pub(super) fn read_part(
        &mut self,
        texture: &Texture,
        view: View,
        panel: (usize, usize),
        into: &mut Vec<u32>,
    ) -> Result<(usize, usize), String> {
        let dev = self.dev.as_ref().ok_or("the GPU is gone")?;
        let fit = spread::fit(view, panel);
        let size = (fit.w, fit.h);
        self.parts.read(dev, texture, &Part { from: view, to: View::whole(size), panel: size, turns: 0 }, into)?;
        Ok(size)
    }

    /// The largest frame the chip can draw, along either side.
    pub(super) fn largest(&self) -> usize {
        use glow::HasContext;
        // SAFETY: a GL query on the device's current context.
        let most = self.dev.as_ref().map_or(0, |dev| unsafe { dev.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) });
        most.max(0) as usize
    }
}

/// Where `view` goes on a panel `panel` big that the picture is turned on.
fn placed(view: View, panel: (usize, usize), turns: u8) -> Part {
    let fit = spread::fit(view, super::turn::turned_size(panel, turns));
    // Turned a quarter, across is down. The black is as much on either
    // side, so which way round does not matter.
    let to = if turns % 2 == 1 { View { x: fit.y, y: fit.x, w: fit.h, h: fit.w } } else { fit };
    Part { from: view, to, panel, turns }
}

impl Drop for ConsoleGpu {
    fn drop(&mut self) {
        // The context goes before the surface it draws on. The renderer's
        // textures, which share it, are gone by now (the engine lets go of
        // them first), so this is the last of it, but for what was read
        // back through (`parts`) and the first display's other surface.
        self.parts = Parts::default();
        self.resized = None;
        self.dev = None;
    }
}

/// GBM's device, last of all: after the sheet made on it.
struct GbmDevice(Rc<Gbm>, NonNull<c_void>);

impl Drop for GbmDevice {
    fn drop(&mut self) {
        // SAFETY: made by this GBM; what was made on it is gone.
        unsafe { (self.0.device_destroy)(self.1.as_ptr()) };
    }
}
