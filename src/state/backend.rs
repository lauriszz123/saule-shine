//! What the engine needs from the thing it draws on: a desktop window, or the
//! whole screen of a machine with no desktop at all.
//!
//! [`crate::state::Engine`] owns one `Box<dyn Backend>` and asks it for
//! exactly this — everything above (the renderer, key and mouse edges, the
//! event queue, frame pacing) is shared by every backend. Two exist:
//!
//! - [`super::desktop::Desktop`]: a minifb window on X11, Windows or macOS.
//! - `super::console::Console` (Linux): the bare screen through DRM/KMS and
//!   input from evdev, for Saule Linux, where Shine *is* the display.
//!
//! Key identity is minifb's [`Key`] in both: it is the type the keyboard
//! module's name table, edge tracking and repeat timers are built on, and a
//! backend without minifb maps its own key codes onto it.
//!
//! Keystrokes and typed text do not go through this trait. They are pushed,
//! as they arrive, into [`crate::keyboard::TextCollector`] — minifb calls it
//! from inside its event pump, and the console backend calls it the same way
//! from its own — so a key tapped between two polls still reports its press.

use minifb::Key;

use crate::displays::View;
use crate::pointer::Cursor;

pub(crate) trait Backend {
    /// `false` once the window has been closed.
    fn is_open(&self) -> bool;

    /// Whether the window was asked to close since this was last asked,
    /// while the program holds closing for itself to decide
    /// (`Window.holdClose`). Only a backend that can leave the window open
    /// says so; on the others the window has already closed.
    fn take_close_asked(&mut self) -> bool {
        false
    }

    /// The drawable size in the units pointer positions are reported in.
    /// Multiply by [`Backend::backing_scale`] for framebuffer pixels.
    fn size(&self) -> (usize, usize);

    /// The display's scale factor, `1.0` meaning 96 DPI (`Window.getScale`).
    fn scale(&self) -> f64;

    /// How far in from each edge (top, right, bottom, left, in the units of
    /// [`Backend::size`]) the window's content is to keep, the strip
    /// outside drawn over by its display server (`Window.getInsets`): a
    /// tablet's status bar over the top of an app. None but inside a
    /// display server that says so.
    fn insets(&self) -> (f64, f64, f64, f64) {
        (0.0, 0.0, 0.0, 0.0)
    }

    /// Framebuffer pixels per unit of [`Backend::size`] and pointer
    /// positions: the Retina backing scale on macOS, `1.0` everywhere else.
    fn backing_scale(&self) -> f64;

    /// Take in whatever input has arrived, without showing a new frame.
    fn pump(&mut self);

    /// Show `buf` (`w`×`h` pixels, `0x00RRGGBB`) and take in input, as
    /// [`Backend::pump`] does.
    fn present(&mut self, buf: &[u32], w: usize, h: usize) -> Result<(), String>;

    /// The GPU this backend presents through, for the renderer to draw on
    /// too; `None` without one.
    fn gpu_device(&self) -> Option<std::rc::Rc<crate::gpu::Device>> {
        None
    }

    /// Show a frame the GPU drew (the screen's texture) without reading it
    /// back. `false` when this backend can't, and the CPU's copy has to be
    /// presented instead.
    fn present_texture(&mut self, _texture: &crate::gpu::Texture) -> Result<bool, String> {
        Ok(false)
    }

    /// Wait until input arrives, `timeout` at the longest, and take it in
    /// as [`Backend::pump`] does. `false`, at once, from a backend with
    /// nothing to wait on: the caller then paces the frame as it always
    /// did.
    ///
    /// For a program with nothing to draw and nothing to do until somebody
    /// touches it: sixty turns of its loop a second to find that out was
    /// a fifth of a netbook's processor for every window left open.
    fn rest(&mut self, _timeout: std::time::Duration) -> bool {
        false
    }

    /// The backend has a reason to show a frame even though nothing new was
    /// drawn — a cursor it draws itself has moved, say.
    fn wants_present(&self) -> bool {
        false
    }

    /// What was last shown stays shown, however long nothing new is: a
    /// display server keeps an app's last frame, and a screen its last
    /// picture. Where it does not (a desktop's window system may drop a
    /// window's contents), an unchanged frame is sent again now and then
    /// (`FORCE_BLIT_EVERY`); where it does, that would be a whole frame
    /// for nothing, twice a second, for every window left open.
    fn keeps_frame(&self) -> bool {
        false
    }

    /// Every key held right now.
    fn keys_down(&self) -> Vec<Key>;

    fn is_key_down(&self, key: Key) -> bool;

    /// Whether Caps Lock and Num Lock are on, where the backend keeps them
    /// (the console does; a desktop's window system keeps its own).
    fn locks(&self) -> (bool, bool) {
        (false, false)
    }

    /// The pointer position in [`Backend::size`] units, or `None` while it
    /// is outside the window.
    fn mouse_pos(&self) -> Option<(f64, f64)>;

    /// The pointer position clamped to the window.
    fn mouse_pos_clamped(&self) -> (f64, f64);

    /// Left, right and middle button, held right now.
    fn mouse_buttons(&self) -> [bool; 3];

    /// Where the pointer was as button 0, 1 or 2 last went `down` (or came
    /// up), as `mouse_pos_clamped` says it: not where it has got to since.
    /// `None` where that is not known.
    fn mouse_button_place(&self, _button: usize, _down: bool) -> Option<(f64, f64)> {
        None
    }

    /// Wheel movement taken in by the last pump or present, in notches
    /// (`1.0` per click, positive `y` away from the user).
    fn wheel(&self) -> (f64, f64);

    /// Two fingers drawn apart or together since the program last saw it
    /// (`zoom_seen`): the scale (above 1 apart) and about where. Only a
    /// touchscreen's. Pumps add to it; one pump does not put another's
    /// pinch aside.
    fn zoom(&self) -> Option<(f64, f64, f64)> {
        None
    }

    /// The program has the pinch (`zoom`) as an event: what comes next is
    /// a new one.
    fn zoom_seen(&mut self) {}

    /// Whether the window has keyboard focus.
    fn is_active(&mut self) -> bool;

    fn set_title(&mut self, title: &str);

    /// The program wants typed text (a text field has the keyboard), or no
    /// longer does: a display server shows an on-screen keyboard for it
    /// where there is no keyboard. Nothing elsewhere.
    fn text_input(&mut self, _wanted: bool) {}

    /// The program wants its window to fill the screen (a video played
    /// full screen), or no longer does: a display server it is a window
    /// of decides. Nothing elsewhere.
    fn set_fullscreen(&mut self, _on: bool) {}

    /// The program draws its window's top strip itself, `height` high (its
    /// toolbar and title), a display server drawing only the window's
    /// buttons over it; `0.0` for the server's own title bar. Nothing
    /// elsewhere.
    fn set_title_bar(&mut self, _height: f64) {}

    /// Whether the display server took the strip (`set_title_bar`), and how
    /// far its window buttons reach in from the window's left and right
    /// edges. `(false, 0.0, 0.0)` elsewhere.
    fn title_bar(&self) -> (bool, f64, f64) {
        (false, 0.0, 0.0)
    }

    /// The parts of the window that are glass, `x, y, w, h` in its pixels:
    /// a display server draws what is behind the window there, blurred,
    /// and the program's pixels over it as they are, see-through where it
    /// cleared them. Nothing elsewhere.
    fn set_glass(&mut self, _rects: &[[i64; 4]]) {}

    /// Pressed on the strip where nothing of the program's is: the display
    /// server moves the window with the pointer until it is let go.
    /// Nothing elsewhere.
    fn start_move(&mut self) {}

    /// Double-clicked there: the display server does what a double-click
    /// on a title bar does. Nothing elsewhere.
    fn title_action(&mut self) {}

    fn position(&self) -> (i64, i64);

    fn set_position(&mut self, x: i64, y: i64);

    fn set_topmost(&mut self, topmost: bool);

    fn set_cursor(&mut self, cursor: Cursor);

    fn set_cursor_visible(&mut self, visible: bool);

    /// Turn the screen itself off (its panel and light powered down) or
    /// on again, where the program draws on the bare screen. While it is
    /// off, frames are not shown. False where there is no screen of its
    /// own to turn off: a window on a desktop, or in a display server.
    fn set_screen_power(&mut self, _on: bool) -> bool {
        false
    }

    /// Turn the picture `turns` quarter turns clockwise on the screen, the
    /// program drawing at the size it is turned to and touches turned
    /// back, where the program draws on the bare screen. False elsewhere.
    fn set_rotation(&mut self, _turns: u8) -> bool {
        false
    }

    /// Draw one frame of `size` over the displays named, each showing its
    /// part (`Displays.arrange`), where the program draws on the bare
    /// screen. False elsewhere, and where one could not be lit.
    fn arrange_displays(&mut self, _size: (usize, usize), _places: &[(String, View)]) -> bool {
        false
    }

    /// Set the display `id` to the mode of `size` nearest `rate`
    /// (`Displays.setMode`). False where it cannot be.
    fn set_display_mode(&mut self, _id: &str, _size: (usize, usize), _rate: f64) -> bool {
        false
    }

    /// The parts of the frame the displays show, when they have changed
    /// since this was last asked: for the renderer to say which of them it
    /// drew on ([`Backend::drawn_on`]). Empty for the one display there
    /// nearly always is, when nothing is to be said.
    fn new_parts(&mut self) -> Option<Vec<View>> {
        None
    }

    /// What was drawn since the last frame is in these of the parts, a bit
    /// each: the displays that show the others keep what they have.
    fn drawn_on(&mut self, _parts: u64) {}

    /// The mouse pointer as it shows now, where it is not in the frames
    /// the program draws: for a recording of the screen. `None` while none
    /// shows (hidden by the program, or for a finger).
    fn pointer_picture(&self) -> Option<crate::record::Pointer> {
        None
    }

    /// The clipboard this window's display server keeps for all its apps:
    /// `None` where the window is not in one, and the clipboard is the
    /// system's or this process's own (see [`crate::clipboard`]).
    fn clipboard(&mut self) -> Option<String> {
        None
    }

    /// Put `text` on the display server's clipboard; false where there is
    /// none to put it on.
    fn set_clipboard(&mut self, _text: &str) -> bool {
        false
    }
}
