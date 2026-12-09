//! Sharing textures between processes, as Linux dma-bufs: how an app inside
//! a Saule display server hands its frames over without a copy (see
//! `state::client` and `compositor`).
//!
//! The app makes a texture into an EGLImage and exports it
//! (`EGL_MESA_image_dma_buf_export`): a file descriptor, and how its pixels
//! are laid out. The server imports that (`EGL_EXT_image_dma_buf_import`)
//! as an EGLImage again and binds a texture to it
//! (`GL_OES_EGL_image`). Both textures are then the same memory on the GPU:
//! what the app draws, the server samples.
//!
//! EGL only (a context made through EGL, as every Linux one here is), and
//! only where the driver offers both extensions; [`Egl::load`] says when
//! not, and frames go through shared memory as before.

use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};

use glow::HasContext;
use glutin::context::AsRawContext;
use glutin::display::{AsRawDisplay, GlDisplay};

use super::device::Device;
use super::texture::Texture;

/// One shared buffer, as it crosses between processes.
pub(crate) struct DmaBuf {
    pub(crate) fd: OwnedFd,
    pub(crate) fourcc: u32,
    pub(crate) stride: u32,
    pub(crate) offset: u32,
    pub(crate) modifier: u64,
}

type Ptr = *const c_void;

/// The EGL calls sharing needs, looked up on a device's display.
pub(crate) struct Egl {
    display: Ptr,
    context: Ptr,
    create_image: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, *const i32) -> Ptr,
    destroy_image: unsafe extern "C" fn(Ptr, Ptr) -> u32,
    export_query: Option<unsafe extern "C" fn(Ptr, Ptr, *mut i32, *mut i32, *mut u64) -> u32>,
    export: Option<unsafe extern "C" fn(Ptr, Ptr, *mut i32, *mut i32, *mut i32) -> u32>,
    target_texture: unsafe extern "C" fn(u32, Ptr),
}

const EGL_NO_CONTEXT: Ptr = std::ptr::null();
const EGL_GL_TEXTURE_2D: u32 = 0x30B1;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;
const EGL_NONE: i32 = 0x3038;
/// `DRM_FORMAT_MOD_INVALID`: no modifier said, the driver's own layout.
const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// The same four bytes a pixel, red and blue the other way round:
/// ARGB8888 for ABGR8888, XRGB8888 for XBGR8888, and back.
///
/// Shine's textures keep a pixel's blue where GL reads red (the shaders
/// sample `.bgra`; a frame is swapped back as it is shown). So a texture
/// EGL calls ABGR8888 holds, in truth, ARGB8888, and is shared as that;
/// and a buffer shared in, of any process (Shine's or a Wayland app's), is
/// taken in under the swapped format, which puts its channels where
/// Shine's own are. A format not in the list is left as it is.
pub(crate) fn red_blue_swapped(fourcc: u32) -> u32 {
    const PAIRS: [(&[u8; 4], &[u8; 4]); 2] = [(b"AR24", b"AB24"), (b"XR24", b"XB24")];
    for (a, b) in PAIRS {
        let (a, b) = (u32::from_le_bytes(*a), u32::from_le_bytes(*b));
        if fourcc == a {
            return b;
        }
        if fourcc == b {
            return a;
        }
    }
    fourcc
}

impl Egl {
    /// The calls, if the device's display is EGL and has them. Exporting
    /// may still be missing (`can_export`): a server only needs to import.
    pub(crate) fn load(
        display: &glutin::display::Display,
        context: &glutin::context::PossiblyCurrentContext,
    ) -> Option<Egl> {
        let glutin::display::RawDisplay::Egl(raw_display) = display.raw_display() else {
            return None;
        };
        let glutin::context::RawContext::Egl(raw_context) = context.raw_context() else {
            return None;
        };
        let lookup = |name: &std::ffi::CStr| {
            let f = display.get_proc_address(name);
            (!f.is_null()).then_some(f)
        };
        // SAFETY: each pointer is the named EGL/GL entry point, transmuted
        // to its documented signature.
        unsafe {
            Some(Egl {
                display: raw_display,
                context: raw_context,
                create_image: std::mem::transmute::<Ptr, _>(
                    lookup(c"eglCreateImageKHR").or_else(|| lookup(c"eglCreateImage"))?,
                ),
                destroy_image: std::mem::transmute::<Ptr, _>(
                    lookup(c"eglDestroyImageKHR").or_else(|| lookup(c"eglDestroyImage"))?,
                ),
                export_query: lookup(c"eglExportDMABUFImageQueryMESA").map(|f| std::mem::transmute(f)),
                export: lookup(c"eglExportDMABUFImageMESA").map(|f| std::mem::transmute(f)),
                target_texture: std::mem::transmute::<Ptr, _>(
                    lookup(c"glEGLImageTargetTexture2DOES")?,
                ),
            })
        }
    }

    pub(crate) fn can_export(&self) -> bool {
        self.export_query.is_some() && self.export.is_some()
    }

    pub(crate) fn destroy(&self, image: Ptr) {
        // SAFETY: an image made on this display.
        unsafe { (self.destroy_image)(self.display, image) };
    }
}

/// Share `texture` (made on `dev`) as a dma-buf: `None` where the driver
/// can't.
pub(crate) fn export(dev: &Device, texture: &Texture) -> Option<DmaBuf> {
    let egl = dev.egl.as_ref()?;
    let (query, export) = (egl.export_query?, egl.export?);
    // SAFETY: EGL calls on this device's display and current context; the
    // texture is one of this context's, named by its GL name.
    unsafe {
        let name = texture.texture.0.get() as usize as Ptr;
        let none = [EGL_NONE];
        let image = (egl.create_image)(egl.display, egl.context, EGL_GL_TEXTURE_2D, name, none.as_ptr());
        if image.is_null() {
            return None;
        }
        let (mut fourcc, mut planes, mut modifier) = (0i32, 0i32, 0u64);
        let (mut fd, mut stride, mut offset) = (-1i32, 0i32, 0i32);
        let ok = query(egl.display, image, &mut fourcc, &mut planes, &mut modifier) != 0
            && planes == 1
            && export(egl.display, image, &mut fd, &mut stride, &mut offset) != 0
            && fd >= 0;
        // The buffer outlives the image: the fd holds it.
        egl.destroy(image);
        if !ok {
            if fd >= 0 {
                drop(OwnedFd::from_raw_fd(fd));
            }
            return None;
        }
        Some(DmaBuf {
            fd: OwnedFd::from_raw_fd(fd),
            fourcc: red_blue_swapped(fourcc as u32),
            stride: stride as u32,
            offset: offset as u32,
            modifier,
        })
    }
}

/// A texture on `dev` over a buffer another process shared, `w` × `h`.
///
/// `foreign`: a buffer not made by Shine (a web engine's, a Wayland
/// app's), whose format says what its bytes are. Taken in under the
/// swapped format, as Shine's own are, it would ask the driver to read
/// the same bytes as another format, which not every driver does (QEMU's
/// virgl keeps the buffer's own, and the picture came out with red and
/// blue swapped). So it is taken in as it is, and red and blue are put
/// where Shine's are by the texture's swizzle, where GL has one (ES 3.0,
/// GL 3.3); without, as Shine's own. A buffer of Shine's is made of a
/// texture in Shine's order and is shared as that (see `export`): the
/// swapped format is its own, nothing is read differently.
pub(crate) fn import(dev: &std::rc::Rc<Device>, buf: &DmaBuf, w: usize, h: usize, foreign: bool) -> Result<Texture, String> {
    use std::os::fd::AsRawFd;
    let egl = dev.egl.as_ref().ok_or("no EGL to import with")?;
    let swizzled = foreign && can_swizzle(&dev.gl) && red_blue_swapped(buf.fourcc) != buf.fourcc;
    let fourcc = if swizzled { buf.fourcc } else { red_blue_swapped(buf.fourcc) };
    let mut attributes = vec![
        EGL_WIDTH,
        w as i32,
        EGL_HEIGHT,
        h as i32,
        EGL_LINUX_DRM_FOURCC_EXT,
        fourcc as i32,
        EGL_DMA_BUF_PLANE0_FD_EXT,
        buf.fd.as_raw_fd(),
        EGL_DMA_BUF_PLANE0_OFFSET_EXT,
        buf.offset as i32,
        EGL_DMA_BUF_PLANE0_PITCH_EXT,
        buf.stride as i32,
    ];
    if buf.modifier != MOD_INVALID {
        attributes.extend_from_slice(&[
            EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            buf.modifier as u32 as i32,
            EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
            (buf.modifier >> 32) as u32 as i32,
        ]);
    }
    attributes.push(EGL_NONE);
    // SAFETY: EGL and GL calls on this device's display and current context;
    // the attribute list ends with EGL_NONE.
    unsafe {
        let image = (egl.create_image)(
            egl.display,
            EGL_NO_CONTEXT,
            EGL_LINUX_DMA_BUF_EXT,
            std::ptr::null(),
            attributes.as_ptr(),
        );
        if image.is_null() {
            return Err("the GPU won't take the app's buffer".into());
        }
        let gl = &dev.gl;
        let texture = gl.create_texture().map_err(|e| format!("GL texture: {e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        (egl.target_texture)(glow::TEXTURE_2D, image);
        if gl.get_error() != glow::NO_ERROR {
            gl.delete_texture(texture);
            egl.destroy(image);
            return Err("the GPU won't make a texture of the app's buffer".into());
        }
        if swizzled {
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_SWIZZLE_R, glow::BLUE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_SWIZZLE_B, glow::RED as i32);
        }
        let mut made = Texture::wrap(dev, texture, w, h, Some(image));
        made.swapped = swizzled;
        Ok(made)
    }
}

/// Whether GL can swizzle a texture's channels: OpenGL ES 3.0, OpenGL 3.3.
fn can_swizzle(gl: &glow::Context) -> bool {
    let version = gl.version();
    let at_least = if version.is_embedded { (3, 0) } else { (3, 3) };
    (version.major, version.minor) >= at_least
}

#[cfg(test)]
mod tests {
    use super::red_blue_swapped;

    #[test]
    fn red_and_blue_swap_both_ways() {
        let code = |c: &[u8; 4]| u32::from_le_bytes(*c);
        assert_eq!(red_blue_swapped(code(b"AR24")), code(b"AB24"));
        assert_eq!(red_blue_swapped(code(b"AB24")), code(b"AR24"));
        assert_eq!(red_blue_swapped(code(b"XR24")), code(b"XB24"));
        assert_eq!(red_blue_swapped(red_blue_swapped(code(b"XB24"))), code(b"XB24"));
        assert_eq!(red_blue_swapped(code(b"NV12")), code(b"NV12"));
    }
}
