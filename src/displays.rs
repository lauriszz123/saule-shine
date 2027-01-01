//! The displays a program on the bare screen draws on: `Displays`.
//!
//! There is one frame, as ever, and [`arrange`](displays_arrange) says which
//! part of it each display shows: parts beside each other for one desktop
//! over several, the same part for a mirror. Until a program arranges them,
//! every display shows all of the frame, as large as fits: a projector
//! plugged into a laptop mirrors it, whatever runs.
//!
//! In a window on another desktop that desktop has the displays, and the
//! list is empty.

use std::sync::Mutex;

use saule_sdk::prelude::*;
use saule_sdk::saule_export;

use crate::state;

/// A rectangle in whole pixels: a part of the frame, or of a panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct View {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl View {
    pub(crate) fn whole((w, h): (usize, usize)) -> View {
        View { x: 0, y: 0, w, h }
    }

    /// Whether the pointer at `(x, y)` is in it.
    pub(crate) fn holds(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x as f64 && y >= self.y as f64 && x < (self.x + self.w) as f64 && y < (self.y + self.h) as f64
    }
}

/// A display there is.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Found {
    /// Which it is, the same whenever and wherever it is plugged in, by
    /// its EDID.
    pub(crate) id: String,
    /// As it names itself; empty where it does not (most laptops' panels).
    pub(crate) name: String,
    /// The socket it is in ("HDMI-A-1").
    pub(crate) place: String,
    /// Part of the machine, not plugged into it.
    pub(crate) built_in: bool,
    pub(crate) pixels: (usize, usize),
    pub(crate) rate: f64,
    pub(crate) millimetres: Option<(usize, usize)>,
    /// Width, height and rate of each mode it has.
    pub(crate) modes: Vec<(usize, usize, f64)>,
    /// The part of the frame it shows; none while it shows nothing.
    pub(crate) view: Option<View>,
}

struct List {
    all: Vec<Found>,
    /// How often it has changed.
    changes: i64,
    /// The largest frame there can be, along either side; 0 for no limit.
    largest: usize,
}

static LIST: Mutex<List> = Mutex::new(List { all: Vec::new(), changes: 0, largest: 0 });

fn list() -> std::sync::MutexGuard<'static, List> {
    LIST.lock().unwrap_or_else(|e| e.into_inner())
}

/// The displays there are now, from what draws on them.
pub(crate) fn set(all: Vec<Found>, largest: usize) {
    let mut list = list();
    list.largest = largest;
    if list.all != all {
        list.all = all;
        list.changes += 1;
    }
}

/// The parts of the frame they show, in place of those they had: a test's
/// displays, arranged. False where one of them is not there.
pub(crate) fn set_views(views: &[(String, View)]) -> bool {
    let (mut all, largest) = {
        let list = list();
        (list.all.clone(), list.largest)
    };
    if !views.iter().all(|(id, _)| all.iter().any(|d| d.id == *id)) {
        return false;
    }
    for display in &mut all {
        display.view = views.iter().find(|(id, _)| *id == display.id).map(|(_, view)| *view);
    }
    set(all, largest);
    true
}

/// A test's display set to another mode, whichever it is asked for.
pub(crate) fn set_pixels(id: &str, pixels: (usize, usize), rate: f64) -> bool {
    let (mut all, largest) = {
        let list = list();
        (list.all.clone(), list.largest)
    };
    let Some(display) = all.iter_mut().find(|d| d.id == id) else {
        return false;
    };
    (display.pixels, display.rate) = (pixels, rate);
    set(all, largest);
    true
}

/// One display as `Displays.list` has it.
fn row(d: &Found) -> String {
    let place = if d.built_in { "built-in" } else { "connected" };
    let millimetres = d.millimetres.map(|(w, h)| format!("{w}x{h}")).unwrap_or_default();
    let view = d.view.map(|v| format!("{} {} {} {}", v.x, v.y, v.w, v.h)).unwrap_or_default();
    format!(
        "{}\t{}\t{}\t{place}\t{}x{}\t{:.2}\t{millimetres}\t{}\t{view}",
        d.id,
        d.name.replace('\t', " "),
        d.place,
        d.pixels.0,
        d.pixels.1,
        d.rate,
        crate::window::suited_scale(d.pixels, d.millimetres),
    )
}

/// The parts `places` name: `"id<TAB>x y w h"` each.
fn parts(places: &[String]) -> Result<Vec<(String, View)>, String> {
    places
        .iter()
        .map(|text| {
            let wrong = || format!("Displays.arrange: expected \"id<TAB>x y w h\", got {text:?}");
            let (id, view) = text.split_once('\t').ok_or_else(wrong)?;
            let n: Vec<usize> = view.split_whitespace().map_while(|n| n.parse().ok()).collect();
            match n[..] {
                [x, y, w, h] if w > 0 && h > 0 => Ok((id.to_string(), View { x, y, w, h })),
                _ => Err(wrong()),
            }
        })
        .collect()
}

/// `Displays.list()` — each display as nine texts with a tab between them:
/// `id`, `name`, socket (`"HDMI-A-1"`), `built-in` or `connected`, its
/// pixels (`"1920x1080"`), its refresh rate in hertz (`"59.94"`), its size
/// in millimetres (`"344x194"`, empty where it does not say), the scale
/// that suits it, and the part of the frame it shows (`"x y w h"`, empty
/// while it shows nothing). The first is the one the program started on.
/// Empty in a window on another desktop.
#[saule_export(class = "Displays", name = "list")]
fn displays_list() -> Result<STable<SString>, String> {
    let table = STable::new();
    for display in &list().all {
        table.push(row(display))?;
    }
    Ok(table)
}

/// `Displays.changes()` — a number that is another whenever `list` says
/// something else: one plugged in or out, or set another way. For asking
/// every frame.
#[saule_export(class = "Displays", name = "changes")]
fn displays_changes() -> i64 {
    list().changes
}

/// `Displays.modes(id)` — what the display can be set to, each
/// `"1920x1080 59.94"`, as it lists them itself.
#[saule_export(class = "Displays", name = "modes")]
fn displays_modes(id: String) -> Result<STable<SString>, String> {
    let table = STable::new();
    if let Some(display) = list().all.iter().find(|d| d.id == id) {
        for (w, h, rate) in &display.modes {
            table.push(format!("{w}x{h} {rate:.2}"))?;
        }
    }
    Ok(table)
}

/// `Displays.largest()` — the most pixels a frame can have along either
/// side on the graphics chip that draws it, or 0 where there is no limit.
#[saule_export(class = "Displays", name = "largest")]
fn displays_largest() -> i64 {
    list().largest as i64
}

/// `Displays.arrange(width, height, places)` — draw one frame `width` by
/// `height` over the displays, each place a display's `id`, a tab, and the
/// part of the frame it shows: `"x y w h"`. A part that is not the
/// display's own size is shown as large as fits. One not named is turned
/// off. The frame has its new size from the next `Window.pollEvents`,
/// which reports it `resized`. False, with nothing changed, where the
/// frame is too large for the chip or there are no such displays; and
/// false where one of them could not be lit, the others arranged.
#[saule_export(class = "Displays", name = "arrange")]
fn displays_arrange(width: i64, height: i64, places: Vec<String>) -> Result<bool, String> {
    if width <= 0 || height <= 0 || places.is_empty() {
        return Err("Displays.arrange: the frame needs a size, and at least one display".into());
    }
    let (size, places) = ((width as usize, height as usize), parts(&places)?);
    let largest = list().largest;
    if largest > 0 && size.0.max(size.1) > largest {
        return Ok(false);
    }
    state::with(|e| e.arrange_displays(size, &places))
}

/// `Displays.setMode(id, width, height, rate)` — set the display to one of
/// its `modes`, the one of that size whose rate is nearest. False, with the
/// display as it was, where it has none or the driver refuses it.
#[saule_export(class = "Displays", name = "setMode")]
fn displays_set_mode(id: String, width: i64, height: i64, rate: f64) -> Result<bool, String> {
    if width <= 0 || height <= 0 {
        return Ok(false);
    }
    state::with(|e| e.set_display_mode(&id, (width as usize, height as usize), rate))
}

/// A display from the text [`row`] makes of one: a test's. A tenth part has
/// the modes it can be set to besides its own, with commas between them.
pub(crate) fn from_row(text: &str) -> Option<Found> {
    let part: Vec<&str> = text.split('\t').collect();
    let pair = |text: &str| -> Option<(usize, usize)> {
        let (w, h) = text.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    };
    let pixels = pair(part.get(4)?)?;
    let rate: f64 = part.get(5)?.parse().ok()?;
    let mut modes = vec![(pixels.0, pixels.1, rate)];
    for mode in part.get(9).iter().flat_map(|text| text.split(',')) {
        let (size, rate) = mode.split_once(' ')?;
        let size = pair(size)?;
        modes.push((size.0, size.1, rate.parse().ok()?));
    }
    Some(Found {
        id: part[0].to_string(),
        name: part[1].to_string(),
        place: part[2].to_string(),
        built_in: part[3] == "built-in",
        pixels,
        rate,
        millimetres: part.get(6).and_then(|text| pair(text)),
        modes,
        view: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> Found {
        Found {
            id: "DEL-a0b1-7".into(),
            name: "DELL U2415".into(),
            place: "HDMI-A-1".into(),
            pixels: (1920, 1200),
            rate: 59.95,
            millimetres: Some((518, 324)),
            modes: vec![(1920, 1200, 59.95)],
            view: Some(View { x: 1920, y: 0, w: 1920, h: 1200 }),
            ..Found::default()
        }
    }

    #[test]
    fn a_display_is_said_in_nine_parts() {
        assert_eq!(
            row(&monitor()),
            "DEL-a0b1-7\tDELL U2415\tHDMI-A-1\tconnected\t1920x1200\t59.95\t518x324\t1\t1920 0 1920 1200"
        );
        let read = from_row(&row(&monitor())).unwrap();
        assert_eq!(Found { view: monitor().view, ..read }, monitor());
    }

    #[test]
    fn places_are_read_and_wrong_ones_refused() {
        let places = parts(&["eDP-1\t0 0 1280 800".into()]).unwrap();
        assert_eq!(places, [("eDP-1".to_string(), View { x: 0, y: 0, w: 1280, h: 800 })]);
        for wrong in ["eDP-1", "eDP-1\t0 0 1280", "eDP-1\t0 0 0 800", "eDP-1\t0 0 -1 800"] {
            assert!(parts(&[wrong.into()]).is_err(), "{wrong}");
        }
    }
}
