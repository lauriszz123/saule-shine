//! The console backend: Shine on the bare screen of a Linux machine with no
//! desktop — Saule Linux, where the Saule program is the display.
//!
//! The "window" is the whole screen, at the screen's own resolution whatever
//! `Window.create` asked for; apps see the real size in `Window.getSize` and
//! a `Resized` event, as they would after a resize on the desktop. Frames go
//! to the display through DRM ([`display`]), input comes from evdev
//! ([`input`]), and the mouse cursor is the hardware's own where the driver
//! has one and drawn into the frames where not ([`cursor`]).
//!
//! More displays than one are in [`several`]; everything here is the first,
//! which is nearly always the only one.

mod card;
mod cursor;
mod display;
mod edid;
mod fade;
mod fingers;
mod gpu;
mod input;
mod keymap;
mod several;
mod spread;
mod touchpad;
mod turn;
mod vt;
mod watch;

use std::time::Instant;

use minifb::Key;

use crate::displays::View;
use crate::pointer::Cursor;

use super::backend::Backend;
use display::Display;
use input::Input;
use vt::Vt;

/// Whether `Window.create` should take the bare screen rather than open a
/// desktop window.
///
/// `SHINE_BACKEND=console` or `desktop` decides outright. Otherwise: yes when
/// there is no desktop session to open a window in (neither `DISPLAY` nor
/// `WAYLAND_DISPLAY`) and the kernel draws screens through DRM.
///
/// Not "when there is a `card0`": on a machine started by UEFI the
/// firmware's framebuffer is `card0` (simpledrm) until the chip's own
/// driver takes the screen over, which is then `card1`, and for a moment
/// there may be no card at all. [`Display::open`] finds the card, and
/// waits for one.
pub(super) fn wanted() -> bool {
    match std::env::var("SHINE_BACKEND").as_deref() {
        Ok("console") => return true,
        Ok("desktop") => return false,
        _ => {}
    }
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()));
    !desktop && std::path::Path::new("/sys/class/drm").is_dir()
}

pub(super) struct Console {
    /// The displays beside the first. Before the GPU they draw with.
    several: several::Several,
    /// Drawing on the screen through the GPU, where there is one and the
    /// driver shows the cursor itself (see `gpu`). Before the display whose
    /// device it draws on.
    gpu: Option<gpu::ConsoleGpu>,
    input: Input,
    display: Display,
    /// Dropped last: the terminal comes back once the screen is let go.
    _vt: Option<Vt>,
    cursor: Cursor,
    /// What it was last drawn as, and that picture (`look`).
    looked: cursor::Look,
    picture: cursor::Picture,
    cursor_visible: bool,
    /// Not shown yet, as nothing of ours is on the screen (`presented`).
    cursor_waits: bool,
    /// The pointer was hidden for a finger (see `crate::pointer::touching`).
    touch_hidden: bool,
    /// The driver shows the cursor itself.
    hardware_cursor: bool,
    /// The pointer put away while a controller is played with (`fade`),
    /// and how far it is faded, as last shown.
    played_away: bool,
    fade: fade::Fade,
    opacity: f32,
    /// Where the cursor was last shown, as what, and how faded (in 256ths):
    /// a cursor drawn into the frames needs a new frame when any changes.
    shown: Option<((i32, i32), cursor::Look, u8)>,
    /// When the program was last told the pointer moved, and when it is
    /// next to be, for motion held back (see `rest`).
    motion_told: Instant,
    motion_due: Option<Instant>,
    /// Quarter turns clockwise the picture is turned on the panel (see
    /// `turn`).
    turns: u8,
}

/// How often at most a program resting is told the pointer moved, where
/// the hardware cursor shows it moving in between.
const MOTION_EVERY: std::time::Duration = std::time::Duration::from_millis(33);

/// The same for a pointer held for a window (`pointer::hold`): a game's
/// view turns by it, and is to have it for each frame it draws.
const HELD_EVERY: std::time::Duration = std::time::Duration::from_millis(8);

/// The pointer before anything says otherwise.
const ARROW: cursor::Look = cursor::Look { style: Cursor::Arrow, round: false, scale: 1.0 };

impl Console {
    pub(super) fn open() -> Result<Console, String> {
        let vt = Vt::take();
        let display = Display::open().map_err(|e| format!("Window.create: {e}"))?;
        let input = Input::open(display.size());
        let mut console = Console {
            several: several::Several::start(),
            gpu: None,
            input,
            display,
            _vt: vt,
            cursor: Cursor::Arrow,
            looked: ARROW,
            picture: cursor::Picture::of(ARROW),
            cursor_visible: true,
            cursor_waits: true,
            // Hidden from the start where only a finger points (`Input::open`).
            touch_hidden: crate::pointer::touching(),
            hardware_cursor: false,
            played_away: false,
            fade: fade::Fade::shown(),
            opacity: 1.0,
            shown: None,
            motion_told: Instant::now(),
            motion_due: None,
            turns: 0,
        };
        console.upload_cursor();
        // The GPU only with the hardware cursor: a cursor drawn into the
        // frames is drawn by the CPU, into the CPU's copy.
        if console.hardware_cursor {
            match gpu::ConsoleGpu::new(&console.display) {
                // OpenGL with no GPU behind it: the CPU draws faster by
                // Shine's own code than by Mesa's.
                Ok(gpu)
                    if !crate::gpu::drawing_forced()
                        && gpu
                            .device()
                            .is_some_and(|dev| crate::gpu::software_renderer(&dev.description)) =>
                {
                    let description = gpu.device().map(|dev| dev.description.clone());
                    crate::gpu::set_problem(&format!(
                        "no driver took the graphics chip, only Mesa's software OpenGL ({})",
                        description.unwrap_or_default()
                    ));
                    crate::gpu::children_draw_on_cpu();
                    gpu.give_up();
                    crate::gpu::give_back_memory();
                }
                Ok(gpu) => {
                    if let Some(dev) = gpu.device() {
                        crate::gpu::set_renderer(&dev.description);
                        if crate::gpu::tracing() {
                            eprintln!("shine: drawing on the GPU: {}", dev.description);
                        }
                    }
                    console.gpu = Some(gpu);
                }
                Err(e) => {
                    crate::gpu::set_problem(&e);
                    crate::gpu::children_draw_on_cpu();
                }
            }
        } else {
            crate::gpu::set_problem("the screen's controller has no cursor of its own");
        }
        console.follow_displays();
        Ok(console)
    }

    fn pointer(&self) -> (i32, i32) {
        (self.input.pos.0 as i32, self.input.pos.1 as i32)
    }

    /// Give the hardware cursor the current image, or find out there is no
    /// hardware cursor.
    fn upload_cursor(&mut self) {
        self.draw_cursor();
        if self.several() {
            self.place_pointers();
            return;
        }
        let mut image = self.picture.argb(display::CURSOR_SIZE);
        fade::faded(&mut image, self.opacity);
        self.hardware_cursor = self.display.set_cursor_image(&image);
        if self.hardware_cursor {
            if self.shows_cursor() {
                self.move_hardware_cursor();
            } else {
                self.display.hide_cursor();
            }
        }
        if std::env::var_os("SHINE_TRACE_PRESENT").is_some() {
            let how = if self.hardware_cursor {
                "hardware"
            } else {
                "drawn into the frames"
            };
            eprintln!("shine: mouse cursor: {how}");
        }
    }

    fn hide_hardware_cursor(&mut self) {
        if self.several() {
            self.place_pointers();
        } else {
            self.display.hide_cursor();
        }
    }

    /// What the pointer looks like now.
    fn look(&self) -> cursor::Look {
        cursor::Look { style: self.cursor, round: crate::pointer::round(), scale: self.scale() }
    }

    /// Have the picture that is (`look`); whether it is another.
    fn draw_cursor(&mut self) -> bool {
        let look = self.look();
        if look == self.looked {
            return false;
        }
        self.looked = look;
        self.picture = cursor::Picture::of(look);
        true
    }

    /// The program wants the pointer shown, as a shape and not hidden,
    /// and no finger has it.
    fn shows_cursor(&self) -> bool {
        !self.cursor_waits
            && self.cursor_visible
            && self.cursor != Cursor::Hidden
            && !self.touch_hidden
            && self.opacity > 0.0
    }

    /// After each frame: once the first is on the screen, the pointer comes
    /// to it. An error where that one could not be put there.
    fn presented(&mut self) -> Result<(), String> {
        if !self.cursor_waits {
            return Ok(());
        }
        if let Some(e) = self.display.trouble() {
            return Err(format!("no screen to draw on: {e}"));
        }
        if self.display.begun() {
            self.cursor_waits = false;
            if self.hardware_cursor && self.shows_cursor() {
                self.upload_cursor();
            }
        }
        Ok(())
    }

    /// Put the pointer away after a controller's been in use a while, and
    /// back once the mouse or the touchpad moved it; fade it a step.
    fn play(&mut self, moved: bool) {
        let now = Instant::now();
        if moved {
            self.input.play_over();
            if self.played_away {
                self.played_away = false;
                self.fade.towards(1.0, fade::SHOWING, now);
            }
        } else if !self.played_away && self.input.played(now) >= fade::HIDE_AFTER {
            self.played_away = true;
            self.fade.towards(0.0, fade::HIDING, now);
        }
        let opacity = self.fade.at(now);
        if opacity == self.opacity {
            return;
        }
        let was = self.shows_cursor();
        self.opacity = opacity;
        if self.hardware_cursor && self.cursor_visible && self.cursor != Cursor::Hidden && !self.touch_hidden {
            if opacity > 0.0 {
                self.upload_cursor();
            } else if was {
                self.hide_hardware_cursor();
            }
        }
    }

    /// What a cursor drawn into the frames shows now.
    fn drawn(&self) -> Option<((i32, i32), cursor::Look, u8)> {
        (!self.pointers_drawn() && self.shows_cursor())
            .then(|| (self.panel_pointer(), self.look(), (self.opacity * 255.0).round() as u8))
    }

    fn move_hardware_cursor(&mut self) {
        if self.several() {
            self.place_pointers();
            return;
        }
        let (x, y) = self.panel_pointer();
        let hot = self.picture.hotspot;
        self.display.move_cursor(x - hot.0, y - hot.1);
    }

    /// Where the pointer is on the panel, the screen turned or not.
    fn panel_pointer(&self) -> (i32, i32) {
        let (w, h) = self.display.size();
        let (x, y) = turn::to_panel(self.input.pos, (w as f64, h as f64), self.turns);
        (x as i32, y as i32)
    }
}

impl Backend for Console {
    fn is_open(&self) -> bool {
        true
    }

    fn size(&self) -> (usize, usize) {
        self.several.size().unwrap_or_else(|| turn::turned_size(self.display.size(), self.turns))
    }

    fn scale(&self) -> f64 {
        crate::window::screen_scale(self.display.size(), self.display.millimetres())
    }

    fn backing_scale(&self) -> f64 {
        1.0
    }

    fn pump(&mut self) {
        self.watch_displays();
        let before = self.pointer();
        self.input.pump();
        // A finger took the pointer, or a mouse took it back.
        let touching = crate::pointer::touching();
        if touching != self.touch_hidden {
            self.touch_hidden = touching;
            if self.hardware_cursor && self.cursor_visible && self.cursor != Cursor::Hidden {
                if touching {
                    self.hide_hardware_cursor();
                } else {
                    self.upload_cursor();
                }
            }
        }
        // Round now, or an arrow again (`Mouse.setRound`).
        if self.hardware_cursor && self.looked.round != crate::pointer::round() {
            self.upload_cursor();
        }
        let moved = self.pointer() != before;
        self.play(moved);
        if self.hardware_cursor && self.shows_cursor() && moved {
            self.move_hardware_cursor();
        }
    }

    fn present(&mut self, buf: &[u32], w: usize, h: usize) -> Result<(), String> {
        self.pump();
        if self.several() {
            self.draw_cursor();
            self.show_several(Some((buf, (w, h))), None)?;
            return self.presented();
        }
        let drawn = self.drawn();
        if drawn.is_some() {
            self.draw_cursor();
        }
        let picture = &self.picture;
        self.display.present(buf, w, h, self.turns, |frame, pitch, sw, sh| {
            if let Some(((x, y), _, opacity)) = drawn {
                picture.draw_at(frame, pitch, sw, sh, x, y, f32::from(opacity) / 255.0);
            }
        });
        self.shown = drawn;
        self.presented()
    }

    fn gpu_device(&self) -> Option<std::rc::Rc<crate::gpu::Device>> {
        self.gpu.as_ref().and_then(|g| g.device())
    }

    fn present_texture(&mut self, texture: &crate::gpu::Texture) -> Result<bool, String> {
        self.pump();
        let several = self.several();
        let Some(gpu) = self.gpu.as_mut() else {
            return Ok(false);
        };
        let shown = if several {
            self.show_several(None, Some(texture))
        } else {
            gpu.present(&mut self.display, texture, self.turns)
        };
        // The chip's first picture refused: the processor's is tried next.
        let shown = shown.and_then(|()| self.presented());
        if let Err(e) = shown {
            if crate::gpu::tracing() {
                eprintln!("shine: the GPU failed ({e}); drawing on the CPU");
            }
            self.several.without_gpu();
            self.gpu = None;
            return Ok(false);
        }
        Ok(true)
    }

    /// Wait for input, `timeout` at the longest: for a key, the pointer or
    /// a touch from any device, or for an app of this display server
    /// (`compositor`) to send something, a frame or a call. A display
    /// server that is shown nothing new and has nothing to do sleeps, where
    /// it went round at the screen's rate: about a fifth of the processor of
    /// a netbook, all the time, to find out each sixtieth of a second that
    /// nothing had happened.
    ///
    /// Not while something moves by itself (see `Input::moving`), and not
    /// for longer than until the devices are looked for again.
    ///
    /// The pointer moving, and nothing else, is shown at once where the
    /// screen's controller draws the pointer itself (the hardware cursor,
    /// which `pump` moves), and the program is told of it at most every
    /// [`MOTION_EVERY`]: a mouse reports up to a thousand times a second,
    /// and the program went round its loop for each (in a display server,
    /// with the window under the pointer told of each too): a tenth of a
    /// netbook's processor for moving the mouse over nothing.
    fn rest(&mut self, timeout: std::time::Duration) -> bool {
        let started = Instant::now();
        loop {
            let now = Instant::now();
            // A cursor drawn into the frames fades frame by frame.
            if self.input.moving() || (!self.pointers_drawn() && self.fade.going(now)) {
                return false;
            }
            let input = self.input.fds();
            let watched = input.len();
            let mut fds: Vec<libc::pollfd> = input
                .into_iter()
                .chain(crate::compositor::wait_fds())
                .chain(crate::state::wake_fds())
                .chain(self.several.fd())
                .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
                .collect();
            let mut wait = timeout.saturating_sub(started.elapsed()).min(self.input.next_scan());
            // The hardware cursor fading, a step each sixtieth of a second;
            // a controller in use, looked at until it is time the pointer
            // went.
            if self.fade.going(now) {
                wait = wait.min(std::time::Duration::from_millis(16));
            } else if !self.played_away && self.input.playing(now) {
                wait = wait.min(std::time::Duration::from_millis(250));
            }
            if let Some(due) = self.several.due(now) {
                wait = wait.min(due);
            }
            // Motion swallowed: the program is told when its turn comes.
            if let Some(due) = self.motion_due {
                wait = wait.min(due.saturating_duration_since(Instant::now()));
            }
            // Whole milliseconds, rounded up: see `Client::rest`.
            let millis = (wait.as_micros() as u64).div_ceil(1000).max(1);
            // SAFETY: `fds` is a valid array of `fds.len()` pollfd structs,
            // and the descriptors are this process's own, open while it runs.
            let ready = unsafe {
                libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis.min(i32::MAX as u64) as i32)
            };
            let happened = self.input.happened();
            let at = self.pointer();
            self.pump();
            let now = Instant::now();
            // The time is up, or something other than the pointer moving
            // came (an app's frame or call is on the other descriptors, or
            // a call to the program's own services on those it gave).
            let other = self.input.happened() != happened || fds[watched..].iter().any(|p| p.revents != 0);
            // A held pointer's movement is told at the same pace.
            let held = crate::pointer::held_moved();
            let moved = self.pointer() != at || held;
            let every = if held { HELD_EVERY } else { MOTION_EVERY };
            let due = self.motion_due.is_some_and(|due| now >= due);
            if ready <= 0 || other || due || !self.pointers_drawn() || started.elapsed() >= timeout {
                self.motion_due = None;
                if moved || due {
                    self.motion_told = now;
                }
                return true;
            }
            if !moved {
                continue;
            }
            // Only the pointer moved: told now if it has not been for a
            // while, else when it is next its turn.
            if now.duration_since(self.motion_told) >= every {
                self.motion_told = now;
                return true;
            }
            self.motion_due.get_or_insert(self.motion_told + every);
        }
    }

    /// The screen shows its last picture until it is given another.
    fn keeps_frame(&self) -> bool {
        true
    }

    fn wants_present(&self) -> bool {
        self.drawn() != self.shown || self.owing()
    }

    fn keys_down(&self) -> Vec<Key> {
        self.input.held().to_vec()
    }

    fn is_key_down(&self, key: Key) -> bool {
        self.input.held().contains(&key)
    }

    fn locks(&self) -> (bool, bool) {
        self.input.locks()
    }

    fn mouse_pos(&self) -> Option<(f64, f64)> {
        Some(self.input.pos)
    }

    fn mouse_pos_clamped(&self) -> (f64, f64) {
        self.input.pos
    }

    fn mouse_buttons(&self) -> [bool; 3] {
        self.input.buttons.shown()
    }

    fn mouse_button_place(&self, button: usize, down: bool) -> Option<(f64, f64)> {
        self.input.buttons.place(button, down)
    }

    fn wheel(&self) -> (f64, f64) {
        self.input.wheel
    }

    fn zoom(&self) -> Option<(f64, f64, f64)> {
        self.input.zoom.map(|(scale, (x, y))| (scale, x, y))
    }

    fn zoom_seen(&mut self) {
        self.input.zoom = None;
    }

    fn is_active(&mut self) -> bool {
        true
    }

    // The screen has no title, no position and nothing to be on top of.
    fn set_title(&mut self, _title: &str) {}

    fn position(&self) -> (i64, i64) {
        (0, 0)
    }

    fn set_position(&mut self, _x: i64, _y: i64) {}

    fn set_topmost(&mut self, _topmost: bool) {}

    fn set_cursor(&mut self, cursor: Cursor) {
        if cursor != self.cursor {
            self.cursor = cursor;
            if self.hardware_cursor {
                self.upload_cursor();
            }
        }
    }

    fn set_screen_power(&mut self, on: bool) -> bool {
        self.several.set_power(on);
        !self.display.lit() || self.display.set_power(on)
    }

    fn set_rotation(&mut self, turns: u8) -> bool {
        let turns = turns % 4;
        if turns != self.turns {
            self.turns = turns;
            self.input.turn(self.display.size(), turns);
            self.turned();
            if self.hardware_cursor && self.shows_cursor() {
                self.move_hardware_cursor();
            }
        }
        true
    }

    fn arrange_displays(&mut self, size: (usize, usize), places: &[(String, View)]) -> bool {
        self.arrange(size, places)
    }

    fn set_display_mode(&mut self, id: &str, size: (usize, usize), rate: f64) -> bool {
        self.set_mode(id, size, rate)
    }

    fn new_parts(&mut self) -> Option<Vec<View>> {
        self.parts()
    }

    fn drawn_on(&mut self, parts: u64) {
        self.drew_on(parts);
    }

    fn pointer_picture(&self) -> Option<crate::record::Pointer> {
        let ((x, y), hot, wide) = (self.pointer(), self.picture.hotspot, display::CURSOR_SIZE);
        self.shows_cursor().then(|| crate::record::Pointer {
            at: (x - hot.0, y - hot.1),
            picture: self.picture.argb(wide),
            wide,
            opacity: self.opacity,
        })
    }

    fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
        if self.hardware_cursor {
            if visible {
                self.upload_cursor();
            } else {
                self.hide_hardware_cursor();
            }
        }
    }
}
