//! **Shine2D** — a Love2D-like 2D game engine for the
//! [Saule](https://github.com/lauriszz123/saule) language, built as a Saule
//! *native package*, and the reference consumer of [`saule_sdk`].
//!
//! Saule programs reach it as `shine`:
//!
//! ```text
//! import * from "shine"
//!
//! Window.create(800, 600)
//! while Window.isOpen() do
//!     Window.pollEvents()
//!     Graphics.clear(0.1, 0.1, 0.12)
//!     Graphics.circle("fill", 400.0, 300.0, 32.0)
//!     Graphics.present()
//! end
//! ```
//!
//! Nothing here is linked into the interpreter. The crate builds as a
//! `cdylib` (`saule_shine.dll` / `libsaule_shine.so` / `.dylib`) that is
//! dropped into `~/.saule/native_packages/`. That one file is the whole
//! package: its classes, every method's signature and doc comment are
//! compiled into it, and Saule reads them out of the file before it ever
//! loads it — so a program that imports it type-checks, completes and
//! documents in the editor before any of this code runs.
//!
//! All of that — the `extern "C"` shims, argument decoding, error
//! marshalling, signatures and metadata — is handled by [`saule_sdk`]. Each
//! module exposes plain safe functions annotated with `#[saule_export]`; the
//! package itself is declared with [`saule_package!`](saule_sdk::saule_package)
//! below.
//!
//! ## Building
//!
//! ```text
//! cargo build --release
//! # then copy target/release/(lib)saule_shine.{so,dylib,dll}
//! # into ~/.saule/native_packages/
//! ```
//!
//! See the README for the macOS caveat: Apple's linker can leave a release
//! build's string pool misaligned, and macOS then refuses to load it.

mod audio;
mod batch;
mod clipboard;
mod compositor;
mod event;
mod events;
mod font;
mod geom;
mod gpu;
mod graphics;
mod headless;
mod image;
mod controllers;
mod touch_controller;
mod devices;
mod displays;
mod keyboard;
mod layout;
mod mouse;
mod objects;
mod particles;
mod pointer;
mod protocol;
mod random;
mod raster;
mod record;
mod render;
mod scene;
mod state;
mod swipe;
mod timer;
mod trace;
mod window;

saule_sdk::saule_package! {
    name = "shine",
    version = "0.1.0",
    doc = "Shine2D — a Love2D-like 2D engine: a window, shapes, text, images, sprite batches, particles, sound and input.",
    classes {
        Graphics = "2D graphics: shapes, text, canvases, clipping, and transforms.",
        Keyboard = "Keyboard input: key state, per-frame press/release edges, and typed text.",
        Mouse = "Mouse input state.",
        Window = "Window management.",
        Timer = "Timing helpers.",
        Clipboard = "System clipboard: copy and paste plain text.",
        Random = "Seedable random numbers and Perlin noise — Love2D's `love.math`.",
        Audio = "Sound: load or synthesise sources and play them — Love2D's `love.audio`.",
        Compositor = "For a display server: other Shine programs' windows, as images to draw and targets for input.",
    }
    interfaces {
        Drawable = "Anything `Graphics.draw` can draw: an `Image`, a `Canvas`, a `SpriteBatch` or a `ParticleSystem`.",
    }
}

/// A global allocator that can be told to count allocations for a moment.
///
/// The renderer is meant to be allocation-free once its scratch buffers have
/// grown, and that is a property no timing benchmark can actually pin down — a
/// machine under load makes any wall-clock number arguable. Counting is exact:
/// arm the counter, draw a frame, and assert nothing was allocated.
///
/// The counters are **thread-local**, which is the part that makes the
/// measurement mean anything: the test harness runs tests in parallel, so a
/// process-wide counter measures whatever else happened to be running at the
/// same time. They are `const`-initialised `Cell`s so that reading them inside
/// the allocator cannot itself allocate and recurse.
#[cfg(test)]
mod counting_allocator {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    /// Record one allocation, if this thread is currently measuring.
    ///
    /// `try_with` rather than `with`: during thread teardown the local is gone,
    /// and an allocation then must not panic.
    fn tally() {
        let armed = ARMED.try_with(Cell::get).unwrap_or(false);
        if armed {
            let _ = COUNT.try_with(|c| c.set(c.get() + 1));
        }
    }

    pub struct Counting;

    // Safety: every method forwards to the system allocator unchanged; the
    // counter is incidental bookkeeping on the side.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            tally();
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            tally();
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    /// Run `f` with allocation counting on, and report how many it made on
    /// this thread.
    pub fn count(f: impl FnOnce()) -> usize {
        COUNT.with(|c| c.set(0));
        ARMED.with(|a| a.set(true));
        f();
        ARMED.with(|a| a.set(false));
        COUNT.with(Cell::get)
    }
}

#[cfg(test)]
#[global_allocator]
static ALLOCATOR: counting_allocator::Counting = counting_allocator::Counting;

#[cfg(test)]
mod tests {
    #[test]
    fn graphics_circle_without_window_errors() {
        // No window has been created on this test thread, so drawing must
        // fail cleanly rather than crash.
        let result = super::graphics::graphics_circle("fill".to_string(), 100.0, 120.0, 50.0, None);
        assert!(result.is_err());
    }

    #[test]
    fn window_is_open_without_window_is_false() {
        // The loop condition is false when no window exists.
        assert!(!super::window::window_is_open());
    }

    #[test]
    fn keyboard_is_down_without_window_is_false() {
        // Keyboard polling degrades gracefully without an open window.
        assert!(!super::keyboard::keyboard_is_down("space".to_string()));
    }

    #[test]
    fn keyboard_unknown_key_is_false() {
        // Unrecognised key names silently return false, never panic.
        assert!(!super::keyboard::keyboard_is_down("hyperspace".to_string()));
    }

    #[test]
    fn mouse_is_down_without_window_is_false() {
        // Mouse polling degrades gracefully without an open window.
        assert!(!super::mouse::mouse_is_down(1));
    }
}
