//! A window with no screen, for tests (#4).
//!
//! With `SHINE_HEADLESS=1`, or under `saule test` (which sets `SAULE_TEST`)
//! unless `SHINE_HEADLESS=0`, `Window.create` opens a window that exists
//! only in memory: it draws on the CPU, at exactly the size asked for and at
//! scale 1 (or `SHINE_HEADLESS_SCALE`), and shows nothing. So a test draws
//! the same pixels on every machine, a CI runner and a WSL box included.
//! With `SHINE_HEADLESS_GPU=1` it draws on the GPU instead, where there is
//! one, for a test of what only the GPU draws (a program's shaders).
//!
//! Nothing outside the program moves such a window, so a test moves it:
//!
//! - **Input.** `Headless.moveMouse`, `pressMouse`, `releaseMouse` and
//!   `scroll` set the pointer, and `Keyboard.pressKey` and
//!   `Keyboard.typeText` the keys. The next `Window.pollEvents` reports them
//!   as it would a real mouse and keyboard: presses, releases, moves,
//!   double-clicks, typed text.
//! - **Time.** `Timer.getTime` and `Timer.getDelta` read a clock that stands
//!   still until `Headless.advance(seconds)` moves it, so an animation is
//!   exactly as far along as the test says. Nothing waits: presenting does
//!   not pace the frame, `Window.waitEvents` returns at once, and
//!   `Timer.sleep` moves the clock on.
//! - **Size.** `Headless.resize(width, height)` resizes the window, as a
//!   tablet turned on its side does, and `Headless.setInsets` gives it the
//!   strips a tablet's status bar and home bar draw over.
//! - **Displays.** `Headless.setDisplays` plugs displays in and out, as
//!   `Displays.list` says them, and `Displays.arrange` lays them out: the
//!   window is as large as it says from the next `Window.pollEvents`.
//! - **Pictures.** `Graphics.captureScreenshot` writes what was drawn, and
//!   `Graphics.compareImages` says how many pixels two pictures differ in.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use minifb::Key;
use saule_sdk::saule_export;

use crate::pointer::Cursor;
use crate::raster::Surface;
use crate::state::Backend;

/// Whether `Window.create` should open a headless window.
pub(crate) fn wanted() -> bool {
    match std::env::var("SHINE_HEADLESS").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => std::env::var_os("SAULE_TEST").is_some(),
    }
}

/// The pointer and buttons a test set, read by the window as it reads a real
/// mouse.
#[derive(Default)]
struct Pointer {
    at: Option<(f64, f64)>,
    buttons: [bool; 3],
    /// Scrolled since the last pump, and what that pump took.
    wheel_pending: (f64, f64),
    wheel: (f64, f64),
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// A size a test asked the window to take (`Headless.resize`), taken
    /// at the next pump.
    static RESIZE: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    /// The strips a display server would draw over (`Headless.setInsets`):
    /// top, right, bottom, left.
    static INSETS: Cell<(f64, f64, f64, f64)> = const { Cell::new((0.0, 0.0, 0.0, 0.0)) };
    /// Whether a display server took the window's top strip, and how far
    /// its buttons reach in from the left and right (`Headless.setTitleBar`).
    static TITLE_BAR: Cell<(bool, f64, f64)> = const { Cell::new((false, 0.0, 0.0)) };
    static POINTER: RefCell<Pointer> = RefCell::new(Pointer::default());
    /// When the virtual clock started, and how far it has been moved.
    static CLOCK: Cell<(Option<Instant>, f64)> = const { Cell::new((None, 0.0)) };
    static CLIPBOARD: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Whether a headless window is open.
pub(crate) fn on() -> bool {
    ON.with(Cell::get)
}

/// Now, on the virtual clock while a headless window is open.
pub(crate) fn now() -> Instant {
    if !on() {
        return Instant::now();
    }
    CLOCK.with(|c| {
        let (start, moved) = c.get();
        let start = start.unwrap_or_else(Instant::now);
        c.set((Some(start), moved));
        start + Duration::from_secs_f64(moved)
    })
}

pub(crate) struct Headless {
    size: (usize, usize),
    scale: f64,
    title: String,
    position: (i64, i64),
    gpu: Option<std::rc::Rc<crate::gpu::Device>>,
}

/// The GPU a headless window draws on, with `SHINE_HEADLESS_GPU=1`: a
/// device with no window, as an app inside a display server has, so that
/// what only the GPU draws (a program's own shaders) can be tested with no
/// window on the screen. None without it, or where there is no GPU to have.
fn headless_gpu() -> Option<std::rc::Rc<crate::gpu::Device>> {
    if std::env::var("SHINE_HEADLESS_GPU").ok().as_deref() != Some("1") {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        match crate::gpu::Device::headless() {
            Ok(dev) => Some(std::rc::Rc::new(dev)),
            Err(e) => {
                eprintln!("shine: SHINE_HEADLESS_GPU: no GPU to draw on ({e}); drawing on the CPU");
                None
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

impl Headless {
    pub(crate) fn open(title: &str, width: usize, height: usize) -> Headless {
        let scale = std::env::var("SHINE_HEADLESS_SCALE")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        ON.with(|o| o.set(true));
        CLOCK.with(|c| c.set((Some(Instant::now()), 0.0)));
        POINTER.with(|p| *p.borrow_mut() = Pointer::default());
        Headless {
            size: (width, height),
            scale,
            title: title.to_string(),
            position: (0, 0),
            gpu: headless_gpu(),
        }
    }
}

impl Drop for Headless {
    fn drop(&mut self) {
        crate::displays::set(Vec::new(), 0);
        ON.with(|o| o.set(false));
    }
}

impl Backend for Headless {
    fn is_open(&self) -> bool {
        true
    }
    fn size(&self) -> (usize, usize) {
        self.size
    }
    fn scale(&self) -> f64 {
        self.scale
    }
    fn backing_scale(&self) -> f64 {
        self.scale
    }
    fn insets(&self) -> (f64, f64, f64, f64) {
        INSETS.with(Cell::get)
    }
    fn title_bar(&self) -> (bool, f64, f64) {
        TITLE_BAR.with(Cell::get)
    }
    fn pump(&mut self) {
        if let Some(size) = RESIZE.with(Cell::take) {
            self.size = size;
        }
        POINTER.with(|p| {
            let mut p = p.borrow_mut();
            p.wheel = std::mem::take(&mut p.wheel_pending);
        });
    }
    fn present(&mut self, _buf: &[u32], _w: usize, _h: usize) -> Result<(), String> {
        self.pump();
        Ok(())
    }
    fn gpu_device(&self) -> Option<std::rc::Rc<crate::gpu::Device>> {
        self.gpu.clone()
    }
    fn arrange_displays(&mut self, size: (usize, usize), places: &[(String, crate::displays::View)]) -> bool {
        if !crate::displays::set_views(places) {
            return false;
        }
        RESIZE.with(|r| r.set(Some(size)));
        true
    }
    fn set_display_mode(&mut self, id: &str, size: (usize, usize), rate: f64) -> bool {
        crate::displays::set_pixels(id, size, rate)
    }
    /// Nothing to wait for: what a test does next is the next input.
    fn rest(&mut self, _timeout: Duration) -> bool {
        self.pump();
        true
    }
    fn keeps_frame(&self) -> bool {
        true
    }
    fn keys_down(&self) -> Vec<Key> {
        Vec::new()
    }
    fn is_key_down(&self, _key: Key) -> bool {
        false
    }
    fn mouse_pos(&self) -> Option<(f64, f64)> {
        POINTER.with(|p| p.borrow().at)
    }
    fn mouse_pos_clamped(&self) -> (f64, f64) {
        let (w, h) = self.size;
        let (x, y) = self.mouse_pos().unwrap_or((0.0, 0.0));
        (x.clamp(0.0, w as f64), y.clamp(0.0, h as f64))
    }
    fn mouse_buttons(&self) -> [bool; 3] {
        POINTER.with(|p| p.borrow().buttons)
    }
    fn wheel(&self) -> (f64, f64) {
        POINTER.with(|p| p.borrow().wheel)
    }
    fn is_active(&mut self) -> bool {
        true
    }
    fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
    }
    fn position(&self) -> (i64, i64) {
        self.position
    }
    fn set_position(&mut self, x: i64, y: i64) {
        self.position = (x, y);
    }
    fn set_topmost(&mut self, _topmost: bool) {}
    fn set_cursor(&mut self, _cursor: Cursor) {}
    fn set_cursor_visible(&mut self, _visible: bool) {}
    fn clipboard(&mut self) -> Option<String> {
        Some(CLIPBOARD.with(|c| c.borrow().clone()))
    }
    fn set_clipboard(&mut self, text: &str) -> bool {
        CLIPBOARD.with(|c| *c.borrow_mut() = text.to_string());
        true
    }
}

fn headless_only(what: &str) -> Result<(), String> {
    if on() {
        return Ok(());
    }
    Err(format!(
        "Headless.{what}: only a headless window takes made-up input; open one with SHINE_HEADLESS=1, or under `saule test`"
    ))
}

fn button_slot(what: &str, button: i64) -> Result<usize, String> {
    match button {
        1..=3 => Ok((button - 1) as usize),
        _ => Err(format!("Headless.{what}: the button is 1 (left), 2 (right) or 3 (middle), got {button}")),
    }
}

/// `Headless.isOn()` — whether the window is a headless one.
#[saule_export(class = "Headless", name = "isOn")]
fn headless_is_on() -> bool {
    on()
}

/// `Headless.moveMouse(x, y)` — the pointer is at (`x`, `y`), in the
/// window's pixels.
#[saule_export(class = "Headless", name = "moveMouse")]
fn headless_move_mouse(x: f64, y: f64) -> Result<(), String> {
    headless_only("moveMouse")?;
    POINTER.with(|p| p.borrow_mut().at = Some((x, y)));
    Ok(())
}

/// `Headless.pressMouse(button?)` — the button (1, the left, if not given)
/// goes down where the pointer is.
#[saule_export(class = "Headless", name = "pressMouse")]
fn headless_press_mouse(button: Option<i64>) -> Result<(), String> {
    headless_only("pressMouse")?;
    let slot = button_slot("pressMouse", button.unwrap_or(1))?;
    POINTER.with(|p| p.borrow_mut().buttons[slot] = true);
    Ok(())
}

/// `Headless.releaseMouse(button?)` — the button comes up.
#[saule_export(class = "Headless", name = "releaseMouse")]
fn headless_release_mouse(button: Option<i64>) -> Result<(), String> {
    headless_only("releaseMouse")?;
    let slot = button_slot("releaseMouse", button.unwrap_or(1))?;
    POINTER.with(|p| p.borrow_mut().buttons[slot] = false);
    Ok(())
}

/// `Headless.scroll(dx, dy)` — the wheel turns, as `WheelMoved` reports it.
#[saule_export(class = "Headless", name = "scroll")]
fn headless_scroll(dx: f64, dy: f64) -> Result<(), String> {
    headless_only("scroll")?;
    POINTER.with(|p| {
        let mut p = p.borrow_mut();
        p.wheel_pending.0 += dx;
        p.wheel_pending.1 += dy;
    });
    Ok(())
}

/// `Headless.swipe(x, y)` — three fingers on a touchpad have come so far
/// since they set off, in widths of the pad, as `Mouse.swipe` says it: the
/// first call after an end begins one.
#[saule_export(class = "Headless", name = "swipe")]
fn headless_swipe(x: f64, y: f64) -> Result<(), String> {
    headless_only("swipe")?;
    if !crate::swipe::down() {
        crate::swipe::begin(0.0);
    }
    crate::swipe::moved(0.0, (x, y));
    Ok(())
}

/// `Headless.endSwipe(vx?, vy?)` — the fingers lift, going so fast
/// (`Mouse.swipeSpeed`); at rest if not given.
#[saule_export(class = "Headless", name = "endSwipe")]
fn headless_end_swipe(vx: Option<f64>, vy: Option<f64>) -> Result<(), String> {
    headless_only("endSwipe")?;
    crate::swipe::end_with((vx.unwrap_or(0.0), vy.unwrap_or(0.0)));
    Ok(())
}

/// `Headless.resize(width, height)` — the window is made `width` by
/// `height`, as a person resizing it or a tablet turned would: the next
/// `Window.pollEvents` reports it `Resized`.
#[saule_export(class = "Headless", name = "resize")]
fn headless_resize(width: i64, height: i64) -> Result<(), String> {
    headless_only("resize")?;
    if width <= 0 || height <= 0 {
        return Err(format!("Headless.resize: the size must be above 0, got {width} by {height}"));
    }
    RESIZE.with(|r| r.set(Some((width as usize, height as usize))));
    Ok(())
}

/// `Headless.setDisplays(rows)` — the displays there are from now on, each
/// as `Displays.list` says one: at least its first six parts, with a tab
/// between them, and as a tenth the modes it has besides the one it is in,
/// as `Displays.modes` says them, with commas between. No part of the frame is any's until they are arranged.
/// None, as in a window on a desktop, until set.
#[saule_export(class = "Headless", name = "setDisplays")]
fn headless_set_displays(rows: Vec<String>) -> Result<(), String> {
    headless_only("setDisplays")?;
    let read = |row: &String| {
        crate::displays::from_row(row).ok_or_else(|| format!("Headless.setDisplays: not a display: {row:?}"))
    };
    crate::displays::set(rows.iter().map(read).collect::<Result<_, _>>()?, 0);
    Ok(())
}

/// `Headless.setInsets(top, right, bottom, left)` — the strips along the
/// window's edges that a display server draws over, as `Window.getInsets`
/// reports them: a tablet's status bar over the top of an app, and its home
/// bar over the foot. Zero, as a window outside one has, until set.
#[saule_export(class = "Headless", name = "setInsets")]
fn headless_set_insets(top: f64, right: f64, bottom: f64, left: f64) -> Result<(), String> {
    headless_only("setInsets")?;
    for side in [top, right, bottom, left] {
        if !side.is_finite() || side < 0.0 {
            return Err("Headless.setInsets: each inset must be a number from 0 up".into());
        }
    }
    INSETS.with(|i| i.set((top, right, bottom, left)));
    Ok(())
}

/// `Headless.setTitleBar(on, left, right)` — whether a display server
/// took the window's top strip, as `Window.getTitleBar` reports it, and
/// how far its buttons reach in from the window's left and right edges:
/// a tablet's window manager draws the window's title in the app's own
/// strip. Not taken, as outside a display server, until set.
#[saule_export(class = "Headless", name = "setTitleBar")]
fn headless_set_title_bar(on: bool, left: f64, right: f64) -> Result<(), String> {
    headless_only("setTitleBar")?;
    if !left.is_finite() || !right.is_finite() || left < 0.0 || right < 0.0 {
        return Err("Headless.setTitleBar: each reach must be a number from 0 up".into());
    }
    TITLE_BAR.with(|t| t.set((on, left, right)));
    Ok(())
}

/// `Headless.setTouch(touching)` — whether the pointer is a finger, as
/// `Mouse.isTouch` reports it: a tablet's or phone's touchscreen, where
/// what is pressed is not hovered. A mouse, as a computer has, until set.
#[saule_export(class = "Headless", name = "setTouch")]
fn headless_set_touch(touching: bool) -> Result<(), String> {
    headless_only("setTouch")?;
    crate::pointer::set_touching(touching);
    Ok(())
}

/// `Headless.advance(seconds)` — move the clock `Timer.getTime` reads on.
#[saule_export(class = "Headless", name = "advance")]
fn headless_advance(seconds: f64) -> Result<(), String> {
    headless_only("advance")?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("Headless.advance: the time must be a non-negative number".into());
    }
    pass(seconds);
    Ok(())
}

/// Move the virtual clock on by `seconds`.
pub(crate) fn pass(seconds: f64) {
    let _ = now();
    CLOCK.with(|c| {
        let (start, moved) = c.get();
        c.set((start, moved + seconds));
    });
}

/// How far apart two pixels are: the largest difference in one channel.
fn distance(a: u32, b: u32) -> u32 {
    (0..4)
        .map(|i| ((a >> (i * 8)) & 0xFF).abs_diff((b >> (i * 8)) & 0xFF))
        .max()
        .unwrap_or(0)
}

/// The pixels of `actual` that differ from `expected` by more than
/// `tolerance` in any channel, and a picture of where: `expected` faded to
/// grey, with each differing pixel red. Pictures of different sizes differ
/// everywhere.
pub(crate) fn compare(expected: &Surface, actual: &Surface, tolerance: u32) -> (usize, Surface) {
    let (w, h) = (expected.w.max(actual.w), expected.h.max(actual.h));
    let mut diff = Surface::new(w, h);
    let mut differing = 0;
    for y in 0..h {
        for x in 0..w {
            let at = |s: &Surface| (x < s.w && y < s.h).then(|| s.buf[y * s.w + x]);
            let (a, b) = (at(expected), at(actual));
            let differs = match (a, b) {
                (Some(a), Some(b)) => distance(a, b) > tolerance,
                _ => true,
            };
            diff.buf[y * w + x] = if differs {
                differing += 1;
                0xFFFF_0000
            } else {
                let p = a.unwrap_or(0);
                let grey = (((p >> 16) & 0xFF) + ((p >> 8) & 0xFF) + (p & 0xFF)) / 3;
                let light = 0xC0 + grey / 4;
                0xFF00_0000 | (light << 16) | (light << 8) | light
            };
        }
    }
    (differing, diff)
}

/// `Graphics.compareImages(expected, actual, diff?, tolerance?)` — how many
/// pixels the PNG at `actual` differs from the one at `expected` in, by more
/// than `tolerance` (0 to 255, 0 if not given) in any channel. With `diff`,
/// a picture of where they differ is written there when they do. Pictures
/// of different sizes differ in every pixel.
#[saule_export(class = "Graphics", name = "compareImages")]
fn graphics_compare_images(
    expected: String,
    actual: String,
    diff: Option<String>,
    tolerance: Option<i64>,
) -> Result<i64, String> {
    let expected = crate::image::load(&expected)?;
    let actual = crate::image::load(&actual)?;
    let tolerance = tolerance.unwrap_or(0).clamp(0, 255) as u32;
    let (differing, picture) = compare(&expected, &actual, tolerance);
    if differing > 0
        && let Some(path) = diff
    {
        crate::image::save(&picture, &path)?;
    }
    Ok(differing as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface(w: usize, h: usize, fill: u32) -> Surface {
        Surface {
            buf: vec![fill; w * h],
            w,
            h,
        }
    }

    #[test]
    fn equal_pictures_differ_nowhere() {
        let a = surface(4, 3, 0xFF10_2030);
        assert_eq!(compare(&a, &a, 0).0, 0);
    }

    #[test]
    fn a_pixel_differs_by_more_than_the_tolerance() {
        let a = surface(4, 3, 0xFF10_2030);
        let mut b = surface(4, 3, 0xFF10_2030);
        b.buf[5] = 0xFF10_2033;
        b.buf[6] = 0xFF10_2040;
        assert_eq!(compare(&a, &b, 4).0, 1);
        assert_eq!(compare(&a, &b, 0).0, 2);
        assert_eq!(compare(&a, &b, 0).1.buf[6], 0xFFFF_0000);
    }

    #[test]
    fn pictures_of_different_sizes_differ_where_one_has_no_pixel() {
        let a = surface(4, 3, 0xFF00_0000);
        let b = surface(4, 4, 0xFF00_0000);
        assert_eq!(compare(&a, &b, 0).0, 4);
    }
}
