//! Mouse module — position, button state, per-frame press/release edges, wheel
//! movement, and the cursor image.
//!
//! Edges and wheel deltas are measured against the last `Window.pollEvents()`,
//! exactly like the keyboard's. Saule owns the loop, so Love2D's
//! `love.mousepressed` / `love.wheelmoved` callbacks become queries you make
//! once per frame.

use saule_sdk::saule_export;

use crate::state;

thread_local! {
    /// The longest two presses can be apart and be a double click, in
    /// seconds (`Mouse.setDoubleClickTime`).
    static DOUBLE_CLICK: std::cell::Cell<f64> = const { std::cell::Cell::new(0.4) };
}

/// The longest two presses can be apart and be a double click, in seconds.
pub(crate) fn double_click_time() -> f64 {
    DOUBLE_CLICK.with(|time| time.get())
}

/// Use `seconds` as the double-click time from now on, kept to 0.15–1.5.
pub(crate) fn set_double_click_time(seconds: f64) {
    if seconds.is_finite() {
        DOUBLE_CLICK.with(|time| time.set(seconds.clamp(0.15, 1.5)));
    }
}

/// `Mouse.setDoubleClickTime(seconds)` — the longest two presses of a
/// button can be apart and be a double click (0.4 until set), for
/// `mouseDoubleClicked` and for whatever counts clicks itself.
#[saule_export(class = "Mouse", name = "setDoubleClickTime")]
pub(crate) fn mouse_set_double_click_time(seconds: f64) {
    set_double_click_time(seconds);
}

/// `Mouse.getDoubleClickTime()` — the double-click time in use, in seconds.
#[saule_export(class = "Mouse", name = "getDoubleClickTime")]
pub(crate) fn mouse_get_double_click_time() -> f64 {
    double_click_time()
}

#[saule_export(class = "Mouse", name = "getPos")]
pub(crate) fn mouse_get_pos() -> Result<(f64, f64), String> {
    state::with(|e| e.mouse_pos())
}

/// `Mouse.isDown(button)` — `true` while the given button is held.
/// Button indices follow the Love2D convention: `1` = left, `2` = right,
/// `3` = middle. Returns `false` for unknown button indices or when no
/// window exists.
#[saule_export(class = "Mouse", name = "isDown")]
pub(crate) fn mouse_is_down(button: i64) -> bool {
    state::with(|e| e.mouse().is_down(button)).unwrap_or(false)
}

/// `Mouse.setCursor(style)` — swap the cursor image. One of `"arrow"`,
/// `"ibeam"`, `"crosshair"`, `"pointer"` (a pointing hand, over a link),
/// `"hand"` (open, over what can be dragged), `"grab"` (closed, dragging),
/// `"resizeleftright"`, `"resizeupdown"`, `"resizeall"`, `"resizenwse"`,
/// `"resizenesw"`, or `"none"` (hidden, over a video playing full screen,
/// until another shape is asked for).
#[saule_export(class = "Mouse", name = "setCursor")]
pub(crate) fn mouse_set_cursor(style: String) -> Result<(), String> {
    state::with(|e| e.set_cursor(&style))?
}

/// `Mouse.setVisible(visible)` — show or hide the cursor over the window.
#[saule_export(class = "Mouse", name = "setVisible")]
pub(crate) fn mouse_set_visible(visible: bool) -> Result<(), String> {
    state::with(|e| e.set_cursor_visible(visible))
}

/// `Mouse.getPosition()` — `local x, y = Mouse.getPosition()`. Love2D's
/// name for `getPos`.
#[saule_export(class = "Mouse", name = "getPosition")]
fn mouse_get_position() -> Result<(f64, f64), String> {
    mouse_get_pos()
}

/// `Mouse.getX()` — the pointer's x in window pixels.
#[saule_export(class = "Mouse", name = "getX")]
fn mouse_get_x() -> Result<f64, String> {
    Ok(mouse_get_pos()?.0)
}

/// `Mouse.getY()` — the pointer's y in window pixels.
#[saule_export(class = "Mouse", name = "getY")]
fn mouse_get_y() -> Result<f64, String> {
    Ok(mouse_get_pos()?.1)
}
