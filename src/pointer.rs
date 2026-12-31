//! How the pointer feels: its speed, the wheel's speed and direction, and
//! which button is the primary one. The window manager sets these from
//! Settings; every backend's buttons and wheel go through them before a
//! program sees them, so the window manager's own views and the apps it
//! passes the mouse on to all feel the same.
//!
//! The pointer's speed only reaches mice and touchpads Shine moves itself
//! (the bare screen: see `state::console::input`). In a window on another
//! desktop, that desktop moves the pointer.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use saule_sdk::saule_export;

#[derive(Clone, Copy)]
struct Feel {
    speed: f64,
    scroll: f64,
    natural: bool,
    swapped: bool,
    /// A touchpad's own: fingers are not a mouse, and somebody with both
    /// wants each its own way.
    pad_speed: f64,
    pad_scroll: f64,
    pad_natural: bool,
    tap: bool,
    /// Whether a game controller's touchpad moves the pointer, and how far.
    controller_pad: bool,
    controller_pad_speed: f64,
    /// A mouse moved fast goes further; a tap and a touch drags; a scroll
    /// let go of while moving carries on.
    quick: bool,
    tap_drag: bool,
    coasts: bool,
    /// How much further a wheel turned fast scrolls, 0 (not at all) to 1
    /// (see [`wheel`]).
    scroll_quick: f64,
}

static FEEL: Mutex<Feel> = Mutex::new(Feel {
    speed: 1.0,
    scroll: 1.0,
    natural: false,
    swapped: false,
    pad_speed: 1.0,
    pad_scroll: 1.0,
    pad_natural: false,
    tap: true,
    controller_pad: true,
    controller_pad_speed: 1.0,
    quick: true,
    tap_drag: true,
    coasts: true,
    scroll_quick: 0.0,
});

/// The wheel's pace, for its acceleration: when it last turned, which way,
/// and how many notches a second it has been turning.
struct Turning {
    at: Option<std::time::Instant>,
    up: bool,
    rate: f64,
}

static TURNING: Mutex<Turning> = Mutex::new(Turning {
    at: None,
    up: false,
    rate: 0.0,
});

/// How many times further a wheel turned at `rate` notches a second goes
/// with acceleration `quick` (0 to 1): as it turns below a gentle turn's
/// pace, one notch a notch, where a line is read; rising to six times as
/// far at full acceleration for a spin of the wheel, so that a long page
/// is crossed in one.
pub(crate) fn scroll_quickened(rate: f64, quick: f64) -> f64 {
    const FROM: f64 = 8.0;
    const TO: f64 = 40.0;
    const MOST: f64 = 6.0;
    1.0 + quick.clamp(0.0, 1.0) * (MOST - 1.0) * ((rate - FROM) / (TO - FROM)).clamp(0.0, 1.0)
}

/// The wheel's pace, as `notches` more come at `now`: a pause of a third
/// of a second, or a turn the other way, starts it again.
fn turning(notches: f64, now: std::time::Instant) -> f64 {
    let mut turning = TURNING.lock().unwrap_or_else(|e| e.into_inner());
    let up = notches > 0.0;
    let gap = turning.at.map(|at| now.duration_since(at).as_secs_f64());
    turning.rate = match gap {
        Some(gap) if gap < 0.33 && up == turning.up => {
            let now_rate = notches.abs() / gap.max(0.004);
            0.6 * turning.rate + 0.4 * now_rate
        }
        _ => 0.0,
    };
    turning.at = Some(now);
    turning.up = up;
    turning.rate
}

fn feel() -> Feel {
    *FEEL.lock().unwrap_or_else(|e| e.into_inner())
}

fn change(f: impl FnOnce(&mut Feel)) {
    f(&mut FEEL.lock().unwrap_or_else(|e| e.into_inner()));
}

/// How far the pointer goes for a mouse's movement.
pub(crate) fn speed() -> f64 {
    feel().speed
}

/// Whether a mouse moved fast goes further ([`quickened`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn quickens() -> bool {
    feel().quick
}

/// Whether a touch straight after a tap holds the tap's button.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn tap_drags() -> bool {
    feel().tap_drag
}

/// Whether a scroll let go of while moving carries on.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn coasts() -> bool {
    feel().coasts
}

/// How much further a mouse moved at `speed`, in its counts a second,
/// takes the pointer than its counts say: nothing further when slow,
/// where a pixel is aimed at, rising to twice as far for a sweep of the
/// arm, so that the screen is crossed without lifting the mouse.
///
/// A mouse counts about forty to the millimetre: 400 a second is a
/// centimetre a second, the hand placing the pointer; 1900 is a quick
/// flick of the wrist.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn quickened(speed: f64) -> f64 {
    const FROM: f64 = 400.0;
    const TO: f64 = 1900.0;
    const MOST: f64 = 2.0;
    1.0 + (MOST - 1.0) * ((speed - FROM) / (TO - FROM)).clamp(0.0, 1.0)
}

/// How far the pointer goes for a finger's movement on a touchpad.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn pad_speed() -> f64 {
    feel().pad_speed
}

/// How far the pointer goes for a finger's movement on a game controller's
/// touchpad; none when it does not move the pointer.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn controller_pad() -> Option<f64> {
    let feel = feel();
    feel.controller_pad.then_some(feel.controller_pad_speed)
}

/// Whether a tap on a touchpad is a click.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn tap_to_click() -> bool {
    feel().tap
}

/// Two fingers' scrolling on a touchpad, in a wheel's notches, as what a
/// wheel would have to turn for [`wheel`] to make the touchpad's own
/// speed and direction of it: the two are added up before they are
/// reported, and [`wheel`] is applied to the sum.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn pad_wheel((x, y): (f64, f64)) -> (f64, f64) {
    let feel = feel();
    let wheel = if feel.natural { -feel.scroll } else { feel.scroll };
    let pad = if feel.pad_natural { -feel.pad_scroll } else { feel.pad_scroll };
    (x * pad / wheel, y * pad / wheel)
}

/// The buttons as the program should see them: left and right swapped for
/// a left hand.
pub(crate) fn buttons(mut buttons: [bool; 3]) -> [bool; 3] {
    if feel().swapped {
        buttons.swap(0, 1);
    }
    buttons
}

/// Which of the device's buttons (0 to 2) the program's `button` is: see
/// [`buttons`].
pub(crate) fn slot(button: usize) -> usize {
    match button {
        0 | 1 if feel().swapped => 1 - button,
        _ => button,
    }
}

/// The wheel as the program should see it: faster or slower, and turned
/// the other way for natural scrolling (the content follows the fingers).
pub(crate) fn wheel((x, y): (f64, f64)) -> (f64, f64) {
    let feel = feel();
    let mut k = if feel.natural { -feel.scroll } else { feel.scroll };
    if feel.scroll_quick > 0.0 && (x != 0.0 || y != 0.0) {
        let notches = if y.abs() >= x.abs() { y } else { x };
        k *= scroll_quickened(turning(notches, std::time::Instant::now()), feel.scroll_quick);
    }
    (x * k, y * k)
}

/// `Mouse.setScrollAcceleration(amount)` — how much further the wheel
/// scrolls turned fast: 0 not at all, every notch as far, to 1, a spin of
/// the wheel six times as far as its notches. Kept to 0–1.
#[saule_export(class = "Mouse", name = "setScrollAcceleration")]
fn mouse_set_scroll_acceleration(amount: f64) {
    change(|f| f.scroll_quick = amount.clamp(0.0, 1.0));
}

/// `Mouse.setPointerSpeed(speed)` — how far the pointer goes for a mouse's
/// movement: 1 as the mouse reports it, 2 twice as far. Kept to 0.1–5.
#[saule_export(class = "Mouse", name = "setPointerSpeed")]
fn mouse_set_pointer_speed(speed: f64) {
    change(|f| f.speed = speed.clamp(0.1, 5.0));
}

/// `Mouse.setScrollSpeed(speed)` — how far the wheel scrolls: 1 as it
/// turns, 2 twice as far. Kept to 0.1–5.
#[saule_export(class = "Mouse", name = "setScrollSpeed")]
fn mouse_set_scroll_speed(speed: f64) {
    change(|f| f.scroll = speed.clamp(0.1, 5.0));
}

/// `Mouse.setNaturalScrolling(on)` — the wheel the other way round, so
/// what is scrolled moves the way the fingers do.
#[saule_export(class = "Mouse", name = "setNaturalScrolling")]
fn mouse_set_natural_scrolling(on: bool) {
    change(|f| f.natural = on);
}

/// `Mouse.setButtonsSwapped(on)` — the right button is the primary one,
/// for a left hand: what it presses arrives as button 1.
#[saule_export(class = "Mouse", name = "setButtonsSwapped")]
fn mouse_set_buttons_swapped(on: bool) {
    change(|f| f.swapped = on);
}

/// `Mouse.setTouchpadSpeed(speed)` — how far the pointer goes for a
/// finger's movement on a touchpad: 1 is the pad's width for about the
/// screen's. Kept to 0.1–5.
#[saule_export(class = "Mouse", name = "setTouchpadSpeed")]
fn mouse_set_touchpad_speed(speed: f64) {
    change(|f| f.pad_speed = speed.clamp(0.1, 5.0));
}

/// `Mouse.setControllerTouchpad(on, speed)` — whether the touchpad of a game
/// controller (a PlayStation one's) moves the pointer, clicks and scrolls,
/// and how far it takes it, as `Mouse.setTouchpadSpeed` has it for a
/// touchpad. It does unless turned off.
#[saule_export(class = "Mouse", name = "setControllerTouchpad")]
fn mouse_set_controller_touchpad(on: bool, speed: f64) {
    change(|f| {
        f.controller_pad = on;
        f.controller_pad_speed = speed.clamp(0.1, 5.0);
    });
}

/// Whether the pointer is drawn round ([`mouse_set_round`]).
static ROUND: AtomicBool = AtomicBool::new(false);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn round() -> bool {
    ROUND.load(Ordering::Relaxed)
}

/// `Mouse.setRound(on)` — on the bare screen, the pointer is a round spot,
/// a finger's end, and a bar over text, for a screen made to be touched:
/// not an arrow or a hand. The arrows that resize stay. Off unless turned
/// on; in a window on another desktop that desktop draws the pointer.
#[saule_export(class = "Mouse", name = "setRound")]
fn mouse_set_round(on: bool) {
    ROUND.store(on, Ordering::Relaxed);
}

/// `Mouse.setTouchpadScrollSpeed(speed)` — how far two fingers scroll.
/// Kept to 0.1–5.
#[saule_export(class = "Mouse", name = "setTouchpadScrollSpeed")]
fn mouse_set_touchpad_scroll_speed(speed: f64) {
    change(|f| f.pad_scroll = speed.clamp(0.1, 5.0));
}

/// `Mouse.setTouchpadNaturalScrolling(on)` — what is scrolled moves the
/// way two fingers on a touchpad do.
#[saule_export(class = "Mouse", name = "setTouchpadNaturalScrolling")]
fn mouse_set_touchpad_natural_scrolling(on: bool) {
    change(|f| f.pad_natural = on);
}

/// `Mouse.setTapToClick(on)` — a tap on a touchpad is a click: one finger
/// the primary button, two the secondary, three the middle one. On unless
/// turned off.
#[saule_export(class = "Mouse", name = "setTapToClick")]
fn mouse_set_tap_to_click(on: bool) {
    change(|f| f.tap = on);
}

/// `Mouse.setAcceleration(on)` — a mouse moved fast takes the pointer
/// further than the same distance moved slowly, up to twice as far; off,
/// the pointer goes as far as the mouse says however fast. On unless
/// turned off.
#[saule_export(class = "Mouse", name = "setAcceleration")]
fn mouse_set_acceleration(on: bool) {
    change(|f| f.quick = on);
}

/// `Mouse.setTapAndDrag(on)` — on a touchpad, a touch straight after a
/// tap holds the primary button until it lifts, which drags what was
/// tapped. Only where a tap is a click (`Mouse.setTapToClick`). On unless
/// turned off.
#[saule_export(class = "Mouse", name = "setTapAndDrag")]
fn mouse_set_tap_and_drag(on: bool) {
    change(|f| f.tap_drag = on);
}

/// `Mouse.setTouchpadInertia(on)` — two fingers' scroll let go of while
/// moving carries on, slowing, until it has run down, the pad is touched
/// or a key is pressed. On unless turned off.
#[saule_export(class = "Mouse", name = "setTouchpadInertia")]
fn mouse_set_touchpad_inertia(on: bool) {
    change(|f| f.coasts = on);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mouse_moved_slowly_goes_as_far_as_it_says_and_faster_goes_further() {
        // Placing the pointer: a count is a pixel.
        assert_eq!(quickened(0.0), 1.0);
        assert_eq!(quickened(300.0), 1.0);
        // Faster is further, evenly, and never more than twice.
        let mut last = 1.0;
        for speed in (400..4000).step_by(100) {
            let now = quickened(speed as f64);
            assert!(now >= last && now <= 2.0, "{speed}: {now}");
            assert!(now - last < 0.1, "a step at {speed}: {last} to {now}");
            last = now;
        }
        assert_eq!(quickened(10_000.0), 2.0);
    }

    #[test]
    fn a_wheel_turned_gently_goes_as_far_as_its_notches_and_spun_further() {
        // Off, or turned gently: a notch is a notch.
        assert_eq!(scroll_quickened(100.0, 0.0), 1.0);
        assert_eq!(scroll_quickened(5.0, 1.0), 1.0);
        // Faster is further, evenly, up to six times at full acceleration.
        let mut last = 1.0;
        for rate in 8..60 {
            let now = scroll_quickened(rate as f64, 1.0);
            assert!(now >= last && now <= 6.0, "{rate}: {now}");
            last = now;
        }
        assert_eq!(scroll_quickened(40.0, 1.0), 6.0);
        assert_eq!(scroll_quickened(40.0, 0.5), 3.5);
    }

    #[test]
    fn the_wheel_s_pace_builds_while_it_turns_and_starts_again_after_a_pause() {
        use std::time::{Duration, Instant};
        let start = Instant::now() + Duration::from_secs(10);
        assert_eq!(turning(1.0, start), 0.0);
        // A notch every 20 ms: fifty a second, reached a step at a time.
        let mut rate = 0.0;
        for i in 1..12 {
            let now = turning(1.0, start + Duration::from_millis(20 * i));
            assert!(now > rate && now <= 50.0, "{i}: {now}");
            rate = now;
        }
        assert!(rate > 45.0, "{rate}");
        // The other way, or after a pause, it starts from nothing.
        assert_eq!(turning(-1.0, start + Duration::from_millis(260)), 0.0);
        assert_eq!(turning(-1.0, start + Duration::from_millis(900)), 0.0);
    }

    #[test]
    fn a_touchpad_scrolls_its_own_way_whatever_the_wheel_does() {
        mouse_set_natural_scrolling(true);
        mouse_set_scroll_speed(2.0);
        mouse_set_touchpad_scroll_speed(0.5);
        // Through `wheel`, as the sum of both is: half, and not reversed.
        assert_eq!(wheel(pad_wheel((0.0, 4.0))), (0.0, 2.0));
        mouse_set_touchpad_natural_scrolling(true);
        assert_eq!(wheel(pad_wheel((0.0, 4.0))), (0.0, -2.0));
        mouse_set_natural_scrolling(false);
        mouse_set_scroll_speed(1.0);
        mouse_set_touchpad_scroll_speed(1.0);
        mouse_set_touchpad_natural_scrolling(false);
    }

    #[test]
    fn the_feel_changes_buttons_and_wheel() {
        mouse_set_buttons_swapped(true);
        mouse_set_natural_scrolling(true);
        mouse_set_scroll_speed(2.0);
        assert_eq!(buttons([true, false, false]), [false, true, false]);
        assert_eq!(wheel((0.0, 1.0)), (0.0, -2.0));
        mouse_set_buttons_swapped(false);
        mouse_set_natural_scrolling(false);
        mouse_set_scroll_speed(1.0);
        assert_eq!(buttons([true, false, false]), [true, false, false]);
        assert_eq!(wheel((0.0, 1.0)), (0.0, 1.0));
    }
}

/// What the pointer looks like: Shine's own, so that a backend without a
/// shape (a diagonal resize, on minifb) can stand in another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cursor {
    Arrow,
    Ibeam,
    Crosshair,
    /// A hand pointing: over a link, or anything that does something
    /// when clicked.
    PointingHand,
    OpenHand,
    ClosedHand,
    ResizeLeftRight,
    ResizeUpDown,
    ResizeAll,
    /// Top left to bottom right, as a window's top-left and bottom-right
    /// corners resize.
    ResizeDiagonalDown,
    /// Bottom left to top right.
    ResizeDiagonalUp,
    /// None at all, while the pointer is over something that hides it: a
    /// video playing full screen, a page that asks for `cursor: none`.
    /// Moving the pointer does not bring it back; the next shape asked
    /// for does.
    Hidden,
}

impl Cursor {
    /// The cursor called `name`, as `Mouse.setCursor` takes them.
    pub(crate) fn named(name: &str) -> Option<Cursor> {
        Some(match name {
            "arrow" => Cursor::Arrow,
            "ibeam" | "text" => Cursor::Ibeam,
            "crosshair" => Cursor::Crosshair,
            "pointer" | "pointinghand" => Cursor::PointingHand,
            "hand" | "openhand" => Cursor::OpenHand,
            "grab" | "closedhand" => Cursor::ClosedHand,
            "resizeleftright" | "ew" => Cursor::ResizeLeftRight,
            "resizeupdown" | "ns" => Cursor::ResizeUpDown,
            "resizeall" | "move" => Cursor::ResizeAll,
            "resizenwse" | "nwse" => Cursor::ResizeDiagonalDown,
            "resizenesw" | "nesw" => Cursor::ResizeDiagonalUp,
            "none" | "hidden" => Cursor::Hidden,
            _ => return None,
        })
    }

    /// Its name, as `named` takes it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Cursor::Arrow => "arrow",
            Cursor::Ibeam => "ibeam",
            Cursor::Crosshair => "crosshair",
            Cursor::PointingHand => "pointer",
            Cursor::OpenHand => "hand",
            Cursor::ClosedHand => "grab",
            Cursor::ResizeLeftRight => "resizeleftright",
            Cursor::ResizeUpDown => "resizeupdown",
            Cursor::ResizeAll => "resizeall",
            Cursor::ResizeDiagonalDown => "resizenwse",
            Cursor::ResizeDiagonalUp => "resizenesw",
            Cursor::Hidden => "none",
        }
    }

    /// minifb's nearest: it has no diagonals.
    pub(crate) fn minifb(self) -> minifb::CursorStyle {
        use minifb::CursorStyle;
        match self {
            // Hidden by the window's visibility (see `Desktop::set_cursor`).
            Cursor::Arrow | Cursor::Hidden => CursorStyle::Arrow,
            Cursor::Ibeam => CursorStyle::Ibeam,
            Cursor::Crosshair => CursorStyle::Crosshair,
            Cursor::PointingHand | Cursor::OpenHand => CursorStyle::OpenHand,
            Cursor::ClosedHand => CursorStyle::ClosedHand,
            Cursor::ResizeLeftRight => CursorStyle::ResizeLeftRight,
            Cursor::ResizeUpDown => CursorStyle::ResizeUpDown,
            Cursor::ResizeAll | Cursor::ResizeDiagonalDown | Cursor::ResizeDiagonalUp => {
                CursorStyle::ResizeAll
            }
        }
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::Cursor;

    #[test]
    fn every_cursor_is_known_by_its_own_name() {
        for cursor in [
            Cursor::Arrow,
            Cursor::Ibeam,
            Cursor::Crosshair,
            Cursor::PointingHand,
            Cursor::OpenHand,
            Cursor::ClosedHand,
            Cursor::ResizeLeftRight,
            Cursor::ResizeUpDown,
            Cursor::ResizeAll,
            Cursor::ResizeDiagonalDown,
            Cursor::ResizeDiagonalUp,
            Cursor::Hidden,
        ] {
            assert_eq!(Cursor::named(cursor.name()), Some(cursor));
        }
        assert_eq!(Cursor::named("sideways"), None);
    }
}

/// Whether the pointer is a finger: the last press or move came from a
/// touchscreen. On the bare screen the input says so; in a window on a
/// display server, the server does (with each button). While it is, the
/// pointer is not drawn: a finger needs no arrow.
static TOUCHING: AtomicBool = AtomicBool::new(false);

pub(crate) fn touching() -> bool {
    TOUCHING.load(Ordering::Relaxed)
}

pub(crate) fn set_touching(touching: bool) {
    let was = TOUCHING.swap(touching, Ordering::Relaxed);
    if was != touching && std::env::var_os("SHINE_TRACE_FRAMES").is_some() {
        let by = if touching { "a finger" } else { "a mouse or touchpad" };
        eprintln!("shine {}: the pointer is now {by}", std::process::id());
    }
}

/// The pointer held in place for the window that asked for it (a game
/// turning its view with the mouse), and how far it would have moved since
/// that was last taken: as the pointer goes, then as the mouse itself went.
struct Hold {
    on: bool,
    moved: Option<[f64; 4]>,
}

static HOLD: Mutex<Hold> = Mutex::new(Hold { on: false, moved: None });

/// Hold the pointer where it is, or let it go again.
pub(crate) fn hold(on: bool) {
    let mut hold = HOLD.lock().unwrap_or_else(|e| e.into_inner());
    if hold.on != on {
        *hold = Hold { on, moved: None };
    }
}

/// The pointer is to move `by`, the mouse having gone `raw`: true where it
/// is held, the movement kept for the window that holds it.
pub(crate) fn held(by: (f64, f64), raw: (f64, f64)) -> bool {
    let mut hold = HOLD.lock().unwrap_or_else(|e| e.into_inner());
    if hold.on && (by != (0.0, 0.0) || raw != (0.0, 0.0)) {
        let [x, y, raw_x, raw_y] = hold.moved.unwrap_or_default();
        hold.moved = Some([x + by.0, y + by.1, raw_x + raw.0, raw_y + raw.1]);
    }
    hold.on
}

/// Whether there is movement to take.
pub(crate) fn held_moved() -> bool {
    HOLD.lock().unwrap_or_else(|e| e.into_inner()).moved.is_some()
}

/// The movement since it was last taken, where there was any.
pub(crate) fn take_held() -> Option<[f64; 4]> {
    HOLD.lock().unwrap_or_else(|e| e.into_inner()).moved.take()
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    #[test]
    fn a_held_pointer_stays_and_its_movement_is_kept_until_taken() {
        assert!(!held((3.0, 0.0), (2.0, 0.0)), "not held: the pointer moves");
        assert!(!held_moved());
        hold(true);
        assert!(held((3.0, 1.0), (2.0, 1.0)));
        assert!(held((4.0, -2.0), (2.0, -1.0)));
        // Asked for again while held: nothing of it is lost.
        hold(true);
        assert_eq!(take_held(), Some([7.0, -1.0, 4.0, 0.0]));
        assert_eq!(take_held(), None);
        // Let go of: what was left is not the next one's to hear.
        assert!(held((5.0, 5.0), (5.0, 5.0)));
        hold(false);
        hold(true);
        assert_eq!(take_held(), None);
        hold(false);
    }
}

/// Each finger on a touchscreen now, by itself: its number (the same
/// while it stays down) and where it is, in window pixels. The pointer
/// follows one finger at a time (a second lets go of the first, as typing
/// fast needs); something held by one finger while another taps, as a
/// game's controls are, needs them all.
static FINGERS: std::sync::Mutex<Vec<(i64, f64, f64)>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn set_fingers(fingers: Vec<(i64, f64, f64)>) {
    if let Ok(mut held) = FINGERS.lock() {
        *held = fingers;
    }
}

/// `Mouse.fingers()` — how many fingers are on the touchscreen now (0
/// where Shine is not told of them one by one: in a window).
#[saule_export(class = "Mouse", name = "fingers")]
fn mouse_fingers() -> i64 {
    FINGERS.lock().map(|f| f.len() as i64).unwrap_or(0)
}

/// `Mouse.finger(i)` — the `i`th finger on the touchscreen, from 1: its
/// number, the same while it stays down, and its x and y in window
/// pixels; (-1, 0, 0) past the last.
#[saule_export(class = "Mouse", name = "finger")]
fn mouse_finger(i: i64) -> (f64, f64, f64) {
    FINGERS
        .lock()
        .ok()
        .and_then(|f| f.get((i - 1).max(0) as usize).copied().filter(|_| i >= 1))
        .map_or((-1.0, 0.0, 0.0), |(id, x, y)| (id as f64, x, y))
}

/// `Mouse.isTouch()` — whether the pointer is a finger on a touchscreen:
/// the last press or move came from one. A drag that would select with a
/// mouse can scroll with a finger.
#[saule_export(class = "Mouse", name = "isTouch")]
fn mouse_is_touch() -> bool {
    touching()
}
