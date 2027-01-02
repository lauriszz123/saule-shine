//! Keyboard and mouse on the bare screen, read from the kernel's evdev
//! devices (`/dev/input/event*`).
//!
//! Every keyboard, mouse, touchpad and tablet is opened, and their events are
//! merged: there is one pointer and one keyboard state, whichever device moved
//! them. Devices plugged in later are picked up within a couple of seconds;
//! unplugged ones are dropped.
//!
//! Pointers come in three kinds:
//! - **relative** (mice, and PS/2 touchpads in their default mode — the
//!   netbook's): movement is added to the pointer position.
//! - **absolute** (tablets, touchscreens, QEMU's `usb-tablet`): a position
//!   in the device's own range, scaled to the screen.
//! - **touchpads reporting absolute finger positions** (a PS/2 touchpad
//!   the kernel knows the maker of, and every newer laptop's): the finger's
//!   movement while it touches is turned into relative movement, two
//!   fingers scroll, and a tap clicks (see [`super::touchpad`]).
//!
//! Keystrokes and typed text go straight into
//! [`crate::keyboard::TextCollector`], as minifb's own callback does, so the
//! keyboard module sees the same stream of edges whichever backend runs.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::raw::c_ulong;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use minifb::{InputCallback, Key};

use super::fingers::{self, Fingers};
use super::keymap;
use super::spread;
use super::touchpad::{self, Pad, Shape, Swipe, Tap};
use crate::devices::{self, Found, Kind};
use crate::displays::View;
use crate::keyboard::TextCollector;
use crate::layout::{self, Typed};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
/// A wheel in 120ths of a notch: every wheel says this as well as whole
/// notches, and one that turns smoothly says it between them.
const REL_WHEEL_HI_RES: u16 = 0x0b;
const REL_HWHEEL_HI_RES: u16 = 0x0c;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;

/// What a device says of itself (`EVIOCGPROP`): that the whole of a
/// touchpad presses down as its button, and that its slots hold a box
/// round two fingers and not the fingers.
const INPUT_PROP_BUTTONPAD: u16 = 0x02;
const INPUT_PROP_SEMI_MT: u16 = 0x03;
const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

const KEY_ENTER: u16 = 28;
const KEY_A: u16 = 30;
const KEY_Z: u16 = 44;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOOL_QUINTTAP: u16 = 0x148;
const BTN_TOUCH: u16 = 0x14a;
const BTN_TOOL_PEN: u16 = 0x140;
/// A joystick's first button; a gamepad's run on from it to just before
/// the pen's (`BTN_GAMEPAD` is 0x130, `BTN_SOUTH`).
const BTN_JOYSTICK: u16 = 0x120;
/// A controller's button in the middle: PlayStation's PS, Xbox's, HOME.
const BTN_MODE: u16 = 0x13c;
const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
const BTN_TOOL_QUADTAP: u16 = 0x14f;

/// How long a tap on a touchpad holds its button down: long enough for a
/// program to see it pressed in one frame and let go in a later one.
const TAP_HELD: Duration = Duration::from_millis(50);

const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTALT: u16 = 56;
const KEY_CAPSLOCK: u16 = 58;
const KEY_NUMLOCK: u16 = 69;
const EV_LED: u16 = 0x11;
const LED_NUML: u16 = 0;
const LED_CAPSL: u16 = 1;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_RIGHTALT: u16 = 100;
const KEY_DELETE: u16 = 111;

/// How often `/dev/input` is looked at again for new devices.
const RESCAN_EVERY: Duration = Duration::from_secs(2);

/// One `struct input_event` on 64-bit Linux: a `timeval`, then type, code
/// and value.
const EVENT_SIZE: usize = 24;

/// `EVIOCGBIT(ev, len)`: which codes of event type `ev` a device has.
fn eviocgbit(ev: u16, len: usize) -> c_ulong {
    (2 << 30) | ((len as c_ulong) << 16) | (0x45 << 8) | (0x20 + ev as c_ulong)
}

/// `EVIOCGABS(axis)`: an absolute axis's range.
/// `EVIOCGNAME(len)`: the device's name for itself.
fn eviocgname(len: usize) -> c_ulong {
    (2 << 30) | ((len as c_ulong) << 16) | ((b'E' as c_ulong) << 8) | 0x06
}

/// `EVIOCGID`: a `struct input_id`, four 16-bit numbers, the first of them
/// the bus the device is on.
const EVIOCGID: c_ulong = (2 << 30) | (8 << 16) | ((b'E' as c_ulong) << 8) | 0x02;

/// The buses a device that is part of the machine is on: the keyboard
/// controller, I2C and SPI (a laptop's touchpad), and the machine itself.
/// What is plugged in comes by USB or Bluetooth.
const BUILT_IN_BUSES: [u16; 5] = [0x10, 0x11, 0x18, 0x19, 0x1c];

/// `EVIOCGPROP(len)`: the device's properties, a bit each.
fn eviocgprop(len: usize) -> c_ulong {
    (2 << 30) | ((len as c_ulong) << 16) | (0x45 << 8) | 0x09
}

fn eviocgabs(axis: u16) -> c_ulong {
    (2 << 30) | (24 << 16) | (0x45 << 8) | (0x40 + axis as c_ulong)
}

/// A device's name, as the kernel wrote it: up to its first zero.
fn named(name: &[u8]) -> String {
    let length = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..length]).trim().to_string()
}

#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[derive(Clone, Copy, PartialEq)]
enum Pointer {
    /// No absolute axes: a keyboard, or a mouse moving relatively.
    Relative,
    /// Absolute X and Y mapped onto the screen.
    Absolute { x: (i32, i32), y: (i32, i32) },
    /// Absolute X and Y of a finger on a touchpad, turned into movement.
    Touchpad { x: (i32, i32), y: (i32, i32) },
}

struct Device {
    path: PathBuf,
    file: File,
    pointer: Pointer,
    /// Its vendor and product.
    model: (u16, u16),
    /// Part of a game controller: its touchpad, or the mouse or keyboard
    /// one says it is as well.
    of_controller: bool,
    /// What it is, for [`crate::devices`]: `None` for the buttons on the
    /// case, the lid and the like, which nothing is set on.
    found: Option<Found>,
    /// The absolute position this frame's events are building up.
    abs: (Option<i32>, Option<i32>),
    /// Tablets and screens: where the device last said it was, on its own
    /// axes, from the moment it was opened (see [`whole_position`]).
    at: (i32, i32),
    touching: bool,
    /// A touchscreen that says where each finger is (`ABS_MT_*`) but not
    /// where the touch as a whole is (`ABS_X`, `ABS_Y`): its first
    /// finger's place is the touch's. Which finger its events are of now.
    fingers_only: bool,
    slot: i32,
    /// A touchscreen that says where each finger is: followed finger by
    /// finger (see `fingers`), its `ABS_X`, `ABS_Y` and `BTN_TOUCH` not.
    fingers: Option<Fingers>,
    /// Touchpads: the fingers on it, and what they come to.
    pad: Option<Pad>,
    /// Touchpads: the button a press of the pad itself went down as.
    pad_button: usize,
    /// Mice: how far this report has moved it so far, when the report
    /// before ended, and whether its wheel says parts of a notch.
    rel: (i32, i32),
    moved_at: Option<f64>,
    fine_wheel: bool,
}

/// Where a tablet or a screen is, from what it `said` this time and where
/// it last was (`at`, which is brought up to date).
///
/// The kernel passes on an axis only when its value changes, so a report
/// of one axis is a whole position, the other axis being where it was: for
/// the device, not for the pointer, which a mouse may have moved since, or
/// which a display server started later has put in the middle of the
/// screen. Taking the other axis from the pointer sent a press straight
/// down from where the last one was to another column: the first click
/// after logging out, in a virtual machine, whose pointer is a tablet.
fn whole_position(at: &mut (i32, i32), said: (Option<i32>, Option<i32>)) -> (i32, i32) {
    if let Some(x) = said.0 {
        at.0 = x;
    }
    if let Some(y) = said.1 {
        at.1 = y;
    }
    *at
}

/// One `struct input_event` as bytes: no time (the kernel sets it), the
/// type, the code and the value.
fn event_bytes(kind: u16, code: u16, value: i32) -> [u8; EVENT_SIZE] {
    let mut bytes = [0u8; EVENT_SIZE];
    bytes[16..18].copy_from_slice(&kind.to_ne_bytes());
    bytes[18..20].copy_from_slice(&code.to_ne_bytes());
    bytes[20..24].copy_from_slice(&value.to_ne_bytes());
    bytes
}

/// Not a pointer, a keyboard or a screen, but a game's: a controller
/// (PlayStation's, Xbox's), whose sticks say where they are as a tablet
/// does, or its motion sensors. Left to the games that read them: taken
/// for a touchscreen, a controller plugged in hid the pointer, and its
/// sticks moved it.
fn for_games(has_key: impl Fn(u16) -> bool, accelerometer: bool) -> bool {
    accelerometer || devices::controls(has_key)
}

/// What opening an input device came to.
enum Opened {
    Device(Device),
    /// A game's, not opened (`for_games`).
    ForGames,
    Failed,
}

/// How long a controller may lie still and its use still be the one going
/// on: a game played has its pauses (a cut scene, a menu read).
const PLAY_PAUSE: Duration = Duration::from_millis(1500);
/// How far from where a stick or a trigger rested it must be pushed, as a
/// part of its range, to be in use: a stick at rest wanders a little.
const PUSHED: f64 = 0.3;

/// A game controller (`for_games`), opened only to be read beside the
/// games that read it, to know it is in use: never grabbed, so a game
/// hears all of it as before. Its motion sensors are not opened: a
/// controller lying on a table says it moves.
struct Controller {
    file: File,
    /// Its vendor and product, and its name.
    model: (u16, u16),
    name: String,
    /// Each axis: its code, where it rested when opened, and how far from
    /// there is a push.
    axes: Vec<(u16, i32, i32)>,
    /// It opened a second time, to hear its middle button and nothing
    /// else ([`only_key`]): what the program waits on, where every
    /// movement of a stick would wake it.
    home: Option<File>,
    home_down: bool,
}

/// What a program is told the middle button of a controller is called.
const HOME: &str = "controllerhome";

/// Have `file`, an input device, say only when the key `code` goes down or
/// up (`EVIOCSMASK`); whether it does.
fn only_key(file: &File, code: u16) -> bool {
    #[repr(C)]
    struct Mask {
        kind: u32,
        size: u32,
        codes: u64,
    }
    // `_IOW('E', 0x93, struct input_mask)`.
    const EVIOCSMASK: c_ulong = (1 << 30) | (16 << 16) | ((b'E' as c_ulong) << 8) | 0x93;
    let mut keys = [0u8; 96];
    keys[code as usize / 8] = 1 << (code % 8);
    // For the type `EV_SYN` the codes are the types heard at all. The
    // kernel takes whole 64-bit words of either.
    let kinds = (1u64 << EV_KEY).to_ne_bytes();
    let set = |kind: u16, codes: &[u8]| {
        let mask = Mask { kind: u32::from(kind), size: codes.len() as u32, codes: codes.as_ptr() as u64 };
        // SAFETY: the request reads one `input_mask`, and from where it
        // points as many bytes as it says, which `codes` is.
        unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSMASK, &mask) >= 0 }
    };
    set(EV_KEY, &keys) && set(EV_SYN, &kinds)
}

impl Controller {
    fn open(path: &std::path::Path) -> Option<Controller> {
        let open = || {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(path)
                .ok()
        };
        let file = open()?;
        let fd = file.as_raw_fd();
        let mut abs_bits = [0u8; 8];
        let mut key_bits = [0u8; 96];
        let mut name = [0u8; 128];
        let mut id = [0u16; 4];
        // Safety: each request writes at most the length encoded in it into
        // the array passed, which is that long.
        unsafe {
            libc::ioctl(fd, eviocgbit(EV_ABS, abs_bits.len()), abs_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgbit(EV_KEY, key_bits.len()), key_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgname(name.len() - 1), name.as_mut_ptr());
            libc::ioctl(fd, EVIOCGID, id.as_mut_ptr());
        }
        let has = |bits: &[u8], code: u16| bits[code as usize / 8] & (1 << (code % 8)) != 0;
        if !(BTN_JOYSTICK..BTN_TOOL_PEN).any(|code| has(&key_bits, code)) {
            return None;
        }
        // One drawn on the screen is not one connected.
        let name = named(&name);
        if name == crate::touch_controller::NAME {
            return None;
        }
        let axes = (0..ABS_MT_SLOT)
            .filter(|&code| has(&abs_bits, code))
            .map(|code| {
                let mut info = AbsInfo::default();
                // Safety: writes one `input_absinfo`, which `AbsInfo` mirrors.
                unsafe { libc::ioctl(fd, eviocgabs(code), &mut info) };
                (code, info.value, pushed_by(info.minimum, info.maximum))
            })
            .collect();
        let home = has(&key_bits, BTN_MODE).then(open).flatten().filter(|f| only_key(f, BTN_MODE));
        Some(Controller { file, model: (id[1], id[2]), name, axes, home, home_down: false })
    }

    /// The middle button, where it went down or came up since it was last
    /// asked: each, in order.
    fn home(&mut self) -> Vec<bool> {
        let mut went = Vec::new();
        let Some(file) = &mut self.home else {
            return went;
        };
        let mut buf = [0u8; EVENT_SIZE * 16];
        while let Ok(n) = file.read(&mut buf) {
            if n == 0 {
                break;
            }
            for raw in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                let kind = u16::from_ne_bytes([raw[16], raw[17]]);
                let code = u16::from_ne_bytes([raw[18], raw[19]]);
                let value = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
                if kind == EV_KEY && code == BTN_MODE && value != 2 && self.home_down != (value == 1) {
                    self.home_down = value == 1;
                    went.push(self.home_down);
                }
            }
        }
        went
    }

    /// Read what it said; whether a button was pressed or a stick, a
    /// trigger or the cross pushed. `None` when it is gone.
    fn used(&mut self) -> Option<bool> {
        let mut used = false;
        let mut buf = [0u8; EVENT_SIZE * 64];
        loop {
            match self.file.read(&mut buf) {
                Ok(0) => return Some(used),
                Ok(n) => {
                    for raw in buf[..n].as_chunks::<EVENT_SIZE>().0 {
                        let kind = u16::from_ne_bytes([raw[16], raw[17]]);
                        let code = u16::from_ne_bytes([raw[18], raw[19]]);
                        let value = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
                        used |= controller_use(&self.axes, kind, code, value);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Some(used),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}

/// How far from rest an axis from `minimum` to `maximum` is pushed: a
/// part of its range ([`PUSHED`]), and at least one step (the cross's
/// axes go from -1 to 1).
fn pushed_by(minimum: i32, maximum: i32) -> i32 {
    ((f64::from(maximum) - f64::from(minimum)) * PUSHED).round().max(1.0) as i32
}

/// Whether one event of a controller's is it in use: a button pressed
/// (not let go of, nor held and repeated), or an axis pushed far enough
/// from where it rested.
fn controller_use(axes: &[(u16, i32, i32)], kind: u16, code: u16, value: i32) -> bool {
    match kind {
        EV_KEY => value == 1,
        EV_ABS => axes
            .iter()
            .find(|axis| axis.0 == code)
            .is_some_and(|&(_, rest, by)| (i64::from(value) - i64::from(rest)).abs() >= i64::from(by)),
        _ => false,
    }
}

/// A controller's use going on, `(first, last)`, after it was used at
/// `now`: a use after a pause longer than [`PLAY_PAUSE`] is a new one.
fn play_on(play: Option<(Instant, Instant)>, now: Instant) -> (Instant, Instant) {
    match play {
        Some((first, last)) if now.saturating_duration_since(last) <= PLAY_PAUSE => (first, now),
        _ => (now, now),
    }
}

impl Device {
    fn open(path: PathBuf) -> Opened {
        match Device::open_as_ours(path) {
            Ok(device) => Opened::Device(device),
            Err(true) => Opened::ForGames,
            Err(false) => Opened::Failed,
        }
    }

    /// The device at `path`; else whether it was passed over as a game's.
    fn open_as_ours(path: PathBuf) -> Result<Device, bool> {
        // Written to as well, where it may be: a keyboard's lights (`leds`).
        let open = |write: bool| {
            OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)
        };
        let file = open(true).or_else(|_| open(false)).map_err(|_| false)?;
        let fd = file.as_raw_fd();

        let mut abs_bits = [0u8; 8];
        let mut key_bits = [0u8; 96];
        let mut rel_bits = [0u8; 2];
        let mut prop_bits = [0u8; 8];
        let mut name = [0u8; 128];
        let mut id = [0u16; 4];
        // Safety: each request writes at most the length encoded in it into
        // the array passed, which is that long.
        unsafe {
            libc::ioctl(fd, eviocgbit(EV_ABS, abs_bits.len()), abs_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgbit(EV_KEY, key_bits.len()), key_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgbit(EV_REL, rel_bits.len()), rel_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgprop(prop_bits.len()), prop_bits.as_mut_ptr());
            libc::ioctl(fd, eviocgname(name.len() - 1), name.as_mut_ptr());
            libc::ioctl(fd, EVIOCGID, id.as_mut_ptr());
        }
        let has = |bits: &[u8], code: u16| bits[code as usize / 8] & (1 << (code % 8)) != 0;
        if for_games(|code| has(&key_bits, code), has(&prop_bits, INPUT_PROP_ACCELEROMETER)) {
            return Err(true);
        }

        let mut pad = None;
        // A screen that only says where each finger is: a virtual
        // machine's touchscreen (virtio), and some on the I2C bus.
        let fingers_only = !(has(&abs_bits, ABS_X) && has(&abs_bits, ABS_Y))
            && has(&abs_bits, ABS_MT_POSITION_X)
            && has(&abs_bits, ABS_MT_POSITION_Y)
            && has(&key_bits, BTN_TOUCH)
            && !has(&key_bits, BTN_TOOL_FINGER);
        let (axis_x, axis_y) = if fingers_only {
            (ABS_MT_POSITION_X, ABS_MT_POSITION_Y)
        } else {
            (ABS_X, ABS_Y)
        };
        let pointer = if fingers_only || has(&abs_bits, ABS_X) && has(&abs_bits, ABS_Y) {
            // An axis's least and most, and its units a millimetre.
            let axis = |axis| {
                let mut info = AbsInfo::default();
                // Safety: writes one `input_absinfo`, which `AbsInfo` mirrors.
                unsafe { libc::ioctl(fd, eviocgabs(axis), &mut info) };
                ((info.minimum, info.maximum.max(info.minimum + 1)), info.resolution)
            };
            if has(&key_bits, BTN_TOOL_FINGER) {
                // Each finger by itself where the pad says so (slots);
                // their axes may differ from the one position's.
                let slots = [ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y]
                    .iter()
                    .all(|&code| has(&abs_bits, code));
                let (across, down) = if slots {
                    (axis(ABS_MT_POSITION_X), axis(ABS_MT_POSITION_Y))
                } else {
                    (axis(ABS_X), axis(ABS_Y))
                };
                pad = Some(Pad::new(Shape {
                    x: across.0,
                    y: down.0,
                    resolution: (across.1, down.1),
                    // A pad that is its own button: as the kernel says, or
                    // one with a left button and no right (an I2C pad that
                    // does not say), as libinput takes it.
                    buttonpad: has(&prop_bits, INPUT_PROP_BUTTONPAD)
                        || (has(&key_bits, BTN_LEFT) && !has(&key_bits, BTN_RIGHT)),
                    slots,
                    semi: has(&prop_bits, INPUT_PROP_SEMI_MT),
                }));
                Pointer::Touchpad { x: across.0, y: down.0 }
            } else {
                Pointer::Absolute { x: axis(axis_x).0, y: axis(axis_y).0 }
            }
        } else {
            Pointer::Relative
        };
        // Where a tablet or a screen is now, which it won't say again
        // until it moves.
        let at = match pointer {
            Pointer::Absolute { .. } => {
                let now = |axis| {
                    let mut info = AbsInfo::default();
                    // Safety: writes one `input_absinfo`, which `AbsInfo` mirrors.
                    unsafe { libc::ioctl(fd, eviocgabs(axis), &mut info) };
                    info.value
                };
                (now(axis_x), now(axis_y))
            }
            _ => (0, 0),
        };

        let kind = match pointer {
            Pointer::Touchpad { .. } => Some(Kind::Touchpad),
            // A screen is touched, and says where each finger is (some
            // also say they have a left button: a virtual machine's);
            // anything else that says where it is has buttons of its own,
            // or a pen.
            Pointer::Absolute { .. }
                if has(&key_bits, BTN_TOUCH)
                    && has(&abs_bits, ABS_MT_POSITION_X)
                    && !has(&key_bits, BTN_TOOL_PEN) =>
            {
                Some(Kind::Touchscreen)
            }
            Pointer::Absolute { .. } if has(&key_bits, BTN_LEFT) => Some(Kind::Tablet),
            Pointer::Absolute { .. } => Some(Kind::Touchscreen),
            Pointer::Relative
                if has(&rel_bits, REL_X) && has(&rel_bits, REL_Y) && has(&key_bits, BTN_LEFT) =>
            {
                Some(Kind::Mouse)
            }
            // Letters and Enter: not a case's two or three buttons.
            Pointer::Relative
                if has(&key_bits, KEY_A) && has(&key_bits, KEY_Z) && has(&key_bits, KEY_ENTER) =>
            {
                Some(Kind::Keyboard)
            }
            Pointer::Relative => None,
        };
        let found = kind.map(|kind| Found {
            kind,
            built_in: BUILT_IN_BUSES.contains(&id[0]),
            name: named(&name),
        });

        Ok(Device {
            path,
            file,
            pointer,
            model: (id[1], id[2]),
            of_controller: false,
            found,
            abs: starts_at(kind, pointer, at),
            at,
            touching: false,
            fingers_only,
            slot: 0,
            fingers: (kind == Some(Kind::Touchscreen)
                && has(&abs_bits, fingers::ABS_MT_SLOT)
                && has(&abs_bits, fingers::ABS_MT_TRACKING_ID)
                && has(&abs_bits, fingers::ABS_MT_POSITION_X)
                && has(&abs_bits, fingers::ABS_MT_POSITION_Y))
            .then(Fingers::new),
            pad,
            pad_button: 0,
            rel: (0, 0),
            moved_at: None,
            fine_wheel: has(&rel_bits, REL_WHEEL_HI_RES),
        })
    }
}

/// Where the pointer goes as a device is opened: where a tablet, or a
/// virtual machine's pointer, is already, as a press there says no more of
/// it. One that has not said yet (all at the axes' least) moves nothing,
/// nor does a screen, which says where as it is touched.
fn starts_at(kind: Option<Kind>, pointer: Pointer, at: (i32, i32)) -> (Option<i32>, Option<i32>) {
    match pointer {
        Pointer::Absolute { x, y } if kind == Some(Kind::Tablet) && at != (x.0, y.0) => {
            (Some(at.0), Some(at.1))
        }
        _ => (None, None),
    }
}

pub(super) struct Input {
    devices: Vec<Device>,
    /// Game controllers passed over (`for_games`), by their node: not
    /// opened again at each scan while that node is there.
    for_games: HashSet<(PathBuf, u64)>,
    /// Those of them read to know they are in use, and that use: from
    /// when to when, going on (`play_on`).
    controllers: Vec<Controller>,
    play: Option<(Instant, Instant)>,
    last_scan: Instant,
    /// When input was last taken in: how long a scroll that is carrying
    /// on has carried on since.
    last_pump: Instant,
    /// The screen size, as the program has it (turned with the screen):
    /// the pointer stays inside it.
    bounds: (f64, f64),
    /// The panel's own size, and the quarter turns the picture is turned
    /// on it: a touch is on the panel, and turned back (`turn`).
    panel: (f64, f64),
    turns: u8,
    /// With several displays, the part of the frame each shows, which the
    /// pointer crosses between; empty with one (see `spread`).
    views: Vec<View>,
    /// And where a touch on the first one's panel is: that display's part,
    /// and the rectangle of the upright panel it fills.
    touched: Option<(View, View)>,
    pub(super) pos: (f64, f64),
    pub(super) buttons: crate::state::input::Buttons,
    /// Wheel movement in notches since the last pump started.
    pub(super) wheel: (f64, f64),
    /// Taken in during the current pump, becoming [`Input::wheel`] at its end.
    wheel_acc: (f64, f64),
    /// Two fingers drawn apart (above 1) or together since the last pump
    /// started, and about where; taken in as `zoom_acc`.
    pub(super) zoom: Option<(f64, (f64, f64))>,
    zoom_acc: Option<(f64, (f64, f64))>,
    held: Vec<Key>,
    /// Linux codes of the modifiers held, for text and Ctrl-Alt-Del.
    shift: [bool; 2],
    ctrl: [bool; 2],
    alt: [bool; 2],
    caps: bool,
    /// Num Lock: on from the start, the keypad typing digits (as the
    /// layout has it, `layout::xkb`).
    num: bool,
    /// A tap on a touchpad: the button it is holding down, and until when.
    tap: Option<(usize, Instant)>,
    /// A touch straight after a tap, dragging: whether the primary button
    /// has gone down for it yet (it waits for the tap's click to end).
    drag: Option<bool>,
    /// When a key was last pressed: a tap straight after is a hand
    /// brushing the pad.
    typed: Option<Instant>,
    /// Which setting of the key repeat timing the keyboards were last
    /// given (see [`crate::keyboard::repeat_timing`]): the kernel repeats
    /// a held key's character, and is told the same timing as Shine's own
    /// repeat of the key.
    repeat_given: u64,
    /// How many things other than the pointer moving have come in: a key,
    /// a button, a touch, the wheel, a device come or gone. What tells a
    /// wait that only the pointer moved (see `Console::rest`).
    happened: u64,
}

impl Input {
    pub(super) fn open(bounds: (usize, usize)) -> Input {
        let bounds = (bounds.0 as f64, bounds.1 as f64);
        let mut input = Input {
            devices: Vec::new(),
            for_games: HashSet::new(),
            controllers: Vec::new(),
            play: None,
            last_scan: Instant::now(),
            last_pump: Instant::now(),
            bounds,
            panel: bounds,
            turns: 0,
            views: Vec::new(),
            touched: None,
            // The pointer starts in the middle of the screen.
            pos: (bounds.0 / 2.0, bounds.1 / 2.0),
            buttons: Default::default(),
            wheel: (0.0, 0.0),
            wheel_acc: (0.0, 0.0),
            zoom: None,
            zoom_acc: None,
            held: Vec::new(),
            shift: [false; 2],
            ctrl: [false; 2],
            alt: [false; 2],
            caps: false,
            num: true,
            tap: None,
            drag: None,
            typed: None,
            repeat_given: 0,
            happened: 0,
        };
        input.scan();
        // A touchscreen and nothing else to point with (a tablet, a
        // phone): the pointer starts as a finger, not drawn in the middle
        // of the screen until the first touch. A mouse or touchpad moved
        // shows it again, as ever.
        let own = input.devices.iter().filter(|d| !d.of_controller);
        let kinds: Vec<Kind> = own.filter_map(|d| d.found.as_ref().map(|f| f.kind)).collect();
        if starts_as_finger(&kinds) {
            crate::pointer::set_touching(true);
        }
        input
    }

    /// Open every input device not open yet.
    fn scan(&mut self) {
        self.last_scan = Instant::now();
        let Ok(entries) = std::fs::read_dir("/dev/input") else {
            return;
        };
        let open: HashSet<PathBuf> = self.devices.iter().map(|d| d.path.clone()).collect();
        let mut there = HashSet::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_event = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"));
            if !is_event || open.contains(&path) {
                continue;
            }
            // A node made anew (unplugged, another device plugged in)
            // is another inode.
            let node = (path.clone(), entry.metadata().map(|m| std::os::unix::fs::MetadataExt::ino(&m)).unwrap_or(0));
            there.insert(node.clone());
            if self.for_games.contains(&node) {
                continue;
            }
            match Device::open(path) {
                Opened::Device(device) => {
                    self.devices.push(device);
                    self.happened += 1;
                }
                Opened::ForGames => {
                    if let Some(controller) = Controller::open(&node.0) {
                        self.controllers.push(controller);
                    }
                    self.for_games.insert(node);
                }
                Opened::Failed => {}
            }
        }
        self.for_games.retain(|node| there.contains(node));
        // A keyboard plugged in repeats as the others do, and has its
        // lights as the others' are.
        self.repeat_given = 0;
        self.leds();
        self.tell();
    }

    /// Give every device the key repeat timing in use, when it has been set
    /// since they were last given it. A device that is not a keyboard
    /// refuses, which is nothing.
    fn give_repeat(&mut self) {
        let (delay, interval, set) = crate::keyboard::repeat_timing();
        if set == 0 || set == self.repeat_given {
            return;
        }
        self.repeat_given = set;
        // `EVIOCSREP`: `_IOW('E', 0x03, unsigned int[2])`, the delay and the
        // period, in milliseconds.
        const EVIOCSREP: libc::Ioctl = 0x4008_4503_u32 as libc::Ioctl;
        let timing: [libc::c_uint; 2] = [
            (delay * 1000.0).round() as libc::c_uint,
            (interval * 1000.0).round() as libc::c_uint,
        ];
        for device in &self.devices {
            // SAFETY: the request reads two `unsigned int`s, which `timing`
            // is, from a descriptor this process has open.
            unsafe { libc::ioctl(device.file.as_raw_fd(), EVIOCSREP, timing.as_ptr()) };
        }
    }

    /// Light each keyboard's Caps Lock and Num Lock as they are. A device
    /// without them, or opened only to be read, ignores it.
    fn leds(&self) {
        let mut events = Vec::with_capacity(3 * EVENT_SIZE);
        for (code, on) in [(LED_CAPSL, self.caps), (LED_NUML, self.num)] {
            events.extend_from_slice(&event_bytes(EV_LED, code, i32::from(on)));
        }
        events.extend_from_slice(&event_bytes(EV_SYN, 0, 0));
        for device in &self.devices {
            // SAFETY: writes the bytes of `events`, which is that long, to a
            // descriptor this process has open.
            unsafe { libc::write(device.file.as_raw_fd(), events.as_ptr().cast(), events.len()) };
        }
    }

    /// Say what devices there are now. A controller's own touchpad is said
    /// to be one; a mouse or a keyboard that one says it is as well (a
    /// Steam one) is not said at all.
    fn tell(&mut self) {
        let controllers: Vec<(u16, u16)> = self.controllers.iter().map(|c| c.model).collect();
        let mut all: Vec<Found> = Vec::new();
        for device in &mut self.devices {
            device.of_controller = device.model != (0, 0) && controllers.contains(&device.model);
            all.extend(device.found.clone().and_then(|found| as_told(found, device.of_controller)));
        }
        all.extend(self.controllers.iter().map(|c| Found {
            kind: Kind::Controller,
            built_in: false,
            name: c.name.clone(),
        }));
        devices::set(all);
    }

    pub(super) fn held(&self) -> &[Key] {
        &self.held
    }

    /// Caps Lock and Num Lock, as their lights show them.
    pub(super) fn locks(&self) -> (bool, bool) {
        (self.caps, self.num)
    }

    /// Whether anything is under way that moves by itself, frame by frame,
    /// with nothing arriving from a device: a tap holding its button down
    /// for a moment, the click a drag starts with, a scroll carrying on,
    /// what follows a swipe catching up with the fingers.
    /// While one is, the loop is not to wait for input.
    pub(super) fn moving(&self) -> bool {
        self.tap.is_some()
            || self.drag == Some(false)
            || crate::swipe::settling()
            || self.devices.iter().any(|d| d.pad.as_ref().is_some_and(|p| p.coasting()))
    }

    /// What can be waited on for input to arrive: each device's descriptor,
    /// and each controller's that says only its middle button.
    pub(super) fn fds(&self) -> Vec<std::os::fd::RawFd> {
        let homes = self.controllers.iter().filter_map(|c| c.home.as_ref());
        self.devices.iter().map(|d| &d.file).chain(homes).map(|f| f.as_raw_fd()).collect()
    }

    /// When the devices are next looked for: a keyboard or a mouse plugged
    /// in is noticed then, however long nothing else happens.
    pub(super) fn next_scan(&self) -> std::time::Duration {
        RESCAN_EVERY.saturating_sub(self.last_scan.elapsed())
    }

    /// Read everything the devices have for us, without waiting.
    pub(super) fn pump(&mut self) {
        if self.last_scan.elapsed() >= RESCAN_EVERY {
            self.scan();
        }
        self.give_repeat();
        self.read_controllers();
        // The loop has looked at the buttons since the last pump.
        self.buttons.next();
        // A tap lets go of its button, having held it at least a frame.
        if let Some((button, until)) = self.tap
            && Instant::now() >= until
        {
            self.buttons.set(button, false);
            self.tap = None;
        } else if self.drag == Some(false) && self.tap.is_none() {
            // The frame after: two taps are two clicks, not a long one.
            self.buttons.set(0, true);
            self.drag = Some(true);
        }
        // A finger's press that waited for the let-go before it to be seen.
        if self.tap.is_none() && self.buttons.settled(0) {
            for i in 0..self.devices.len() {
                let Some(due) = self.devices[i].fingers.as_mut().and_then(Fingers::due) else {
                    continue;
                };
                self.pos = self.screen_point(i, due.at);
                crate::pointer::set_touching(true);
                self.buttons.set(0, true);
                self.buttons.placed(self.pos);
                if !due.held {
                    self.tap = Some((0, Instant::now() + TAP_HELD));
                }
                self.happened += 1;
                break;
            }
        }

        let mut events = Vec::new();
        let mut gone = Vec::new();
        for (i, device) in self.devices.iter_mut().enumerate() {
            let mut buf = [0u8; EVENT_SIZE * 64];
            loop {
                match device.file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for raw in buf[..n].chunks_exact(EVENT_SIZE) {
                            // When the kernel had it, in seconds: a
                            // touchpad's reports are timed by it, however
                            // late they are read.
                            let whole = |at: usize| {
                                i64::from_ne_bytes(raw[at..at + 8].try_into().expect("eight bytes"))
                            };
                            let at = whole(0) as f64 + whole(8) as f64 / 1e6;
                            let kind = u16::from_ne_bytes([raw[16], raw[17]]);
                            let code = u16::from_ne_bytes([raw[18], raw[19]]);
                            let value = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
                            events.push((i, kind, code, value, at));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    // ENODEV: unplugged.
                    Err(_) => {
                        gone.push(i);
                        break;
                    }
                }
            }
        }
        for (device, kind, code, value, at) in events {
            self.event(device, kind, code, value, at);
        }
        // A scroll let go of while moving carries on, a frame's worth a
        // frame, until it has run down or its pad is touched.
        let since = self.last_pump.elapsed().as_secs_f64();
        self.last_pump = Instant::now();
        for device in &mut self.devices {
            let Some(pad) = &mut device.pad else {
                continue;
            };
            let silent = device.of_controller && crate::pointer::controller_pad().is_none();
            if silent || !crate::pointer::coasts() {
                pad.still();
            }
            let (across, down) = pad.coast(since);
            if (across, down) != (0.0, 0.0) {
                let (wx, wy) = crate::pointer::pad_wheel((
                    across * touchpad::NOTCHES_A_PAD,
                    -down * touchpad::NOTCHES_A_PAD,
                ));
                self.wheel_acc.0 += wx;
                self.wheel_acc.1 += wy;
            }
        }
        // A tablet's or a screen's position is applied once per device
        // per pump, with whichever of X and Y moved. (A touchpad's is
        // taken report by report as it is read: see `report`.)
        for i in 0..self.devices.len() {
            self.apply_absolute(i);
        }
        if !gone.is_empty() {
            self.happened += 1;
            for i in gone.into_iter().rev() {
                if self.devices.remove(i).pad.is_some() {
                    crate::swipe::lost();
                }
            }
            self.tell();
        }

        self.wheel = self.wheel_acc;
        self.wheel_acc = (0.0, 0.0);
        // Added to what the program has not seen (see `Backend::zoom`).
        if let Some((by, about)) = self.zoom_acc.take() {
            let before = self.zoom.map_or(1.0, |(b, _)| b);
            self.zoom = Some((before * by, about));
            self.happened += 1;
        }
        if self.wheel != (0.0, 0.0) {
            self.happened += 1;
        }
    }

    /// How long a controller has been in use, without a pause longer than
    /// [`PLAY_PAUSE`], until `now`: none when it is not in use.
    pub(super) fn played(&self, now: Instant) -> Duration {
        match self.play {
            Some((first, last)) if now.saturating_duration_since(last) <= PLAY_PAUSE => {
                last.saturating_duration_since(first)
            }
            _ => Duration::ZERO,
        }
    }

    /// Whether a controller is in use, or was a moment ago.
    pub(super) fn playing(&self, now: Instant) -> bool {
        self.play.is_some_and(|(_, last)| now.saturating_duration_since(last) <= PLAY_PAUSE)
    }

    /// The pointer was moved: a controller's use counts from its next.
    pub(super) fn play_over(&mut self) {
        self.play = None;
    }

    /// Read the controllers: whether one is in use.
    fn read_controllers(&mut self) {
        let now = Instant::now();
        let mut i = 0;
        let connected = self.controllers.len();
        while i < self.controllers.len() {
            for down in self.controllers[i].home() {
                crate::keyboard::push_named(HOME, down);
                self.happened += 1;
            }
            match self.controllers[i].used() {
                Some(used) => {
                    if used {
                        self.play = Some(play_on(self.play, now));
                    }
                    i += 1;
                }
                None => {
                    // Gone with its button down: it is up.
                    if self.controllers.remove(i).home_down {
                        crate::keyboard::push_named(HOME, false);
                        self.happened += 1;
                    }
                }
            }
        }
        if self.controllers.len() != connected {
            self.tell();
        }
    }

    /// How many things other than the pointer moving have come in so far.
    pub(super) fn happened(&self) -> u64 {
        self.happened
    }

    fn event(&mut self, device: usize, kind: u16, code: u16, value: i32, at: f64) {
        match kind {
            EV_KEY => {
                self.happened += 1;
                self.key(device, code, value)
            }
            // The end of one report (`SYN_REPORT`).
            EV_SYN if code == 0 => {
                self.report(device, at);
                // A button went down or came up in it: there.
                if self.buttons.unplaced() {
                    self.apply_absolute(device);
                    self.buttons.placed(self.pos);
                }
            }
            EV_REL => match code {
                // Moved at the report's end, by how fast that was.
                REL_X => self.devices[device].rel.0 += value,
                REL_Y => self.devices[device].rel.1 += value,
                // Positive is away from the user, as Shine reports it. A
                // wheel that says parts of a notch is heard by those.
                REL_WHEEL if !self.devices[device].fine_wheel => self.wheel_acc.1 += value as f64,
                REL_HWHEEL if !self.devices[device].fine_wheel => self.wheel_acc.0 += value as f64,
                REL_WHEEL_HI_RES if self.devices[device].fine_wheel => {
                    self.wheel_acc.1 += value as f64 / 120.0
                }
                REL_HWHEEL_HI_RES if self.devices[device].fine_wheel => {
                    self.wheel_acc.0 += value as f64 / 120.0
                }
                _ => {}
            },
            EV_ABS => {
                let d = &mut self.devices[device];
                if let Some(fingers) = &mut d.fingers {
                    fingers.axis(code, value);
                    return;
                }
                match (&mut d.pad, code) {
                    (Some(pad), _) => pad.axis(code, value),
                    (None, ABS_MT_SLOT) if d.fingers_only => d.slot = value,
                    (None, ABS_MT_POSITION_X) if d.fingers_only && d.slot == 0 => {
                        d.abs.0 = Some(value)
                    }
                    (None, ABS_MT_POSITION_Y) if d.fingers_only && d.slot == 0 => {
                        d.abs.1 = Some(value)
                    }
                    (None, ABS_X) if !d.fingers_only => d.abs.0 = Some(value),
                    (None, ABS_Y) if !d.fingers_only => d.abs.1 = Some(value),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A touchpad's report has ended: move the pointer, or scroll, by
    /// what its fingers did in it.
    fn report(&mut self, device: usize, at: f64) {
        if let Some(fingers) = &mut self.devices[device].fingers {
            let done = fingers.report();
            let held = fingers.held();
            let points = held
                .into_iter()
                .map(|(id, at)| {
                    let (x, y) = self.screen_point(device, at);
                    (id as i64, x, y)
                })
                .collect();
            crate::pointer::set_fingers(points);
            self.fingers_did(device, done);
            return;
        }
        // As large as the display it is on, where there are several.
        let bounds = self
            .views
            .iter()
            .find(|v| v.holds(self.pos))
            .map_or(self.bounds, |v| (v.w as f64, v.h as f64));
        let d = &mut self.devices[device];
        let (dx, dy) = std::mem::take(&mut d.rel);
        if (dx, dy) != (0, 0) {
            // A mouse: further for the same movement made faster. Its
            // reports come every millisecond to every hundredth of a
            // second; one after a pause says nothing of how fast.
            let took = d.moved_at.map_or(0.008, |before| (at - before).clamp(0.001, 0.03));
            d.moved_at = Some(at);
            let (dx, dy) = (dx as f64, dy as f64);
            let quickened = if crate::pointer::quickens() {
                crate::pointer::quickened(dx.hypot(dy) / took)
            } else {
                1.0
            };
            let by = crate::pointer::speed() * quickened;
            self.move_by((dx * by, dy * by), (dx, dy));
        }
        let d = &mut self.devices[device];
        let (Some(pad), Pointer::Touchpad { x, y }) = (&mut d.pad, d.pointer) else {
            return;
        };
        let moved = pad.report(at);
        let dragging = pad.dragging();
        let of_controller = d.of_controller;
        let speed = if d.of_controller {
            // Turned off, its fingers are still followed, and move nothing.
            let Some(speed) = crate::pointer::controller_pad() else {
                return;
            };
            speed
        } else {
            crate::pointer::pad_speed()
        };
        if moved.pointer != (0.0, 0.0) {
            // A slow sweep of the pad's width covers about the screen's,
            // or as much of it as keeps the pad's own shape.
            let (wide, high) = ((x.1 - x.0) as f64, (y.1 - y.0) as f64);
            let reach = bounds.0.min(bounds.1 * wide / high) * speed;
            let by = (moved.pointer.0 * reach, moved.pointer.1 * reach);
            self.move_by(by, by);
        }
        // Three fingers swiping a computer's pad: whoever asks has them
        // (`Mouse.swipe`: a window manager's desktops), not a controller's.
        if let Some(swipe) = moved.swipe
            && !of_controller
        {
            match swipe {
                Swipe::Began => crate::swipe::begin(at),
                Swipe::Moved(to) => crate::swipe::moved(at, to),
                Swipe::Ended => crate::swipe::end(at),
            }
            // Not the pointer only: what follows the fingers is due.
            self.happened += 1;
        }
        if moved.scroll != (0.0, 0.0) {
            // As a wheel turns: fingers drawn toward the user are the
            // wheel turned toward the user, which Shine counts as negative.
            let (wx, wy) = crate::pointer::pad_wheel((
                moved.scroll.0 * touchpad::NOTCHES_A_PAD,
                -moved.scroll.1 * touchpad::NOTCHES_A_PAD,
            ));
            self.wheel_acc.0 += wx;
            self.wheel_acc.1 += wy;
        }
        // A second finger made the drag a scroll.
        if !dragging {
            self.drag_ends();
        }
    }

    /// The touch that held the button a tap clicked is over.
    fn drag_ends(&mut self) {
        match self.drag.take() {
            Some(true) => self.buttons.set(0, false),
            // Over before its button went down: a click all the same,
            // unless the tap's own is still going.
            Some(false) if self.tap.is_none() => {
                self.buttons.set(0, true);
                self.tap = Some((0, Instant::now() + TAP_HELD));
            }
            _ => {}
        }
    }

    /// What a report of a screen's fingers came to, done.
    fn fingers_did(&mut self, device: usize, done: fingers::Report) {
        if done.release {
            self.buttons.set(0, false);
            self.buttons.placed(self.pos);
        }
        if let Some(at) = done.to {
            self.pos = self.screen_point(device, at);
        }
        if done.press {
            crate::pointer::set_touching(true);
            self.buttons.set(0, true);
        }
        if let Some((by, about)) = done.zoom {
            let about = self.screen_point(device, about);
            let before = self.zoom_acc.map_or(1.0, |(b, _)| b);
            self.zoom_acc = Some((before * by, about));
        }
    }

    /// Where on the (turned) screen a point is that `device` gives on its
    /// own axes.
    fn screen_point(&self, device: usize, (x, y): (i32, i32)) -> (f64, f64) {
        let Pointer::Absolute { x: across, y: down } = self.devices[device].pointer else {
            return self.pos;
        };
        let scale = |v: i32, (lo, hi): (i32, i32), size: f64| {
            ((v - lo) as f64 / (hi - lo) as f64 * (size - 1.0)).clamp(0.0, size - 1.0)
        };
        let panel = self.panel;
        let on_panel = (scale(x, across, panel.0), scale(y, down, panel.1));
        self.shown_at(super::turn::from_panel(on_panel, panel, self.turns))
    }

    /// What the frame has at the point `at` of the first display's panel,
    /// upright: the same point, but with several displays.
    fn shown_at(&self, at: (f64, f64)) -> (f64, f64) {
        self.touched.map_or(at, |(view, fit)| spread::in_frame(at, view, fit))
    }

    /// The displays are laid out: `views` the parts of a frame `size` big
    /// that they show, `touched` where a touch on the first is (see the
    /// field), and the pointer at `pos`. No views with one display.
    pub(super) fn lay_out(
        &mut self,
        size: (usize, usize),
        views: Vec<View>,
        touched: Option<(View, View)>,
        pos: (f64, f64),
    ) {
        self.bounds = (size.0 as f64, size.1 as f64);
        self.views = views;
        self.touched = touched;
        self.pos = pos;
        self.clamp();
    }

    fn apply_absolute(&mut self, i: usize) {
        let d = &mut self.devices[i];
        let (ax, ay) = std::mem::take(&mut d.abs);
        if ax.is_none() && ay.is_none() {
            return;
        }
        // A finger on the screen, or a tablet's pen or a virtual
        // machine's pointer, which are pointers.
        if !matches!(d.pointer, Pointer::Touchpad { .. }) {
            crate::pointer::set_touching(d.found.as_ref().is_some_and(|f| f.kind == Kind::Touchscreen));
        }
        match d.pointer {
            Pointer::Relative => {}
            Pointer::Absolute { x, y } => {
                let scale = |v: i32, (lo, hi): (i32, i32), size: f64| {
                    (v - lo) as f64 / (hi - lo) as f64 * (size - 1.0)
                };
                let (ax, ay) = whole_position(&mut d.at, (ax, ay));
                let panel = self.panel;
                let on_panel = (scale(ax, x, panel.0), scale(ay, y, panel.1));
                self.pos = self.shown_at(super::turn::from_panel(on_panel, panel, self.turns));
                self.clamp();
            }
            Pointer::Touchpad { .. } => {}
        }
    }

    /// The screen turned `turns` quarter turns on a panel `panel` big:
    /// the pointer kept where it was on the panel.
    pub(super) fn turn(&mut self, panel: (usize, usize), turns: u8) {
        let panel = (panel.0 as f64, panel.1 as f64);
        let there = super::turn::to_panel(self.pos, self.panel, self.turns);
        self.panel = panel;
        self.turns = turns;
        let (w, h) = super::turn::turned_size((panel.0 as usize, panel.1 as usize), turns);
        self.bounds = (w as f64, h as f64);
        self.pos = super::turn::from_panel(there, panel, turns);
        self.clamp();
    }

    /// Move the pointer `by`, the mouse itself having gone `raw`; held for
    /// a window, it stays and the window hears of it.
    fn move_by(&mut self, by: (f64, f64), raw: (f64, f64)) {
        let (dx, dy) = by;
        // A mouse or a touchpad moved it: the pointer is shown again.
        if dx != 0.0 || dy != 0.0 {
            crate::pointer::set_touching(false);
        }
        if crate::pointer::held(by, raw) {
            return;
        }
        let was = self.pos;
        self.pos.0 += dx;
        self.pos.1 += dy;
        if self.views.is_empty() {
            self.clamp();
        } else {
            self.pos = spread::moved(was, self.pos, &self.views);
        }
    }

    fn clamp(&mut self) {
        if !self.views.is_empty() {
            self.pos = spread::moved(self.pos, self.pos, &self.views);
            return;
        }
        self.pos.0 = self.pos.0.clamp(0.0, (self.bounds.0 - 1.0).max(0.0));
        self.pos.1 = self.pos.1.clamp(0.0, (self.bounds.1 - 1.0).max(0.0));
    }

    fn key(&mut self, device: usize, code: u16, value: i32) {
        let down = value != 0;
        let touchpad = matches!(self.devices[device].pointer, Pointer::Touchpad { .. });
        let silent = touchpad && self.devices[device].of_controller && crate::pointer::controller_pad().is_none();
        match code {
            // A touchpad's own button, where the whole pad is the button:
            // the secondary one with two fingers on it.
            BTN_LEFT if touchpad => {
                let d = &mut self.devices[device];
                match &mut d.pad {
                    Some(pad) if down => d.pad_button = pad.pressed(),
                    Some(pad) => pad.released(),
                    None => {}
                }
                if !silent || !down {
                    self.buttons.set(d.pad_button, down);
                }
            }
            BTN_LEFT => self.buttons.set(0, down),
            BTN_RIGHT => self.buttons.set(1, down),
            BTN_MIDDLE => self.buttons.set(2, down),
            BTN_TOOL_FINGER | BTN_TOOL_DOUBLETAP | BTN_TOOL_TRIPLETAP | BTN_TOOL_QUADTAP
            | BTN_TOOL_QUINTTAP
                if touchpad =>
            {
                let count = match code {
                    BTN_TOOL_FINGER => 1,
                    BTN_TOOL_DOUBLETAP => 2,
                    BTN_TOOL_TRIPLETAP => 3,
                    BTN_TOOL_QUADTAP => 4,
                    _ => 5,
                };
                if let Some(pad) = &mut self.devices[device].pad {
                    pad.counted(count, down);
                }
            }
            BTN_TOUCH => {
                let now = Instant::now();
                let typing = self
                    .typed
                    .is_some_and(|at| now.duration_since(at) < touchpad::WHILE_TYPING);
                let d = &mut self.devices[device];
                d.touching = down;
                match (&mut d.pad, d.pointer) {
                    // A touchpad's touch is not a click, unless it was a
                    // tap.
                    (Some(pad), _) => {
                        let tapped = pad.touched(down, now, typing);
                        let taps = crate::pointer::tap_to_click() && !silent;
                        match tapped {
                            Some(Tap::Click(button)) if taps => {
                                self.buttons.set(button, true);
                                self.tap = Some((button, now + TAP_HELD));
                            }
                            Some(Tap::Hold) if taps && crate::pointer::tap_drags() => {
                                self.drag = Some(false)
                            }
                            Some(Tap::Release) => self.drag_ends(),
                            _ => {}
                        }
                    }
                    // A screen followed finger by finger: its fingers
                    // press (`fingers_did`). The touch over is every
                    // finger up, whether or not each said so (a virtual
                    // machine's do not).
                    (None, Pointer::Absolute { .. }) if d.fingers.is_some() => {
                        if let Some(fingers) = &mut d.fingers {
                            if down {
                                fingers.touched();
                            } else {
                                fingers.all_up();
                            }
                        }
                    }
                    // A touchscreen's touch is its click.
                    (None, Pointer::Absolute { .. }) => {
                        if down {
                            crate::pointer::set_touching(
                                d.found.as_ref().is_some_and(|f| f.kind == Kind::Touchscreen),
                            );
                        }
                        self.buttons.set(0, down)
                    }
                    _ => {}
                }
            }
            _ => {
                if value == 1 {
                    self.typed = Some(Instant::now());
                    for device in &mut self.devices {
                        if let Some(pad) = &mut device.pad {
                            pad.still();
                        }
                    }
                }
                self.keyboard(code, value)
            }
        }
    }

    fn keyboard(&mut self, code: u16, value: i32) {
        // A layout's AltGr picks a key's third character: it is part of
        // typing, and no program is told Alt is held.
        let third_level = code == KEY_RIGHTALT && layout::is_third_level(code);
        match code {
            KEY_LEFTSHIFT => self.shift[0] = value != 0,
            KEY_RIGHTSHIFT => self.shift[1] = value != 0,
            KEY_LEFTCTRL => self.ctrl[0] = value != 0,
            KEY_RIGHTCTRL => self.ctrl[1] = value != 0,
            KEY_LEFTALT => self.alt[0] = value != 0,
            KEY_RIGHTALT => self.alt[1] = value != 0 && !third_level,
            KEY_CAPSLOCK if value == 1 => {
                self.caps = !self.caps;
                self.leds();
            }
            KEY_NUMLOCK if value == 1 => {
                self.num = !self.num;
                self.leds();
            }
            _ => {}
        }
        let ctrl = self.ctrl.iter().any(|&d| d);
        let alt = self.alt.iter().any(|&d| d);

        // The keyboard is ours, so the kernel no longer sees Ctrl-Alt-Del.
        // Pass it on the way it would have: SIGINT to init, which reboots.
        if code == KEY_DELETE && value == 1 && ctrl && alt {
            // Safety: sending a signal has no memory effects.
            unsafe { libc::kill(1, libc::SIGINT) };
        }

        // The volume and brightness keys and their like: events by name,
        // again for each of the kernel's repeats, so holding one goes on
        // turning the volume.
        if let Some(name) = keymap::named(code) {
            crate::keyboard::push_named(name, value != 0);
            return;
        }

        // What the key types is asked of the layout before the layout
        // counts it as down: 1 = press, 0 = release, 2 = the kernel's
        // auto-repeat, which types the character again and changes nothing.
        let typed = if value == 0 {
            Typed::Text(None)
        } else {
            layout::typed(code)
        };
        if value != 2 {
            layout::moved(code, value == 1);
        }
        if third_level {
            return;
        }

        // Repeats are not new presses: Shine times key repeat itself.
        let mut collector = TextCollector;
        if let Some(key) = keymap::key(code) {
            match value {
                1 => {
                    if !self.held.contains(&key) {
                        self.held.push(key);
                    }
                    collector.set_key_state(key, true);
                }
                0 => {
                    self.held.retain(|&k| k != key);
                    collector.set_key_state(key, false);
                }
                _ => {}
            }
        }

        // Ctrl and Alt combinations are shortcuts, not typing.
        if value == 0 || ctrl || alt {
            return;
        }
        match typed {
            Typed::BuiltIn => {
                let shift = self.shift.iter().any(|&d| d);
                if let Some(ch) = keymap::text(code, shift, self.caps, self.num) {
                    collector.add_char(ch as u32);
                }
            }
            Typed::Text(text) => {
                for ch in text.unwrap_or_default().chars() {
                    collector.add_char(ch as u32);
                }
            }
        }
    }
}

#[cfg(test)]
mod position_tests {
    use super::{Kind, Pointer, starts_at, whole_position};

    #[test]
    fn a_tablet_opened_has_the_pointer_where_it_already_is() {
        let tablet = Pointer::Absolute { x: (0, 32767), y: (0, 32767) };
        let now = |kind, pointer, at| starts_at(Some(kind), pointer, at);
        assert_eq!(now(Kind::Tablet, tablet, (580, 368)), (Some(580), Some(368)));
        assert_eq!(now(Kind::Tablet, tablet, (0, 368)), (Some(0), Some(368)));
        // Never moved yet, a screen, and a mouse.
        assert_eq!(now(Kind::Tablet, tablet, (0, 0)), (None, None));
        assert_eq!(now(Kind::Touchscreen, tablet, (580, 368)), (None, None));
        assert_eq!(now(Kind::Mouse, Pointer::Relative, (0, 0)), (None, None));
    }

    #[test]
    fn a_report_of_one_axis_is_a_position_with_the_other_where_the_device_was() {
        // Opened where it already was: 580 across, 368 down.
        let mut at = (580, 368);
        // Moved straight down: only that axis is said.
        assert_eq!(whole_position(&mut at, (None, Some(566))), (580, 566));
        // Then across, and then both.
        assert_eq!(whole_position(&mut at, (Some(27), None)), (27, 566));
        assert_eq!(whole_position(&mut at, (Some(500), Some(300))), (500, 300));
        assert_eq!(at, (500, 300));
    }
}

/// What is said of `found`, part of a game controller or not.
fn as_told(mut found: Found, of_controller: bool) -> Option<Found> {
    if of_controller {
        if found.kind != Kind::Touchpad {
            return None;
        }
        found.kind = Kind::ControllerTouchpad;
    }
    Some(found)
}

/// Whether the pointer starts as a finger with these devices: a
/// touchscreen, and no mouse, touchpad or drawing tablet.
fn starts_as_finger(kinds: &[Kind]) -> bool {
    kinds.contains(&Kind::Touchscreen)
        && !kinds
            .iter()
            .any(|k| matches!(k, Kind::Mouse | Kind::Touchpad | Kind::Tablet))
}

#[cfg(test)]
mod finger_tests {
    use super::*;

    #[test]
    fn the_pointer_starts_as_a_finger_on_a_touchscreen_alone() {
        // A tablet: its screen and its buttons' keyboard.
        assert!(starts_as_finger(&[Kind::Touchscreen, Kind::Keyboard]));
        // A tablet in its keyboard dock, with a touchpad; a laptop with a
        // touchscreen and a mouse: the pointer as ever.
        assert!(!starts_as_finger(&[Kind::Touchscreen, Kind::Keyboard, Kind::Touchpad]));
        assert!(!starts_as_finger(&[Kind::Touchscreen, Kind::Mouse]));
        // No touchscreen at all.
        assert!(!starts_as_finger(&[Kind::Keyboard, Kind::Mouse]));
        assert!(!starts_as_finger(&[]));
    }
}

#[cfg(test)]
mod game_tests {
    use super::*;

    fn keys(codes: &[u16]) -> impl Fn(u16) -> bool + '_ {
        move |code| codes.contains(&code)
    }

    #[test]
    fn game_controllers_are_left_to_games() {
        // A DualShock 4 on hid-generic (joystick buttons), on its own
        // driver (gamepad buttons), an Xbox controller (xpad).
        assert!(for_games(keys(&[0x120, 0x121, 0x12b]), false));
        assert!(for_games(keys(&[0x130, 0x131, 0x133, 0x134, 0x13a, 0x13b]), false));
        // Its motion sensors: no buttons, only where it is turned.
        assert!(for_games(keys(&[]), true));
    }

    #[test]
    fn a_controller_is_in_use_when_pressed_or_pushed_from_rest() {
        // A stick from 0 to 255 resting at 128, a trigger resting at 0,
        // the cross from -1 to 1.
        let axes = [(0x00, 128, pushed_by(0, 255)), (0x02, 0, pushed_by(0, 255)), (0x10, 0, pushed_by(-1, 1))];
        assert!(controller_use(&axes, EV_KEY, 0x130, 1), "a button pressed");
        assert!(!controller_use(&axes, EV_KEY, 0x130, 0), "let go of");
        assert!(!controller_use(&axes, EV_KEY, 0x130, 2), "held");
        assert!(!controller_use(&axes, EV_ABS, 0x00, 140), "a stick wandering at rest");
        assert!(controller_use(&axes, EV_ABS, 0x00, 230));
        assert!(controller_use(&axes, EV_ABS, 0x00, 20));
        assert!(controller_use(&axes, EV_ABS, 0x02, 200), "a trigger pulled");
        assert!(controller_use(&axes, EV_ABS, 0x10, -1), "the cross");
        assert!(!controller_use(&axes, EV_ABS, 0x05, 255), "an axis it does not have");
        assert!(!controller_use(&axes, EV_SYN, 0, 0));
    }

    #[test]
    fn a_controller_s_use_goes_on_through_short_pauses() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut play = Some(play_on(None, at(0)));
        play = Some(play_on(play, at(1000)));
        play = Some(play_on(play, at(2200)));
        assert_eq!(play, Some((at(0), at(2200))));
        // A long pause, and it starts again.
        play = Some(play_on(play, at(5000)));
        assert_eq!(play, Some((at(5000), at(5000))));
    }

    #[test]
    fn a_controller_s_parts_are_not_a_touchpad_a_mouse_or_a_keyboard() {
        let found = |kind| Found { kind, built_in: false, name: "Wireless Controller Touchpad".into() };
        let said = |kind, of| as_told(found(kind), of).map(|f| f.kind);
        assert_eq!(said(Kind::Touchpad, true), Some(Kind::ControllerTouchpad));
        assert_eq!(said(Kind::Mouse, true), None);
        assert_eq!(said(Kind::Keyboard, true), None);
        assert_eq!(said(Kind::Touchpad, false), Some(Kind::Touchpad));
        assert_eq!(said(Kind::Mouse, false), Some(Kind::Mouse));
    }

    #[test]
    fn what_points_or_types_is_not_a_games() {
        // A mouse, a tablet with a pen, a touchscreen, a keyboard.
        assert!(!for_games(keys(&[BTN_LEFT, BTN_RIGHT]), false));
        assert!(!for_games(keys(&[BTN_TOOL_PEN, BTN_TOUCH]), false));
        assert!(!for_games(keys(&[BTN_TOUCH]), false));
        assert!(!for_games(keys(&[KEY_A, KEY_Z, KEY_ENTER]), false));
        // A controller's touchpad says it is one, and points.
        assert!(!for_games(keys(&[BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER]), false));
        // A keyboard that also says it has a gamepad's buttons.
        assert!(!for_games(keys(&[KEY_A, KEY_Z, 0x130]), false));
    }
}
