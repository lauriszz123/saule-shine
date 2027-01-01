//! A graphics chip's `/dev/dri/cardN`, shared by the displays on it.
//!
//! The kernel lets one opening of a card set its screens, so every display
//! on a chip is driven through the same one, and what the kernel says of
//! them all (a frame is on the screen now) comes through it: read here, and
//! kept for the display it is about.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::time::Duration;

use drm::control::{connector, crtc, encoder, Device as ControlDevice};

pub(super) struct Card {
    pub(super) file: File,
    pub(super) number: u32,
    /// The display controllers whose last flip has landed, not yet asked
    /// about.
    landed: RefCell<Vec<crtc::Handle>>,
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl drm::Device for Card {}
impl ControlDevice for Card {}

impl Card {
    pub(super) fn open(number: u32) -> io::Result<Card> {
        let file = OpenOptions::new().read(true).write(true).open(format!("/dev/dri/card{number}"))?;
        Ok(Card { file, number, landed: RefCell::new(Vec::new()) })
    }

    pub(super) fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Have the kernel look at each of its sockets anew. What it finds is
    /// in `/sys/class/drm` after.
    pub(super) fn ask(&self) {
        for connector in self.resource_handles().iter().flat_map(|all| all.connectors()) {
            let _ = self.get_connector(*connector, true);
        }
    }

    /// Take in which flips have landed, waiting `longest` for one where
    /// none has. False when that long has passed with nothing.
    pub(super) fn hear(&self, longest: Duration) -> bool {
        let mut poll = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, for the length of the call.
        if unsafe { libc::poll(&mut poll, 1, longest.as_millis() as libc::c_int) } <= 0 {
            return false;
        }
        match self.receive_events() {
            Ok(events) => {
                for event in events {
                    if let drm::control::Event::PageFlip(flip) = event {
                        self.landed.borrow_mut().push(flip.crtc);
                    }
                }
                true
            }
            Err(e) => e.kind() == io::ErrorKind::Interrupted,
        }
    }

    /// Whether `crtc`'s flip has landed, by what was heard so far; said
    /// once.
    pub(super) fn landed(&self, crtc: crtc::Handle) -> bool {
        let mut landed = self.landed.borrow_mut();
        let before = landed.len();
        landed.retain(|&c| c != crtc);
        landed.len() != before
    }

    /// The display controller showing `connector` now, if one is.
    pub(super) fn crtc_of(&self, connector: &connector::Info) -> Option<crtc::Handle> {
        connector.current_encoder().and_then(|e| self.get_encoder(e).ok()).and_then(|e| e.crtc())
    }

    /// A display controller that can show `connector` and is none of
    /// `taken`: the one that shows it already (whatever the firmware or
    /// the kernel's console set up), or else the first that can.
    pub(super) fn crtc_for(&self, connector: &connector::Info, taken: &[crtc::Handle]) -> Option<crtc::Handle> {
        if let Some(now) = self.crtc_of(connector)
            && !taken.contains(&now)
        {
            return Some(now);
        }
        let all = self.resource_handles().ok()?;
        connector.encoders().iter().find_map(|&e: &encoder::Handle| {
            let encoder = self.get_encoder(e).ok()?;
            all.filter_crtcs(encoder.possible_crtcs()).into_iter().find(|c| !taken.contains(c))
        })
    }
}
