//! A game controller that a program makes and works itself: drawn on a
//! touchscreen, its sticks and buttons under fingers, and to every game a
//! controller like any other (`TouchController.open()`,
//! `TouchController.button(name, down)`, `TouchController.axis(name,
//! value)`, `TouchController.close()`).
//!
//! Made through the kernel's `/dev/uinput`, which a program may open only
//! where the system lets it: `open` says whether there is one. It is named
//! [`NAME`], by which Shine knows its own: it is not among the controllers
//! connected (`Controllers`, `Window`'s devices), as nobody connected one.
//! To games it has the numbers of an Xbox 360 controller, which every one
//! that reads controllers knows the buttons of.
//!
//! On Linux only; elsewhere `open` is always false.

use saule_sdk::saule_export;

/// What it is called.
pub(crate) const NAME: &str = "Saule Touch Controller";

/// `TouchController.open()` — make the controller, if there is none yet;
/// whether there is one.
#[saule_export(class = "TouchController", name = "open")]
fn touch_controller_open() -> bool {
    made::open()
}

/// `TouchController.close()` — take it away, as one unplugged.
#[saule_export(class = "TouchController", name = "close")]
fn touch_controller_close() {
    made::close();
}

/// `TouchController.isOpen()` — whether there is one.
#[saule_export(class = "TouchController", name = "isOpen")]
fn touch_controller_is_open() -> bool {
    made::is_open()
}

/// `TouchController.button(name, down)` — press or let go of a button, by
/// what is on it: `a`, `b`, `x`, `y`, `up`, `down`, `left`, `right` (the
/// cross), `l1`, `r1`, `l2`, `r2`, `l3`, `r3` (the sticks pressed),
/// `select`, `start`. Another name does nothing.
#[saule_export(class = "TouchController", name = "button")]
fn touch_controller_button(name: String, down: bool) {
    made::button(&name, down);
}

/// `TouchController.axis(name, value)` — put a stick where it is: `leftx`,
/// `lefty`, `rightx`, `righty`, from -1 (left, up) to 1.
#[saule_export(class = "TouchController", name = "axis")]
fn touch_controller_axis(name: String, value: f64) {
    made::axis(&name, value);
}

/// What each button and stick is to the kernel.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod layout {
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RZ: u16 = 0x05;
    /// How far a stick goes each way, and a trigger.
    pub const STICK: i32 = 32767;
    pub const TRIGGER: i32 = 255;

    /// The keys it has, as an Xbox 360 controller's driver numbers them.
    pub const KEYS: [(&str, u16); 10] = [
        ("a", 0x130),
        ("b", 0x131),
        ("x", 0x133),
        ("y", 0x134),
        ("l1", 0x136),
        ("r1", 0x137),
        ("select", 0x13a),
        ("start", 0x13b),
        ("l3", 0x13d),
        ("r3", 0x13e),
    ];
    /// Its middle button: there for games that count the buttons, never
    /// pressed.
    pub const HOME: u16 = 0x13c;

    pub const STICKS: [(&str, u16); 4] = [("leftx", 0x00), ("lefty", 0x01), ("rightx", 0x03), ("righty", 0x04)];

    /// The axis a button is on, and where it puts it: the triggers, and
    /// the cross, whose ways share one.
    pub fn on_axis(name: &str) -> Option<(u16, i32)> {
        Some(match name {
            "l2" => (ABS_Z, TRIGGER),
            "r2" => (ABS_RZ, TRIGGER),
            "left" => (ABS_HAT0X, -1),
            "right" => (ABS_HAT0X, 1),
            "up" => (ABS_HAT0Y, -1),
            "down" => (ABS_HAT0Y, 1),
            _ => return None,
        })
    }

    pub fn key(name: &str) -> Option<u16> {
        KEYS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code)
    }

    pub fn stick(name: &str, value: f64) -> Option<(u16, i32)> {
        let code = STICKS.iter().find(|(n, _)| *n == name)?.1;
        let value = if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 };
        Some((code, (value * f64::from(STICK)).round() as i32))
    }
}

#[cfg(target_os = "linux")]
mod made {
    use std::ffi::{c_int, c_ulong};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::Mutex;

    use super::{NAME, layout};

    const EV_SYN: u16 = 0;
    const EV_KEY: u16 = 1;
    const EV_ABS: u16 = 3;

    const fn write_request(number: c_ulong, len: c_ulong) -> c_ulong {
        (1 << 30) | (len << 16) | ((b'U' as c_ulong) << 8) | number
    }
    const UI_DEV_CREATE: c_ulong = ((b'U' as c_ulong) << 8) | 1;
    const UI_DEV_SETUP: c_ulong = write_request(3, 92);
    const UI_ABS_SETUP: c_ulong = write_request(4, 28);
    const UI_SET_EVBIT: c_ulong = write_request(100, 4);
    const UI_SET_KEYBIT: c_ulong = write_request(101, 4);

    /// `struct uinput_setup`.
    #[repr(C)]
    struct Setup {
        bus: u16,
        vendor: u16,
        product: u16,
        version: u16,
        name: [u8; 80],
        effects: u32,
    }

    /// `struct uinput_abs_setup`.
    #[repr(C)]
    struct AbsSetup {
        code: u16,
        value: i32,
        minimum: i32,
        maximum: i32,
        fuzz: i32,
        flat: i32,
        resolution: i32,
    }

    static MADE: Mutex<Option<File>> = Mutex::new(None);

    fn make() -> std::io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        let done = |result: c_int| if result < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) };
        // SAFETY (each): an integer argument, which is what the request
        // takes.
        let set = |request: c_ulong, value: u16| done(unsafe { libc::ioctl(fd, request, c_int::from(value)) });
        set(UI_SET_EVBIT, EV_KEY)?;
        set(UI_SET_EVBIT, EV_ABS)?;
        for code in layout::KEYS.iter().map(|(_, code)| *code).chain([layout::HOME]) {
            set(UI_SET_KEYBIT, code)?;
        }
        let sticks = layout::STICKS.iter().map(|(_, code)| (*code, -layout::STICK - 1, layout::STICK));
        let triggers = [layout::ABS_Z, layout::ABS_RZ].into_iter().map(|code| (code, 0, layout::TRIGGER));
        let cross = [layout::ABS_HAT0X, layout::ABS_HAT0Y].into_iter().map(|code| (code, -1, 1));
        for (code, minimum, maximum) in sticks.chain(triggers).chain(cross) {
            let abs = AbsSetup { code, value: 0, minimum, maximum, fuzz: 0, flat: 0, resolution: 0 };
            // SAFETY: reads one `uinput_abs_setup`, which `abs` is.
            done(unsafe { libc::ioctl(fd, UI_ABS_SETUP, &abs) })?;
        }
        let mut name = [0u8; 80];
        name[..NAME.len()].copy_from_slice(NAME.as_bytes());
        const BUS_USB: u16 = 3;
        let setup = Setup { bus: BUS_USB, vendor: 0x045e, product: 0x028e, version: 0x0110, name, effects: 0 };
        // SAFETY: reads one `uinput_setup`, which `setup` is.
        done(unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup) })?;
        // SAFETY: takes no argument.
        done(unsafe { libc::ioctl(fd, UI_DEV_CREATE) })?;
        Ok(file)
    }

    fn made() -> std::sync::MutexGuard<'static, Option<File>> {
        MADE.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn open() -> bool {
        let mut made = made();
        if made.is_none() {
            *made = make().ok();
        }
        made.is_some()
    }

    pub fn is_open() -> bool {
        made().is_some()
    }

    /// The kernel takes the device away as its file is closed.
    pub fn close() {
        *made() = None;
    }

    /// An event and the end of its report, as `struct input_event`s.
    fn say(kind: u16, code: u16, value: i32) {
        const SIZE: usize = std::mem::size_of::<libc::input_event>();
        let mut bytes = [0u8; 2 * SIZE];
        bytes[SIZE - 8..SIZE - 6].copy_from_slice(&kind.to_ne_bytes());
        bytes[SIZE - 6..SIZE - 4].copy_from_slice(&code.to_ne_bytes());
        bytes[SIZE - 4..SIZE].copy_from_slice(&value.to_ne_bytes());
        bytes[2 * SIZE - 8..2 * SIZE - 6].copy_from_slice(&EV_SYN.to_ne_bytes());
        if let Some(file) = made().as_mut() {
            let _ = file.write_all(&bytes);
        }
    }

    pub fn button(name: &str, down: bool) {
        if let Some(code) = layout::key(name) {
            say(EV_KEY, code, i32::from(down));
        } else if let Some((code, value)) = layout::on_axis(name) {
            say(EV_ABS, code, if down { value } else { 0 });
        }
    }

    pub fn axis(name: &str, value: f64) {
        if let Some((code, value)) = layout::stick(name, value) {
            say(EV_ABS, code, value);
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_kernel_s_structures_are_as_long_as_their_requests_say() {
            assert_eq!(std::mem::size_of::<super::Setup>(), 92);
            assert_eq!(std::mem::size_of::<super::AbsSetup>(), 28);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod made {
    pub fn open() -> bool {
        false
    }

    pub fn is_open() -> bool {
        false
    }

    pub fn close() {}

    pub fn button(_name: &str, _down: bool) {}

    pub fn axis(_name: &str, _value: f64) {}
}

#[cfg(test)]
mod tests {
    use super::layout;

    #[test]
    fn a_stick_goes_all_the_way_and_no_further() {
        assert_eq!(layout::stick("leftx", -1.0), Some((0, -32767)));
        assert_eq!(layout::stick("righty", 2.0), Some((4, 32767)));
        assert_eq!(layout::stick("lefty", f64::NAN), Some((1, 0)));
        assert_eq!(layout::stick("nose", 1.0), None);
    }

    #[test]
    fn every_button_is_a_key_or_on_an_axis() {
        for name in ["a", "b", "x", "y", "l1", "r1", "l2", "r2", "l3", "r3", "select", "start", "up", "down", "left", "right"] {
            assert!(layout::key(name).is_some() != layout::on_axis(name).is_some(), "{name}");
        }
    }
}
