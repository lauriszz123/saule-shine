//! Which displays are plugged in, and hearing of it when that changes.
//!
//! The kernel lists every place a display can be on every graphics chip
//! under `/sys/class/drm` (`card1-HDMI-A-1`), with whether one is there and
//! its EDID. Reading that wakes no chip that is asleep and asks the display
//! nothing: a laptop's second chip, with the HDMI socket on it, is opened
//! only once something is plugged into it.
//!
//! When one is plugged in or out, the kernel says so to whoever listens (a
//! "uevent", over a netlink socket): nothing is looked at in between, so a
//! machine at rest does not wake for it.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::edid::{self, Edid};

/// A display plugged in, or part of the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Plugged {
    /// The number of its card (`/dev/dri/card1`).
    pub card: u32,
    /// Its place on it, as the kernel names it ("HDMI-A-1").
    pub connector: String,
    pub edid: Option<Edid>,
}

impl Plugged {
    /// Which display it is: as its EDID has it, or by the place it is
    /// plugged into where it says nothing.
    pub(super) fn key(&self) -> String {
        self.edid.as_ref().map_or_else(|| self.connector.clone(), Edid::key)
    }

    /// Whether it is part of the machine: a laptop's or a tablet's panel.
    pub(super) fn built_in(&self) -> bool {
        ["eDP-", "LVDS-", "DSI-"].iter().any(|kind| self.connector.starts_with(kind))
    }
}

/// Every display there is now, by card and then by place.
pub(super) fn plugged(folder: &Path) -> Vec<Plugged> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut all: Vec<Plugged> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (card, connector) = name.strip_prefix("card")?.split_once('-')?;
            let card = card.parse().ok()?;
            let there = std::fs::read_to_string(entry.path().join("status")).ok()?;
            // Where a frame is written back to memory is no display.
            if there.trim() != "connected" || connector.starts_with("Writeback") {
                return None;
            }
            let edid = std::fs::read(entry.path().join("edid")).ok().and_then(|bytes| edid::parse(&bytes));
            Some(Plugged { card, connector: connector.to_string(), edid })
        })
        .collect();
    all.sort_by(|a, b| (a.card, &a.connector).cmp(&(b.card, &b.connector)));
    all
}

/// How soon after the kernel spoke the displays are looked at once more: a
/// display plugged in slowly says its EDID a moment after it is there, with
/// no word of its own.
const SETTLED: Duration = Duration::from_millis(1500);

pub(super) struct Watch {
    folder: PathBuf,
    socket: Option<OwnedFd>,
    /// What was there when it was last looked at.
    pub(super) seen: Vec<Plugged>,
    /// When to look once more.
    again: Option<Instant>,
    /// The kernel has spoken, in a test.
    #[cfg(test)]
    told: std::cell::Cell<bool>,
}

impl Watch {
    pub(super) fn start() -> Watch {
        let folder = PathBuf::from("/sys/class/drm");
        let seen = plugged(&folder);
        Watch {
            folder,
            socket: listen(),
            seen,
            again: None,
            #[cfg(test)]
            told: Default::default(),
        }
    }

    /// What to wait on to hear of a change.
    pub(super) fn fd(&self) -> Option<RawFd> {
        self.socket.as_ref().map(|s| s.as_raw_fd())
    }

    /// How long until the displays are to be looked at again by themselves.
    pub(super) fn due(&self, now: Instant) -> Option<Duration> {
        self.again.map(|at| at.saturating_duration_since(now))
    }

    /// Take in what the kernel said, without waiting: true where the
    /// displays are not what they were (`seen` is then what they are).
    ///
    /// Most drivers have looked at the socket by the time the kernel
    /// speaks. Some (a virtual machine's) only say that something is
    /// another way, and what `/sys` has stays as it was until somebody asks:
    /// `ask` does, where the kernel spoke and nothing there is new.
    pub(super) fn changed(&mut self, now: Instant, ask: impl FnOnce()) -> bool {
        let told = self.heard();
        let due = self.again.is_some_and(|at| now >= at);
        if told {
            self.again = Some(now + SETTLED);
        } else if due {
            self.again = None;
        } else {
            return false;
        }
        let mut there = plugged(&self.folder);
        if told && there == self.seen {
            ask();
            there = plugged(&self.folder);
        }
        if there == self.seen {
            return false;
        }
        self.seen = there;
        true
    }

    /// Read every message waiting; whether one was of a graphics chip.
    fn heard(&self) -> bool {
        #[cfg(test)]
        if self.told.take() {
            return true;
        }
        let Some(fd) = self.fd() else {
            return false;
        };
        let mut any = false;
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: reads at most `buf.len()` bytes into `buf` from a
            // descriptor this owns.
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if n < 0 {
                match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::EINTR) => continue,
                    // More was said than was kept for us: look.
                    Some(libc::ENOBUFS) => {
                        any = true;
                        continue;
                    }
                    _ => return any,
                }
            }
            if n == 0 {
                return any;
            }
            any |= of_a_display(&buf[..n as usize]);
        }
    }
}

/// Whether a uevent is of a graphics chip: its words, each ended by a zero,
/// have `SUBSYSTEM=drm` among them.
fn of_a_display(message: &[u8]) -> bool {
    message.split(|&b| b == 0).any(|word| word == b"SUBSYSTEM=drm")
}

/// A socket the kernel's uevents come to; none where it may not be had.
fn listen() -> Option<OwnedFd> {
    // SAFETY: plain socket calls; the address is a whole `sockaddr_nl`, and
    // the descriptor is owned from the moment it is there.
    unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        );
        if fd < 0 {
            return None;
        }
        let socket = OwnedFd::from_raw_fd(fd);
        let mut address: libc::sockaddr_nl = std::mem::zeroed();
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        // The kernel's own, not a device manager's.
        address.nl_groups = 1;
        let bound = libc::bind(
            fd,
            (&raw const address).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        );
        (bound == 0).then_some(socket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder as `/sys/class/drm` is, for one test.
    struct Drm(PathBuf);

    impl Drm {
        fn new(name: &str) -> Drm {
            let folder = std::env::temp_dir().join(format!("shine-drm-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(folder.join("card0")).unwrap();
            std::fs::create_dir_all(folder.join("renderD128")).unwrap();
            Drm(folder)
        }

        fn place(&self, name: &str, status: &str, edid: &[u8]) {
            let place = self.0.join(name);
            std::fs::create_dir_all(&place).unwrap();
            std::fs::write(place.join("status"), format!("{status}\n")).unwrap();
            std::fs::write(place.join("edid"), edid).unwrap();
        }

        fn watch(&self) -> Watch {
            Watch { folder: self.0.clone(), socket: None, seen: plugged(&self.0), again: None, told: Default::default() }
        }
    }

    impl Drop for Drm {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_displays_plugged_in_are_found_on_every_chip() {
        let drm = Drm::new("found");
        drm.place("card1-HDMI-A-1", "connected", &edid::tests::made("DEL", 0xA0B1, 7, "DELL U2415", ""));
        drm.place("card0-eDP-1", "connected", &[]);
        drm.place("card0-DP-1", "disconnected", &[]);
        drm.place("card0-Writeback-1", "connected", &[]);
        let all = plugged(&drm.0);
        let places: Vec<_> = all.iter().map(|p| (p.card, p.connector.as_str(), p.key(), p.built_in())).collect();
        assert_eq!(
            places,
            [(0, "eDP-1", "eDP-1".to_string(), true), (1, "HDMI-A-1", "DEL-a0b1-7".to_string(), false)]
        );
    }

    #[test]
    fn a_display_whose_edid_comes_late_is_looked_at_again() {
        let drm = Drm::new("late");
        drm.place("card0-eDP-1", "connected", &[]);
        let mut watch = drm.watch();
        let now = Instant::now();
        // Nothing said and nothing due: it is not even looked at.
        drm.place("card0-HDMI-A-1", "connected", &[]);
        assert!(!watch.changed(now, || {}));
        watch.again = Some(now);
        assert!(watch.changed(now, || {}));
        assert_eq!(watch.seen.len(), 2);
        assert_eq!(watch.due(now), None);
        // Another monitor on the same socket is another display.
        drm.place("card0-HDMI-A-1", "connected", &edid::tests::made("SAM", 1, 1, "", ""));
        watch.again = Some(now);
        assert!(watch.changed(now, || {}));
        // The same as before is no change.
        watch.again = Some(now);
        assert!(!watch.changed(now, || {}));
    }

    #[test]
    fn a_socket_is_asked_only_where_the_kernel_spoke_and_nothing_there_is_new() {
        let drm = Drm::new("asked");
        drm.place("card0-Virtual-1", "connected", &[]);
        drm.place("card0-Virtual-2", "disconnected", &[]);
        let mut watch = drm.watch();
        let now = Instant::now();
        assert!(!watch.changed(now, || panic!("nothing was said")));
        // As a virtual machine's: there once it is asked.
        watch.told.set(true);
        assert!(watch.changed(now, || drm.place("card0-Virtual-2", "connected", &[])));
        assert_eq!(watch.seen.len(), 2);
        // As a laptop's: `/sys` has it already, and asking costs a wait.
        drm.place("card0-Virtual-2", "disconnected", &[]);
        watch.told.set(true);
        assert!(watch.changed(now, || panic!("it was there to read")));
        assert_eq!(watch.seen.len(), 1);
    }

    #[test]
    fn only_a_graphics_chips_news_counts() {
        assert!(of_a_display(b"change@/devices/pci/drm/card0\0ACTION=change\0SUBSYSTEM=drm\0HOTPLUG=1\0"));
        assert!(!of_a_display(b"change@/devices/x\0ACTION=change\0SUBSYSTEM=power_supply\0"));
    }
}
