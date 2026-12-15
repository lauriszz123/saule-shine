//! The GL libraries a program draws with, where the system keeps a set of
//! its own: `SHINE_GL_DIR`.
//!
//! EGL and GBM are opened by name (`libEGL.so.1` by glutin, `libgbm.so.1`
//! by the console), so they are whichever the library search finds first.
//! A system may keep the Mesa it built for its chips apart from another
//! one under the same names (Saule Linux: its driver pack, beside Ubuntu's
//! Mesa that comes with the command-line tools). `SHINE_GL_DIR` names that
//! folder, and [`with_own`] makes drawing use it:
//!
//! - its libraries are opened by their whole path first, in the order they
//!   need each other (libdrm, then Mesa's, then GBM and EGL). Opening one
//!   by name later finds the one already open under that name (the loader
//!   matches the soname), and what each needs is found among them;
//! - GBM's backend (`gbm/`) and, for a Mesa older than 25, the drivers
//!   (`dri/`) are looked for there, by `GBM_BACKENDS_PATH` and
//!   `LIBGL_DRIVERS_PATH`, set only while the GPU starts and taken away
//!   again: the programs this one starts (a terminal's shell, a browser)
//!   draw with the system's own Mesa, which the folder's may not match;
//! - where its libEGL is libglvnd's, which loads each vendor's EGL by a
//!   file naming it, those files (`egl_vendor.d/`) and the platforms a
//!   vendor draws on (`egl_external_platform.d/`: NVIDIA's on GBM) are
//!   looked for there as well, the same way.
//!
//! Without `SHINE_GL_DIR`, or where the folder is not there, nothing
//! changes.

use std::ffi::{CString, OsString};
use std::path::{Path, PathBuf};
use std::sync::Once;

/// Opened in this order, those that are there: what the rest load.
const FIRST: &[&str] = &[
    "libpciaccess.so.0",
    "libdrm.so.2",
    "libdrm_intel.so.1",
    "libdrm_amdgpu.so.1",
    "libdrm_radeon.so.1",
    "libdrm_nouveau.so.2",
    "libglapi.so.0",
    "libGLdispatch.so.0",
];

/// And last, after every `libgallium*.so`.
const LAST: &[&str] = &["libgbm.so.1", "libEGL.so.1"];

/// The folder `SHINE_GL_DIR` names, when it is there.
pub(crate) fn folder() -> Option<PathBuf> {
    std::env::var_os("SHINE_GL_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

/// Run `start` (whatever starts the GPU: GBM's device, EGL's display) with
/// the folder's libraries in use, when there is a folder.
pub(crate) fn with_own<T>(start: impl FnOnce() -> T) -> T {
    let Some(folder) = folder() else {
        return start();
    };
    open_all(&folder);
    let set = [
        ("GBM_BACKENDS_PATH", folder.join("gbm")),
        ("LIBGL_DRIVERS_PATH", folder.join("dri")),
        ("__EGL_VENDOR_LIBRARY_DIRS", folder.join("egl_vendor.d")),
        ("__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS", folder.join("egl_external_platform.d")),
    ]
    .into_iter()
    .filter(|(name, path)| path.is_dir() && std::env::var_os(name).is_none())
    .map(|(name, path)| (name, path.into_os_string()))
    .collect::<Vec<(&str, OsString)>>();
    for (name, path) in &set {
        // SAFETY: set on the thread that starts the GPU, as
        // `prefer_host_gpu` does, before the driver reads it; nothing else
        // in Shine reads or writes the environment while the GPU starts.
        unsafe { std::env::set_var(name, path) };
    }
    let started = start();
    for (name, _) in &set {
        // SAFETY: as above; the driver has read it by now.
        unsafe { std::env::remove_var(name) };
    }
    started
}

/// Open the folder's libraries, once for the process.
fn open_all(folder: &Path) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for path in in_order(folder) {
            open(&path);
        }
    });
}

/// The folder's libraries that are there, in the order to open them.
fn in_order(folder: &Path) -> Vec<PathBuf> {
    let mut gallium: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("libgallium") && name.ends_with(".so"))
        })
        .collect();
    gallium.sort();
    let named = |names: &[&str]| -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| folder.join(name))
            .filter(|path| path.exists())
            .collect()
    };
    let mut all = named(FIRST);
    all.extend(gallium);
    all.extend(named(LAST));
    all
}

/// Open `path` for good, its symbols there for what is opened after it.
/// One that does not open is left to the library search, as before.
fn open(path: &Path) {
    let Ok(name) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return;
    };
    // SAFETY: a NUL-terminated path; the handle is kept open for the
    // process's life (never closed), so nothing it holds goes away.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    if handle.is_null() && crate::gpu::tracing() {
        // SAFETY: dlerror's text is valid until the next dl call.
        let why = unsafe { std::ffi::CStr::from_ptr(libc::dlerror()) };
        eprintln!("shine: {} did not open: {}", path.display(), why.to_string_lossy());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libdrm_first_then_mesa_then_gbm_and_egl() {
        let folder = std::env::temp_dir().join(format!("shine-gl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("gbm")).unwrap();
        for name in ["libEGL.so.1", "libgbm.so.1", "libgallium-26.0.8.so", "libdrm.so.2", "libdrm_intel.so.1", "libz.so.1"] {
            std::fs::write(folder.join(name), b"").unwrap();
        }
        let names: Vec<String> = in_order(&folder)
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["libdrm.so.2", "libdrm_intel.so.1", "libgallium-26.0.8.so", "libgbm.so.1", "libEGL.so.1"]
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A pack that goes through libglvnd: its dispatch opened before its
    /// libEGL, which needs it, so that it is the folder's and not another
    /// on the system.
    #[test]
    fn libglvnds_dispatch_before_its_egl() {
        let folder = std::env::temp_dir().join(format!("shine-glvnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["libEGL.so.1", "libEGL_mesa.so.0", "libGLdispatch.so.0", "libgbm.so.1", "libdrm.so.2"] {
            std::fs::write(folder.join(name), b"").unwrap();
        }
        let names: Vec<String> = in_order(&folder)
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["libdrm.so.2", "libGLdispatch.so.0", "libgbm.so.1", "libEGL.so.1"]);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
