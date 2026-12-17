//! Game controllers, read as they stand now: which are connected, which
//! buttons are down, where the sticks and the triggers are
//! (`Controllers.list()`, `Controllers.down(id)`, `Controllers.axis(id,
//! name)`).
//!
//! Read from the kernel's input devices beside whatever else reads them:
//! nothing is grabbed, and a game hears all of it as before. Asked rather
//! than told: each answer is the device's state as it is asked for
//! (`EVIOCGKEY`, `EVIOCGABS`), so nothing is kept up with in between, and a
//! program that does not ask costs nothing.
//!
//! On Linux only; elsewhere there are none.

use saule_sdk::prelude::*;
use saule_sdk::saule_export;

/// `Controllers.list()` — each game controller connected as
/// `"id<TAB>family<TAB>name"`: family is `playstation`, `xbox`, `nintendo`
/// or `other`, for what its buttons are called.
#[saule_export(class = "Controllers", name = "list")]
fn controllers_list() -> Result<STable<SString>, String> {
    let table = STable::new();
    for (id, family, name) in read::list() {
        table.push(format!("{id}\t{family}\t{name}"))?;
    }
    Ok(table)
}

/// `Controllers.down(id)` — the buttons of controller `id` held down now,
/// by where they are: `south`, `east`, `west`, `north` (the four on the
/// right), `up`, `down`, `left`, `right` (the cross), `l1`, `r1`, `l2`,
/// `r2`, `l3`, `r3` (the sticks pressed), `select`, `start`, `home`. Empty
/// for one that is gone.
#[saule_export(class = "Controllers", name = "down")]
fn controllers_down(id: String) -> Result<STable<SString>, String> {
    let table = STable::new();
    for name in read::down(&id) {
        table.push(name.to_string())?;
    }
    Ok(table)
}

/// `Controllers.axis(id, name)` — where a stick or a trigger of controller
/// `id` is: `leftx`, `lefty`, `rightx`, `righty` from -1 (left, up) to 1,
/// `l2` and `r2` from 0 to 1 (pulled in full). 0 for one it does not have.
#[saule_export(class = "Controllers", name = "axis")]
fn controllers_axis(id: String, name: String) -> f64 {
    read::axis(&id, &name)
}

/// Where each axis and button is, by the kernel's codes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod layout {
    const ABS_X: u16 = 0x00;
    const ABS_Y: u16 = 0x01;
    const ABS_Z: u16 = 0x02;
    const ABS_RX: u16 = 0x03;
    const ABS_RY: u16 = 0x04;
    const ABS_RZ: u16 = 0x05;
    const ABS_GAS: u16 = 0x09;
    const ABS_BRAKE: u16 = 0x0a;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;

    /// What made it, by its USB or Bluetooth vendor.
    pub fn family(vendor: u16) -> &'static str {
        match vendor {
            0x054c => "playstation",
            0x045e => "xbox",
            0x057e => "nintendo",
            _ => "other",
        }
    }

    /// The button `code` is, by its place. The kernel names the four by
    /// place too, but Xbox's driver goes by the letters on them, of which
    /// X and Y are the other way round.
    pub fn button(code: u16, family: &str) -> Option<&'static str> {
        let by_letter = !matches!(family, "playstation" | "nintendo");
        Some(match code {
            0x130 => "south",
            0x131 => "east",
            0x133 if by_letter => "west",
            0x133 => "north",
            0x134 if by_letter => "north",
            0x134 => "west",
            0x136 => "l1",
            0x137 => "r1",
            0x138 => "l2",
            0x139 => "r2",
            0x13a => "select",
            0x13b => "start",
            0x13c => "home",
            0x13d => "l3",
            0x13e => "r3",
            0x220 => "up",
            0x221 => "down",
            0x222 => "left",
            0x223 => "right",
            _ => return None,
        })
    }

    /// The axis `name` is, on a controller that `has` these: the right
    /// stick is RX and RY with the triggers Z and RZ, or (an Xbox
    /// controller over Bluetooth) Z and RZ with the triggers the brake
    /// and the gas.
    pub fn axis(name: &str, has: impl Fn(u16) -> bool) -> Option<u16> {
        let pedals = has(ABS_GAS) && has(ABS_BRAKE) && !has(ABS_RX);
        let code = match name {
            "leftx" => ABS_X,
            "lefty" => ABS_Y,
            "rightx" if pedals => ABS_Z,
            "righty" if pedals => ABS_RZ,
            "rightx" => ABS_RX,
            "righty" => ABS_RY,
            "l2" if pedals => ABS_BRAKE,
            "r2" if pedals => ABS_GAS,
            "l2" => ABS_Z,
            "r2" => ABS_RZ,
            _ => return None,
        };
        has(code).then_some(code)
    }

    /// `value` on an axis from `least` to `most`: from -1 to 1, the middle
    /// 0, or for a trigger from 0 to 1.
    pub fn place(value: i32, least: i32, most: i32, trigger: bool) -> f64 {
        if most <= least {
            return 0.0;
        }
        let part = (f64::from(value) - f64::from(least)) / (f64::from(most) - f64::from(least));
        let part = part.clamp(0.0, 1.0);
        if trigger { part } else { part * 2.0 - 1.0 }
    }
}

#[cfg(target_os = "linux")]
mod read {
    use std::collections::HashMap;
    use std::ffi::c_ulong;
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::Mutex;

    use super::layout;

    const EV_KEY: u16 = 0x01;
    const EV_ABS: u16 = 0x03;
    const KEYS: usize = 96;

    struct Open {
        file: File,
        family: &'static str,
        name: String,
        /// The axes it has, and the least and most of each.
        axes: HashMap<u16, (i32, i32)>,
    }

    /// Those open, by their node's name (`event12`): opened when first
    /// listed, closed when gone.
    static OPEN: Mutex<Option<HashMap<String, Open>>> = Mutex::new(None);

    fn request(number: c_ulong, len: usize) -> c_ulong {
        (2 << 30) | ((len as c_ulong) << 16) | (0x45 << 8) | number
    }

    fn has(bits: &[u8], code: u16) -> bool {
        bits.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0)
    }

    /// An axis's value, least and most.
    fn axis_now(file: &File, code: u16) -> Option<(i32, i32, i32)> {
        let mut info = [0i32; 6];
        // SAFETY: the request writes one `input_absinfo`, six `i32`s.
        let done = unsafe { libc::ioctl(file.as_raw_fd(), request(0x40 + c_ulong::from(code), 24), info.as_mut_ptr()) };
        (done >= 0).then_some((info[0], info[1], info[2]))
    }

    fn open(node: &std::path::Path) -> Option<Open> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(node)
            .ok()?;
        let fd = file.as_raw_fd();
        let mut keys = [0u8; KEYS];
        let mut abs = [0u8; 8];
        let mut prop = [0u8; 8];
        let mut name = [0u8; 128];
        let mut id = [0u16; 4];
        // SAFETY: each request writes at most the length encoded in it into
        // the array passed, which is that long.
        unsafe {
            libc::ioctl(fd, request(0x20 + c_ulong::from(EV_KEY), keys.len()), keys.as_mut_ptr());
            libc::ioctl(fd, request(0x20 + c_ulong::from(EV_ABS), abs.len()), abs.as_mut_ptr());
            libc::ioctl(fd, request(0x09, prop.len()), prop.as_mut_ptr());
            libc::ioctl(fd, request(0x06, name.len() - 1), name.as_mut_ptr());
            libc::ioctl(fd, request(0x02, 8), id.as_mut_ptr());
        }
        // Its buttons' device, not its motion sensors' or its touchpad's.
        const ACCELEROMETER: u16 = 0x06;
        if has(&prop, ACCELEROMETER) || !crate::devices::controls(|code| has(&keys, code)) {
            return None;
        }
        let axes = (0..0x2f)
            .filter(|&code| has(&abs, code))
            .filter_map(|code| axis_now(&file, code).map(|(_, least, most)| (code, (least, most))))
            .collect();
        let length = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = String::from_utf8_lossy(&name[..length]).trim().to_string();
        // One drawn on the screen: nobody connected it.
        if name == crate::touch_controller::NAME {
            return None;
        }
        Some(Open {
            file,
            family: layout::family(id[1]),
            name,
            axes,
        })
    }

    fn with<T>(id: &str, f: impl FnOnce(&Open) -> Option<T>) -> Option<T> {
        OPEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(id).and_then(f)
    }

    pub fn list() -> Vec<(String, &'static str, String)> {
        let mut guard = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let known = guard.get_or_insert_with(HashMap::new);
        // One unplugged answers nothing any more.
        known.retain(|_, pad| {
            let mut id = [0u16; 4];
            // SAFETY: writes one `input_id`, four `u16`s.
            unsafe { libc::ioctl(pad.file.as_raw_fd(), request(0x02, 8), id.as_mut_ptr()) >= 0 }
        });
        for entry in std::fs::read_dir("/dev/input").into_iter().flatten().flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if id.starts_with("event")
                && !known.contains_key(&id)
                && let Some(pad) = open(&entry.path())
            {
                known.insert(id, pad);
            }
        }
        let mut all: Vec<_> = known.iter().map(|(id, pad)| (id.clone(), pad.family, pad.name.clone())).collect();
        // In the order they were connected: `event9` before `event12`.
        all.sort_by_key(|(id, _, _)| (id.len(), id.clone()));
        all
    }

    pub fn down(id: &str) -> Vec<&'static str> {
        with(id, |pad| {
            let mut keys = [0u8; KEYS];
            // SAFETY: `EVIOCGKEY` writes at most the length encoded in it.
            let done = unsafe { libc::ioctl(pad.file.as_raw_fd(), request(0x18, keys.len()), keys.as_mut_ptr()) };
            if done < 0 {
                return None;
            }
            let mut all: Vec<&'static str> = (0..(KEYS as u16) * 8)
                .filter(|&code| has(&keys, code))
                .filter_map(|code| layout::button(code, pad.family))
                .collect();
            // The cross as an axis each way, on most.
            for (code, less, more) in [(layout::ABS_HAT0X, "left", "right"), (layout::ABS_HAT0Y, "up", "down")] {
                if pad.axes.contains_key(&code)
                    && let Some((value, _, _)) = axis_now(&pad.file, code)
                {
                    if value < 0 {
                        all.push(less);
                    } else if value > 0 {
                        all.push(more);
                    }
                }
            }
            Some(all)
        })
        .unwrap_or_default()
    }

    pub fn axis(id: &str, name: &str) -> f64 {
        with(id, |pad| {
            let code = layout::axis(name, |code| pad.axes.contains_key(&code))?;
            let (least, most) = *pad.axes.get(&code)?;
            let (value, _, _) = axis_now(&pad.file, code)?;
            Some(layout::place(value, least, most, matches!(name, "l2" | "r2")))
        })
        .unwrap_or(0.0)
    }
}

#[cfg(not(target_os = "linux"))]
mod read {
    pub fn list() -> Vec<(String, &'static str, String)> {
        Vec::new()
    }

    pub fn down(_id: &str) -> Vec<&'static str> {
        Vec::new()
    }

    pub fn axis(_id: &str, _name: &str) -> f64 {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::layout::*;

    #[test]
    fn the_four_buttons_are_named_by_where_they_are() {
        // hid-playstation: the triangle is BTN_NORTH, the square BTN_WEST.
        assert_eq!(button(0x133, "playstation"), Some("north"));
        assert_eq!(button(0x134, "playstation"), Some("west"));
        // xpad: X, on the left, is BTN_X, the same number as BTN_NORTH.
        assert_eq!(button(0x133, "xbox"), Some("west"));
        assert_eq!(button(0x134, "xbox"), Some("north"));
        assert_eq!(button(0x130, "other"), Some("south"));
        assert_eq!(button(0x110, "xbox"), None);
    }

    #[test]
    fn the_right_stick_is_found_whichever_axes_it_has() {
        let usual = |code: u16| code <= 0x05;
        assert_eq!(axis("rightx", usual), Some(0x03));
        assert_eq!(axis("l2", usual), Some(0x02));
        let bluetooth = |code: u16| matches!(code, 0x00 | 0x01 | 0x02 | 0x05 | 0x09 | 0x0a);
        assert_eq!(axis("rightx", bluetooth), Some(0x02));
        assert_eq!(axis("righty", bluetooth), Some(0x05));
        assert_eq!(axis("l2", bluetooth), Some(0x0a));
        assert_eq!(axis("rightx", |code| code < 2), None);
    }

    #[test]
    fn an_axis_goes_from_end_to_end() {
        assert_eq!(place(0, 0, 255, false), -1.0);
        assert_eq!(place(255, 0, 255, false), 1.0);
        assert_eq!(place(0, -32768, 32767, false).abs() < 0.001, true);
        assert_eq!(place(0, 0, 255, true), 0.0);
        assert_eq!(place(255, 0, 255, true), 1.0);
        assert_eq!(place(3, 5, 5, false), 0.0);
    }
}
