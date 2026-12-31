//! Images whose pixels are kept outside Shine: by a library the program
//! loaded, or another process, which draws them and says when they
//! changed. A web engine is one: it draws pages into buffers of its own.
//!
//! - **Shared memory** (`Graphics.newImageFromMemory`): a file descriptor
//!   of memory holding `0xAARRGGBB` pixels, `stride` bytes a row. The
//!   image is a copy of it, brought up to date a rectangle at a time
//!   (`Image.reload`): only what changed is copied.
//! - **GPU buffers** (`Graphics.newImageFromBuffers`): dma-bufs, each a
//!   whole frame. The image's GPU copy is a texture over whichever of them
//!   holds the frame to show (`Image.showBuffer`), as a window's image in
//!   the display server is over its app's (`Renderer::show_shared_frame`):
//!   no copy at all. Only where drawing is on the GPU and the driver
//!   imports dma-bufs.
//!
//! The descriptors are the caller's; Shine keeps duplicates, so they can
//! be closed after.

use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

use super::*;

/// Memory another holder draws pixels into, mapped for reading.
pub(crate) struct Mapping {
    ptr: *mut libc::c_void,
    len: usize,
    stride: usize,
    _fd: OwnedFd,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` are what `mmap` returned and was given.
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

/// A duplicate of `fd`, which the caller still owns.
fn duplicate(fd: i64, func: &str) -> Result<OwnedFd, String> {
    if fd < 0 || fd > i32::MAX as i64 {
        return Err(format!("{func}: {fd} is not a file descriptor"));
    }
    // SAFETY: the descriptor is only borrowed for the duplication, and a
    // bad one fails it.
    unsafe { BorrowedFd::borrow_raw(fd as i32) }
        .try_clone_to_owned()
        .map_err(|e| format!("{func}: descriptor {fd}: {e}"))
}

impl Renderer {
    /// An image copied from `width` × `height` pixels in the shared memory
    /// `fd`, rows `stride` bytes apart, as they are now.
    pub(crate) fn new_image_from_memory(&mut self, fd: i64, w: i64, h: i64, stride: i64) -> Result<i64, String> {
        let func = "Graphics.newImageFromMemory";
        if stride < w * 4 {
            return Err(format!("{func}: a row of {w} pixels takes {} bytes, not {stride}", w * 4));
        }
        let handle = self.new_blank_image(w, h).map_err(|e| e.replace("Graphics.newBlankImage", func))?;
        let fd = duplicate(fd, func)?;
        let len = stride as usize * h as usize;
        // SAFETY: a read-only shared mapping of a descriptor that stays
        // open as long as the mapping (it is kept in it).
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            self.release_canvas(handle)?;
            return Err(format!("{func}: the memory can't be mapped: {}", std::io::Error::last_os_error()));
        }
        let idx = self.canvas_index(handle, func)?;
        self.outside.insert(idx, Mapping { ptr, len, stride: stride as usize, _fd: fd });
        // What is there already: it may never change again.
        self.reload_pixels(handle, 0, 0, w, h)?;
        Ok(handle)
    }

    /// Copy the `w` × `h` rectangle at `x, y` of an image's shared memory
    /// into it: what changed there since the last time.
    pub(crate) fn reload_pixels(&mut self, handle: i64, x: i64, y: i64, w: i64, h: i64) -> Result<(), String> {
        let func = "Image.reload";
        let idx = self.canvas_index(handle, func)?;
        let Some(map) = self.outside.get(&idx) else {
            return Err(format!("{func}: the image was not made from memory"));
        };
        let (ptr, len, stride) = (map.ptr as *const u8, map.len, map.stride);
        self.touch_cpu(Which::Canvas(idx));
        let surface = self.canvases[idx]
            .value
            .as_mut()
            .ok_or_else(|| format!("{func}: the image is on loan to a draw call"))?;
        let x0 = x.clamp(0, surface.w as i64) as usize;
        let y0 = y.clamp(0, surface.h as i64) as usize;
        let x1 = (x + w).clamp(0, surface.w as i64) as usize;
        let y1 = (y + h).clamp(0, surface.h as i64) as usize;
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        // SAFETY: the mapping is `len` bytes, `stride` a row, and every row
        // read lies inside it (checked below).
        let memory = unsafe { std::slice::from_raw_parts(ptr, len) };
        for row in y0..y1 {
            let start = row * stride + x0 * 4;
            let end = row * stride + x1 * 4;
            if end > memory.len() {
                break;
            }
            let into = &mut surface.buf[row * surface.w + x0..row * surface.w + x1];
            for (px, bytes) in into.iter_mut().zip(memory[start..end].chunks_exact(4)) {
                *px = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
        }
        Ok(())
    }

    /// An image shown from GPU buffers: each of `buffers` (a descriptor,
    /// its format as a DRM fourcc, its row length in bytes, where its
    /// pixels start, and its layout's modifier) a `width` × `height` frame.
    /// The first is shown until `show_buffer` says another.
    pub(crate) fn new_image_from_buffers(&mut self, w: i64, h: i64, buffers: &[[i64; 5]]) -> Result<i64, String> {
        let func = "Graphics.newImageFromBuffers";
        if self.gpu.is_none() {
            return Err(format!("{func}: not drawing on the GPU"));
        }
        if buffers.is_empty() || buffers.len() > 8 {
            return Err(format!("{func}: 1 to 8 buffers, not {}", buffers.len()));
        }
        let mut shared = Vec::with_capacity(buffers.len());
        for &[fd, fourcc, stride, offset, modifier] in buffers {
            shared.push(crate::gpu::dmabuf::DmaBuf {
                fd: duplicate(fd, func)?,
                fourcc: fourcc as u32,
                stride: stride as u32,
                offset: offset as u32,
                modifier: modifier as u64,
            });
        }
        let handle = self.new_blank_image(w, h).map_err(|e| e.replace("Graphics.newBlankImage", func))?;
        let idx = self.canvas_index(handle, func)?;
        if let Err(e) = self.show_shared_frame(idx, Some((&shared, w as usize, h as usize)), 0, true, true) {
            self.release_canvas(handle)?;
            return Err(format!("{func}: {e}"));
        }
        Ok(handle)
    }

    /// Show the frame in buffer `index` (from 0) of an image made from
    /// buffers.
    pub(crate) fn show_buffer(&mut self, handle: i64, index: i64) -> Result<(), String> {
        let func = "Image.showBuffer";
        let idx = self.canvas_index(handle, func)?;
        if index < 0 {
            return Err(format!("{func}: no buffer {index}"));
        }
        self.show_shared_frame(idx, None, index as usize, true, true)
            .map_err(|_| format!("{func}: the image was not made from buffers"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn an_image_of_shared_memory_shows_what_is_there_already() {
        // Two rows of two pixels, each row with four bytes past it.
        let mut file = std::fs::File::from(memory());
        for row in [[0xff00_0001u32, 0xff00_0002], [0xff00_0003, 0xff00_0004]] {
            for pixel in row.iter().chain(&[0]) {
                file.write_all(&pixel.to_le_bytes()).unwrap();
            }
        }
        let mut gfx = Renderer::new(8, 8);
        let handle = gfx.new_image_from_memory(file.as_raw_fd() as i64, 2, 2, 12).unwrap();
        let idx = gfx.canvas_index(handle, "test").unwrap();
        let drawn = |gfx: &Renderer| gfx.canvases[idx].value.as_ref().unwrap().buf.to_vec();
        assert_eq!(drawn(&gfx), [0xff00_0001, 0xff00_0002, 0xff00_0003, 0xff00_0004]);
    }

    fn memory() -> OwnedFd {
        use std::os::fd::FromRawFd;
        // SAFETY: a plain system call with a fixed name; its descriptor is
        // taken over at once.
        unsafe {
            let fd = libc::memfd_create(c"shine-test".as_ptr(), 0);
            assert!(fd >= 0);
            OwnedFd::from_raw_fd(fd)
        }
    }
}
