//! The screen, through DRM/KMS: the kernel's interface to the display
//! controller, which every Linux graphics driver provides (i915 on the
//! netbook, bochs in QEMU, simpledrm on whatever the firmware set up).
//!
//! Two "dumb buffers" — plain memory the controller can show — take turns:
//! a frame is copied into the one not on screen, then a page flip makes it
//! the one on screen at the next vertical blank. The flip is what keeps the
//! picture from tearing, and its completion event is what paces the next
//! frame to the display. A driver that cannot flip gets the frame copied
//! into the one buffer it shows instead.
//!
//! What the hardware can do beyond that — a cursor it moves by itself — is
//! used when the driver offers it (see [`Display::set_cursor_image`]).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::raw::c_ulong;
use std::ptr::NonNull;

use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice, Mode,
    ModeTypeFlags, PageFlipFlags,
};

/// An open `/dev/dri/cardN`.
struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl ControlDevice for Card {}

/// A dumb buffer, mapped into this process for as long as it lives.
struct Mapped {
    buffer: DumbBuffer,
    ptr: NonNull<u8>,
    len: usize,
}

/// `DRM_IOCTL_MODE_MAP_DUMB`: `_IOWR('d', 0xB3, struct drm_mode_map_dumb)`.
const DRM_IOCTL_MODE_MAP_DUMB: c_ulong = (3 << 30) | (16 << 16) | (0x64 << 8) | 0xB3;

#[repr(C)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

impl Mapped {
    fn new(card: &Card, size: (u32, u32), format: DrmFourcc) -> io::Result<Mapped> {
        let buffer = card.create_dumb_buffer(size, format, 32)?;
        // Mapped by hand rather than through `map_dumb_buffer`, whose mapping
        // borrows the buffer and so could not live beside it here.
        let mut req = MapDumb {
            handle: buffer.handle().into(),
            pad: 0,
            offset: 0,
        };
        let len = buffer.pitch() as usize * size.1 as usize;
        // Safety: MAP_DUMB fills in `offset`; mmap then maps exactly the
        // buffer's bytes from the card at that offset.
        let ptr = unsafe {
            if libc::ioctl(card.0.as_raw_fd(), DRM_IOCTL_MODE_MAP_DUMB, &mut req) != 0 {
                let err = io::Error::last_os_error();
                let _ = card.destroy_dumb_buffer(buffer);
                return Err(err);
            }
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                card.0.as_raw_fd(),
                req.offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            let _ = card.destroy_dumb_buffer(buffer);
            return Err(err);
        }
        let mut mapped = Mapped {
            buffer,
            ptr: NonNull::new(ptr.cast()).expect("mmap returned null"),
            len,
        };
        mapped.bytes().fill(0);
        Ok(mapped)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // Safety: the mapping is `len` bytes, writable, and lives as long as
        // `self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    fn pitch(&self) -> usize {
        self.buffer.pitch() as usize
    }

    fn release(self, card: &Card) {
        // Safety: unmapping what `new` mapped, once.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
        let _ = card.destroy_dumb_buffer(self.buffer);
    }
}

struct Frame {
    mem: Mapped,
    fb: framebuffer::Handle,
}

/// How long a page flip's event is waited for. One comes within a refresh,
/// 17 ms or so; one that hasn't come in this long is not coming. That
/// happens across a sleep: the machine was suspended with a flip asked
/// for, and some drivers (a virtual machine's) wake having forgotten it,
/// and the screen's mode with it. Waiting for ever would freeze whatever
/// is drawing, so the wait ends, and the next frame sets the mode again.
const FLIP_TIME: std::time::Duration = std::time::Duration::from_millis(500);

pub(super) struct Display {
    card: Card,
    crtc: crtc::Handle,
    width: usize,
    height: usize,
    /// Its size in millimetres, where the screen says.
    millimetres: Option<(usize, usize)>,
    /// Two buffers when flipping, the first of them alone when not.
    frames: Vec<Frame>,
    /// Which of `frames` is on screen.
    front: usize,
    /// Page flips work on this driver. Cleared for good on the first one
    /// that fails.
    flipping: bool,
    /// A flip was asked for and its completion event not yet read.
    flip_pending: bool,
    /// A flip's event never came: the next frame sets the screen's mode
    /// again with its buffer rather than flipping to it (see
    /// [`FLIP_TIME`]).
    reassert: bool,
    /// The hardware cursor's image, while the driver has one.
    cursor: Option<Mapped>,
    /// The screen is powered down ([`Display::set_power`]): frames are
    /// not shown, as showing one (setting the mode) would light it again.
    asleep: bool,
}

/// How long [`Display::open`] waits for a screen to draw on.
const CARD_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The side of a hardware cursor image. 64×64 is what every driver with a
/// cursor accepts.
pub(super) const CURSOR_SIZE: usize = 64;

impl Display {
    /// Open the first DRM device with a connected screen, and show black on
    /// it at the screen's preferred mode. Where there is none yet, asked
    /// again for up to [`CARD_WAIT`]: a program started early in boot can
    /// come before the chip's driver has taken the screen over from the
    /// firmware's.
    pub(super) fn open() -> Result<Display, String> {
        let since = std::time::Instant::now();
        loop {
            match Display::first() {
                Ok(display) => return Ok(display),
                Err(e) if since.elapsed() >= CARD_WAIT => return Err(e),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
            }
        }
    }

    fn first() -> Result<Display, String> {
        let mut last_error = String::from("no /dev/dri/card* device");
        for n in 0..8 {
            let path = format!("/dev/dri/card{n}");
            let file = match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    last_error = format!("{path}: {e}");
                    continue;
                }
            };
            match Display::on(Card(file)) {
                Ok(display) => return Ok(display),
                Err(e) => last_error = format!("{path}: {e}"),
            }
        }
        Err(format!("no screen to draw on ({last_error})"))
    }

    fn on(card: Card) -> Result<Display, String> {
        let res = card
            .resource_handles()
            .map_err(|e| format!("reading its resources: {e}"))?;

        // The first connected output with a mode: on a laptop, its panel.
        let conn = res
            .connectors()
            .iter()
            .filter_map(|&c| card.get_connector(c, true).ok())
            .find(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
            .ok_or("no connected screen")?;

        let mode = preferred_mode(conn.modes());

        // A CRTC that can drive it: the one already driving it (whatever the
        // firmware or fbcon set up), or else the first one its encoders allow.
        let crtc = conn
            .current_encoder()
            .and_then(|e| card.get_encoder(e).ok())
            .and_then(|e| e.crtc())
            .or_else(|| {
                conn.encoders().iter().find_map(|&e| {
                    let enc = card.get_encoder(e).ok()?;
                    res.filter_crtcs(enc.possible_crtcs()).first().copied()
                })
            })
            .ok_or("no display controller for the screen")?;

        let (w, h) = mode.size();
        let (width, height) = (w as usize, h as usize);
        // How large the screen is, where it says (a panel's EDID or VBT):
        // some say only their shape (16 by 9 mm), or nothing.
        let millimetres = conn
            .size()
            .filter(|&(wide, high)| wide >= 50 && high >= 50)
            .map(|(wide, high)| (wide as usize, high as usize));

        let mut display = Display {
            card,
            crtc,
            width,
            height,
            millimetres,
            frames: Vec::new(),
            front: 0,
            flipping: true,
            flip_pending: false,
            reassert: false,
            asleep: false,
            cursor: None,
        };
        for _ in 0..2 {
            let frame = display
                .new_frame()
                .map_err(|e| format!("allocating the screen: {e}"))?;
            display.frames.push(frame);
        }

        display
            .card
            .set_crtc(
                crtc,
                Some(display.frames[0].fb),
                (0, 0),
                &[conn.handle()],
                Some(mode),
            )
            .map_err(|e| format!("setting the {}×{} mode: {e}", width, height))?;

        if std::env::var_os("SHINE_TRACE_PRESENT").is_some() {
            eprintln!(
                "shine: drawing to the screen at {width}×{height} {} Hz ({:?})",
                mode.vrefresh(),
                mode.name()
            );
        }
        Ok(display)
    }

    fn new_frame(&self) -> io::Result<Frame> {
        let size = (self.width as u32, self.height as u32);
        let mem = Mapped::new(&self.card, size, DrmFourcc::Xrgb8888)?;
        let fb = match self.card.add_framebuffer(&mem.buffer, 24, 32) {
            Ok(fb) => fb,
            Err(e) => {
                mem.release(&self.card);
                return Err(e);
            }
        };
        Ok(Frame { mem, fb })
    }

    pub(super) fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The screen's width and height in millimetres, where it says.
    pub(super) fn millimetres(&self) -> Option<(usize, usize)> {
        self.millimetres
    }

    /// The DRM device, for GBM to allocate on (see `console::gpu`).
    pub(super) fn card(&self) -> &std::fs::File {
        &self.card.0
    }

    /// A framebuffer for a buffer the GPU drew: GEM `handle`, rows `stride`
    /// bytes apart, XRGB8888.
    pub(super) fn add_framebuffer(
        &self,
        handle: u32,
        stride: u32,
        width: u32,
        height: u32,
    ) -> io::Result<framebuffer::Handle> {
        let buffer = GemBuffer {
            handle,
            stride,
            size: (width, height),
        };
        self.card.add_framebuffer(&buffer, 24, 32)
    }

    /// Power the screen down (DPMS off: the panel and its light off, by
    /// the driver's own sequence) or up again. True when the driver took
    /// it. Woken, the next frame sets the mode again, so that it shows
    /// whatever the driver did on the way down.
    pub(super) fn set_power(&mut self, on: bool) -> bool {
        if on != self.asleep {
            return true;
        }
        self.wait_for_flip();
        // DRM_MODE_DPMS_ON and DRM_MODE_DPMS_OFF.
        let value = if on { 0 } else { 3 };
        // Every connector, not only up to the first that takes it.
        let mut done = false;
        for connector in self.connectors() {
            done |= self.set_connector_property(connector, "DPMS", value);
        }
        if done {
            self.asleep = !on;
            if on {
                self.reassert = true;
            }
        }
        done
    }

    /// The connectors showing this display's CRTC.
    fn connectors(&self) -> Vec<connector::Handle> {
        let Ok(handles) = self.card.resource_handles() else {
            return Vec::new();
        };
        handles
            .connectors()
            .iter()
            .copied()
            .filter(|&c| {
                self.card
                    .get_connector(c, false)
                    .ok()
                    .and_then(|c| c.current_encoder())
                    .and_then(|e| self.card.get_encoder(e).ok())
                    .and_then(|e| e.crtc())
                    == Some(self.crtc)
            })
            .collect()
    }

    /// Set the connector's property called `name`; false where it has none.
    fn set_connector_property(&self, connector: connector::Handle, name: &str, value: u64) -> bool {
        let Ok(props) = self.card.get_properties(connector) else {
            return false;
        };
        let (ids, _) = props.as_props_and_values();
        for &id in ids {
            let Ok(info) = self.card.get_property(id) else {
                continue;
            };
            if info.name().to_bytes() == name.as_bytes() {
                return self.card.set_property(connector, id, value).is_ok();
            }
        }
        false
    }

    /// Show framebuffer `fb`: flipped to at the next refresh, after the
    /// flip before it has landed, as `present` shows a dumb buffer.
    pub(super) fn flip_to(&mut self, fb: framebuffer::Handle) {
        if self.asleep {
            return;
        }
        self.wait_for_flip();
        if self.reasserted(fb) {
            return;
        }
        if self.flipping {
            match self.card.page_flip(self.crtc, fb, PageFlipFlags::EVENT, None) {
                Ok(()) => {
                    self.flip_pending = true;
                    return;
                }
                Err(_) => self.flipping = false,
            }
        }
        let _ = self.card.set_crtc_fb(self.crtc, fb);
        let _ = self.card.dirty_framebuffer(fb, &[]);
    }

    /// Show `buf` (`w`×`h`, `0x00RRGGBB`), letting `overlay` paint over it on
    /// the way — the cursor, when there is no hardware one.
    ///
    /// Waits for the previous flip to land first, so this paces the caller to
    /// the display's refresh rate when frames come faster than that.
    pub(super) fn present(
        &mut self,
        buf: &[u32],
        w: usize,
        h: usize,
        turns: u8,
        overlay: impl FnOnce(&mut [u8], usize, usize, usize),
    ) {
        if self.asleep {
            return;
        }
        self.wait_for_flip();

        let target = if self.flipping { 1 - self.front } else { self.front };
        let (sw, sh) = (self.width, self.height);
        let frame = &mut self.frames[target];
        let pitch = frame.mem.pitch();
        let bytes = frame.mem.bytes();

        // Turned, pixel by pixel (see `turn`).
        if turns % 4 != 0 {
            super::turn::copy_turned(buf, (w, h), bytes, pitch, (sw, sh), turns);
        }
        // Row by row: the buffer's pitch may be wider than the screen, and
        // the frame Shine drew may not be the screen's size (yet).
        let cw = if turns % 4 != 0 { 0 } else { w.min(sw) };
        for y in 0..h.min(sh) {
            let src = &buf[y * w..y * w + cw];
            let dst = &mut bytes[y * pitch..y * pitch + cw * 4];
            // Safety: `[u32]` → bytes of the same memory; XRGB8888 is
            // little-endian 0x00RRGGBB, which is exactly Shine's pixel.
            let src = unsafe { std::slice::from_raw_parts(src.as_ptr().cast::<u8>(), cw * 4) };
            dst.copy_from_slice(src);
        }
        overlay(bytes, pitch, sw, sh);

        let fb = frame.fb;
        if self.reasserted(fb) {
            self.front = target;
            return;
        }
        if self.flipping {
            match self
                .card
                .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
            {
                Ok(()) => {
                    self.flip_pending = true;
                    self.front = target;
                    return;
                }
                Err(e) => {
                    if std::env::var_os("SHINE_TRACE_PRESENT").is_some() {
                        eprintln!("shine: page flips unavailable ({e}); drawing to one buffer");
                    }
                    // Draw into what is on screen from now on. This frame
                    // went into the other buffer, so show that one.
                    self.flipping = false;
                    let _ = self.card.set_crtc_fb(self.crtc, fb);
                    self.front = target;
                }
            }
        }
        // Drivers that show a copy of the buffer rather than the buffer
        // itself (simpledrm) need telling it changed.
        let _ = self.card.dirty_framebuffer(fb, &[]);
    }

    /// After a flip whose event never came, show `fb` by setting the
    /// screen's mode with it: true when that was done in place of a flip.
    fn reasserted(&mut self, fb: framebuffer::Handle) -> bool {
        if !self.reassert {
            return false;
        }
        self.reassert = false;
        let _ = self.card.set_crtc_fb(self.crtc, fb);
        let _ = self.card.dirty_framebuffer(fb, &[]);
        true
    }

    /// Whether the card has an event to read within [`FLIP_TIME`].
    fn event_due(&self) -> bool {
        let mut poll = libc::pollfd {
            fd: self.card.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Safety: one valid pollfd, for the length of the call.
        unsafe { libc::poll(&mut poll, 1, FLIP_TIME.as_millis() as libc::c_int) > 0 }
    }

    /// Block until the last page flip has happened, or plainly isn't going
    /// to.
    fn wait_for_flip(&mut self) {
        while self.flip_pending {
            if !self.event_due() {
                self.flip_pending = false;
                self.reassert = true;
                return;
            }
            match self.card.receive_events() {
                Ok(events) => {
                    for event in events {
                        if let drm::control::Event::PageFlip(_) = event {
                            self.flip_pending = false;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => self.flip_pending = false,
            }
        }
    }

    /// Show `image` (`CURSOR_SIZE`² ARGB) as the hardware cursor. `false`
    /// when the driver has no hardware cursor, and the cursor must be drawn
    /// into the frames instead.
    pub(super) fn set_cursor_image(&mut self, image: &[u32]) -> bool {
        if self.cursor.is_none() {
            let size = (CURSOR_SIZE as u32, CURSOR_SIZE as u32);
            match Mapped::new(&self.card, size, DrmFourcc::Argb8888) {
                Ok(mem) => self.cursor = Some(mem),
                Err(_) => return false,
            }
        }
        let mem = self.cursor.as_mut().expect("just made");
        let pitch = mem.pitch();
        let bytes = mem.bytes();
        for (y, row) in image.chunks(CURSOR_SIZE).enumerate() {
            for (x, px) in row.iter().enumerate() {
                let at = y * pitch + x * 4;
                bytes[at..at + 4].copy_from_slice(&px.to_le_bytes());
            }
        }
        #[allow(deprecated)]
        let shown = self
            .card
            .set_cursor(self.crtc, Some(&mem.buffer))
            .is_ok();
        if !shown && let Some(mem) = self.cursor.take() {
            mem.release(&self.card);
        }
        shown
    }

    /// Hide the hardware cursor.
    pub(super) fn hide_cursor(&mut self) {
        #[allow(deprecated)]
        let _ = self.card.set_cursor::<DumbBuffer>(self.crtc, None);
    }

    /// Put the hardware cursor image's top-left corner at `(x, y)`.
    pub(super) fn move_cursor(&mut self, x: i32, y: i32) {
        #[allow(deprecated)]
        let _ = self.card.move_cursor(self.crtc, (x, y));
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.wait_for_flip();
        self.hide_cursor();
        if let Some(mem) = self.cursor.take() {
            mem.release(&self.card);
        }
        for frame in self.frames.drain(..) {
            let _ = self.card.destroy_framebuffer(frame.fb);
            frame.mem.release(&self.card);
        }
        // Closing the card gives the screen back: the kernel restores its
        // own console (fbdev emulation) when the last user lets go.
    }
}

trait SetCrtcFb {
    fn set_crtc_fb(&self, crtc: crtc::Handle, fb: framebuffer::Handle) -> io::Result<()>;
}

impl SetCrtcFb for Card {
    /// Point an already-set-up CRTC at another framebuffer, keeping its mode
    /// and outputs.
    fn set_crtc_fb(&self, crtc: crtc::Handle, fb: framebuffer::Handle) -> io::Result<()> {
        let info = self.get_crtc(crtc)?;
        let conns: Vec<connector::Handle> = self
            .resource_handles()?
            .connectors()
            .iter()
            .copied()
            .filter(|&c| {
                self.get_connector(c, false)
                    .ok()
                    .and_then(|c| c.current_encoder())
                    .and_then(|e| self.get_encoder(e).ok())
                    .and_then(|e| e.crtc())
                    == Some(crtc)
            })
            .collect();
        self.set_crtc(crtc, Some(fb), (0, 0), &conns, info.mode())
    }
}

/// The mode to use: one given on the kernel command line (`video=…`) when
/// there is one, otherwise the one the screen says it prefers — a panel's
/// native resolution — or failing that the first (largest) one it lists.
///
/// The command line wins because whoever wrote it knows better than the
/// screen: QEMU's virtual GPU reports the size of the window it is shown in
/// as its preferred mode, so the netbook profile pins the netbook's 1024x600
/// with `video=Virtual-1:1024x600`, and the window follows the screen
/// instead of the other way round.
fn preferred_mode(modes: &[Mode]) -> Mode {
    let has = |flag: ModeTypeFlags| modes.iter().find(|m| m.mode_type().contains(flag));
    has(ModeTypeFlags::USERDEF)
        .or_else(|| has(ModeTypeFlags::PREFERRED))
        .unwrap_or(&modes[0])
        .to_owned()
}

/// A buffer the GPU allocated (a GBM buffer), as DRM takes one to make a
/// framebuffer of it.
struct GemBuffer {
    handle: u32,
    stride: u32,
    size: (u32, u32),
}

impl Buffer for GemBuffer {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn format(&self) -> DrmFourcc {
        DrmFourcc::Xrgb8888
    }

    fn pitch(&self) -> u32 {
        self.stride
    }

    fn handle(&self) -> drm::buffer::Handle {
        drm::buffer::Handle::from(
            std::num::NonZeroU32::new(self.handle).expect("GEM handles are never 0"),
        )
    }
}
