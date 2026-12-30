//! `Compositor` — Shine for a display server: the windows of other Shine
//! programs, as images to draw and targets to send input to.
//!
//! A window manager written in Saule opens its own window (the whole screen
//! on Saule Linux, an ordinary window on a desktop), calls
//! `Compositor.start()`, and from then on every Shine program it starts opens
//! its window *here* instead (see [`crate::protocol`]). The window manager
//! decides everything a window manager decides — where each window goes, how
//! big it is, which one has focus, what the title bars look like — and uses
//! this class only for the plumbing:
//!
//! ```saule
//! Window.create(title: "wm")
//! local width, height = Window.getSize()     -- the real screen size
//! Compositor.start()
//! Os.spawn("/bin/apps/gamemaker")
//!
//! while Window.isOpen() do
//!   for ev in Compositor.poll() do           -- ev: WindowEvent
//!     match ev.kind
//!       case WindowEventKind.Opened then     -- ev.id, ev.title, ev.width, ev.height
//!         -- The app only asked for ev.width × ev.height; the WM decides.
//!         Compositor.configure(ev.id, width, height)
//!       case WindowEventKind.Closed then …   -- ev.id
//!       case _ then nil
//!     end
//!   end
//!   for ev: table in Window.pollEvents() do
//!     -- route input: Compositor.sendKey(focused, key, true, shift, ctrl, alt) …
//!   end
//!   Graphics.clear()
//!   for id: integer in Compositor.windows() do
//!     local image = Compositor.image(id)
//!     if image != nil then Graphics.draw(image!, x, y) end
//!   end
//!   Graphics.present()
//! end
//! ```

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

use saule_ipc::{ConnId, Handler, Looper, ObjRef, ObjectId, SharedMemory, Wire};
use saule_sdk::prelude::*;
use saule_sdk::saule_export;

use crate::objects::Image;
use crate::protocol::{BYTES_PER_PIXEL, DEFAULT_SERVICE, DISPLAY_ENV};
use crate::state;

/// Something that happened to a window, for `Compositor.poll`.
enum Happened {
    Opened(i64, String, i64, i64, bool),
    Frame(i64),
    Title(i64, String),
    Cursor(i64, String),
    Fullscreen(i64, bool),
    TextInput(i64, bool),
    TitleBar(i64, f64),
    Move(i64),
    TitleAction(i64),
    OwnFrame(i64, bool),
    Minimise(i64),
    Zoom(i64),
    Glass(i64),
    Closed(i64),
}

/// What happened to an app's window, for `Compositor.poll`.
#[saule_enum]
#[derive(Clone, Copy, PartialEq)]
pub enum WindowEventKind {
    /// An app opened a window: `id`, `title`, the `width` and `height` it
    /// asked for, and whether it is `resizable`.
    Opened,
    /// The window has new pixels in `Compositor.image(id)`.
    Frame,
    /// The app changed the window's `title`.
    Title,
    /// The app wants the mouse `cursor` shown over its window to be another
    /// one: `"arrow"`, `"ibeam"`, `"hand"`, …
    Cursor,
    /// The app asks for its window to fill the whole screen (`fullscreen`
    /// true: a video, a presentation, a browser's F11), or to be shown as
    /// before (false).
    Fullscreen,
    /// The app wants typed text (`textInput` true: a text field has the
    /// keyboard), or no longer does: where the machine has no keyboard, an
    /// on-screen one is shown.
    TextInput,
    /// The app draws the window's top strip itself, `barHeight` high (its
    /// toolbar with the title in it), or (0) gives it back: a server that
    /// takes it draws only the window's buttons over the strip and says so
    /// (`Compositor.setTitleBar`).
    TitleBar,
    /// The app's strip was pressed where none of its controls is: the
    /// window is to move with the pointer until the button is let go.
    Move,
    /// The app's strip was double-clicked there: what a double-click on a
    /// title bar does is to be done.
    TitleAction,
    /// The app draws its window's whole frame itself, its title bar and
    /// its buttons among it (`ownFrame` true), or no longer does: a
    /// server that takes it draws none of its own over the window.
    OwnFrame,
    /// The app asks for its window to be minimised: its own minimise
    /// button.
    Minimise,
    /// The app asks for its window to be zoomed, or zoomed back: its own
    /// maximise button.
    Zoom,
    /// The app named the parts of its window that are glass, or changed
    /// them (`Compositor.glass`): what is behind the window shows there,
    /// blurred, through the app's pixels, which keep their alpha.
    Glass,
    /// The window is gone: its app closed it or ended.
    Closed,
}

/// One thing that happened to an app's window since the last
/// `Compositor.poll`. `id` is always set; fields that do not apply to its
/// `kind` are `""` or `0`.
#[saule_class]
pub struct WindowEvent {
    kind: WindowEventKind,
    id: i64,
    title: String,
    width: i64,
    height: i64,
    resizable: bool,
    cursor: String,
    fullscreen: bool,
    text_input: bool,
    bar_height: f64,
    own_frame: bool,
}

impl WindowEvent {
    fn blank(kind: WindowEventKind, id: i64) -> Self {
        WindowEvent {
            kind,
            id,
            title: String::new(),
            width: 0,
            height: 0,
            resizable: true,
            cursor: String::new(),
            fullscreen: false,
            text_input: false,
            bar_height: 0.0,
            own_frame: false,
        }
    }

    fn from_happened(h: Happened) -> Self {
        match h {
            Happened::Opened(id, title, width, height, resizable) => WindowEvent {
                title,
                width,
                height,
                resizable,
                ..WindowEvent::blank(WindowEventKind::Opened, id)
            },
            Happened::Frame(id) => WindowEvent::blank(WindowEventKind::Frame, id),
            Happened::Title(id, title) => WindowEvent {
                title,
                ..WindowEvent::blank(WindowEventKind::Title, id)
            },
            Happened::Cursor(id, cursor) => WindowEvent {
                cursor,
                ..WindowEvent::blank(WindowEventKind::Cursor, id)
            },
            Happened::Fullscreen(id, fullscreen) => WindowEvent {
                fullscreen,
                ..WindowEvent::blank(WindowEventKind::Fullscreen, id)
            },
            Happened::TextInput(id, text_input) => WindowEvent {
                text_input,
                ..WindowEvent::blank(WindowEventKind::TextInput, id)
            },
            Happened::TitleBar(id, bar_height) => WindowEvent {
                bar_height,
                ..WindowEvent::blank(WindowEventKind::TitleBar, id)
            },
            Happened::Move(id) => WindowEvent::blank(WindowEventKind::Move, id),
            Happened::TitleAction(id) => WindowEvent::blank(WindowEventKind::TitleAction, id),
            Happened::OwnFrame(id, own_frame) => WindowEvent {
                own_frame,
                ..WindowEvent::blank(WindowEventKind::OwnFrame, id)
            },
            Happened::Minimise(id) => WindowEvent::blank(WindowEventKind::Minimise, id),
            Happened::Zoom(id) => WindowEvent::blank(WindowEventKind::Zoom, id),
            Happened::Glass(id) => WindowEvent::blank(WindowEventKind::Glass, id),
            Happened::Closed(id) => WindowEvent::blank(WindowEventKind::Closed, id),
        }
    }
}

#[saule_methods]
impl WindowEvent {
    /// What happened.
    #[saule(getter)]
    pub fn kind(&self) -> WindowEventKind {
        self.kind
    }

    /// The window it happened to: the id the other `Compositor` functions
    /// take.
    #[saule(getter)]
    pub fn id(&self) -> i64 {
        self.id
    }

    /// The window's title, for `Opened` and `Title`.
    #[saule(getter)]
    pub fn title(&self) -> String {
        self.title.clone()
    }

    /// The width the app asked for, for `Opened`. Only a request: the
    /// window gets the size `Compositor.configure` gives it.
    #[saule(getter)]
    pub fn width(&self) -> i64 {
        self.width
    }

    /// The height the app asked for, for `Opened`. Only a request: the
    /// window gets the size `Compositor.configure` gives it.
    #[saule(getter)]
    pub fn height(&self) -> i64 {
        self.height
    }

    /// Whether the app lets its window be resized, for `Opened`: one that
    /// doesn't (an About box, a dialog) is drawn at the size it asked for,
    /// which a window manager might take as a sign it should float.
    #[saule(getter)]
    pub fn resizable(&self) -> bool {
        self.resizable
    }

    /// The cursor's name, for `Cursor`.
    #[saule(getter)]
    pub fn cursor(&self) -> String {
        self.cursor.clone()
    }

    /// For `OwnFrame`: whether the app draws its window's whole frame.
    #[saule(getter, name = "ownFrame")]
    pub fn own_frame(&self) -> bool {
        self.own_frame
    }

    /// For `TextInput`: whether the app wants typed text.
    #[saule(getter, name = "textInput")]
    pub fn text_input(&self) -> bool {
        self.text_input
    }

    /// For `Fullscreen`: whether the window is to fill the screen.
    #[saule(getter)]
    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// For `TitleBar`: how high the strip the app draws itself is, 0 where
    /// it gives the strip back.
    #[saule(getter, name = "barHeight")]
    pub fn bar_height(&self) -> f64 {
        self.bar_height
    }
}

struct Frame {
    mem: SharedMemory,
    w: i64,
    h: i64,
}

struct Win {
    conn: ConnId,
    /// The app's events object, for input and `configure`.
    events: ObjectId,
    title: String,
    pid: Option<u32>,
    /// What app the window is, where the app said (`setApp`): for one
    /// process showing other programs' windows (a Wayland bridge), each
    /// window its own program's. Empty where it did not say.
    app: String,
    /// The size the app draws at, from its last `attach`.
    frame: Option<Frame>,
    /// The latest frame, as the image `Compositor.image` hands out — one
    /// object, kept, so every call returns the same image.
    image: Option<(SObject<Image>, i64, i64)>,
    /// The GPU buffers the app shared for its frames (`attachShared`), and
    /// their size, until the next frame takes them into the renderer.
    #[cfg(target_os = "linux")]
    shared: Option<(Vec<crate::gpu::dmabuf::DmaBuf>, i64, i64)>,
    /// The size of the buffers last shared: what a shared frame is.
    shared_size: (i64, i64),
    /// The parts of the window that are glass (`setGlass`): x, y, w, h in
    /// its pixels. Its frames keep their alpha while there are any.
    glass: Vec<[i64; 4]>,
    /// Whether the pointer was last told to the app as a finger
    /// (`tell_touch`); `None` before it was told at all.
    told_touch: Option<bool>,
    /// Whether the window has the keyboard (`Compositor.sendFocus`).
    focused: bool,
    /// The app wants the pointer held while it has (`holdPointer`).
    holds: bool,
}

/// The window the pointer is held for: the one with the keyboard, where it
/// asked. Any other window, or the server's own search or menu, taking the
/// keyboard frees the pointer.
fn holder(windows: impl IntoIterator<Item = (i64, bool, bool)>) -> Option<i64> {
    windows.into_iter().find(|&(_, focused, holds)| focused && holds).map(|(id, ..)| id)
}

impl Server {
    fn holder(&self) -> Option<i64> {
        holder(self.windows.iter().map(|(&id, w)| (id, w.focused, w.holds)))
    }
}

struct Server {
    name: String,
    /// Taken out while calls are being answered.
    looper: Option<Looper>,
    windows: BTreeMap<i64, Win>,
    next_id: i64,
    happened: Vec<Happened>,
    /// What a window is told as it opens, before its first frame
    /// (`Compositor.setOpening`): its size (0 by 0 for the one it asked
    /// for) and its scale (0 for none said).
    opening: (i64, i64, f64),
    /// And the insets it is told as it opens (`Compositor.setOpeningInsets`):
    /// top, right, bottom, left.
    opening_insets: (i64, i64, i64, i64),
}

thread_local! {
    static SERVER: RefCell<Option<Server>> = const { RefCell::new(None) };
}

fn with_server<R>(f: impl FnOnce(&mut Server) -> Result<R, String>) -> Result<R, String> {
    SERVER.with(|s| match s.borrow_mut().as_mut() {
        Some(server) => f(server),
        None => Err("the compositor is not started — call Compositor.start() first".into()),
    })
}

/// What the display server can be woken by: its socket, which apps
/// connect to, and each app's connection. None while it is not started.
#[cfg(unix)]
pub(crate) fn wait_fds() -> Vec<std::os::fd::RawFd> {
    SERVER.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(|srv| srv.looper.as_ref().map(|looper| looper.raw_fds()))
            .unwrap_or_default()
    })
}

/// Whether this process is the display server for `service` — so its own
/// `Window.create` opens a real window rather than one inside itself.
pub(crate) fn serving(service: &str) -> bool {
    SERVER.with(|s| s.borrow().as_ref().is_some_and(|srv| srv.name == service))
}

fn int(w: &Wire) -> Result<i64, String> {
    match w {
        Wire::Int(i) => Ok(*i),
        _ => Err("expected an integer".into()),
    }
}

/// Answers apps' calls about their windows.
struct Apps;

impl Apps {
    fn owned(s: &mut Server, from: ConnId, id: i64) -> Result<&mut Win, String> {
        s.windows
            .get_mut(&id)
            .filter(|w| w.conn == from)
            .ok_or_else(|| format!("no window {id} of yours"))
    }

    /// The window's image, `w` × `h`: the one it has, or a new one when
    /// there is none or it is another size.
    fn image_for(id: i64, image: Option<(SObject<Image>, i64, i64)>, w: i64, h: i64) -> Result<i64, String> {
        match image {
            Some((img, iw, ih)) if (iw, ih) == (w, h) => Ok(img.borrow()?.handle),
            _ => {
                let handle = state::draw(|g| g.new_blank_image(w, h))??;
                let img = SObject::new(Image::from_handle(handle)?);
                with_server(|s| {
                    if let Some(win) = s.windows.get_mut(&id) {
                        win.image = Some((img, w, h));
                    }
                    Ok(())
                })?;
                Ok(handle)
            }
        }
    }

    /// Show the app's frame `index` from the buffers it shared: nothing is
    /// copied, the window's image is that buffer (see
    /// `Renderer::show_shared_frame`). An error when the GPU can't take the
    /// buffers, which tells the app to send pixels instead.
    ///
    /// The frame is `size`, the corner of the buffer the app drew in (the
    /// whole buffer, from an app that doesn't say): a window being resized
    /// draws a new size into the buffers it has, and the window's image
    /// becomes that size while the buffers stay the ones already taken in.
    #[cfg(target_os = "linux")]
    fn commit_shared(from: ConnId, id: i64, index: usize, size: Option<(i64, i64)>) -> Result<(), String> {
        let (buffers, (bw, bh), image, opaque) = with_server(|s| {
            let win = Apps::owned(s, from, id)?;
            Ok((win.shared.take(), win.shared_size, win.image.clone(), win.glass.is_empty()))
        })?;
        if bw <= 0 || bh <= 0 {
            return Err("a shared frame before any shared buffers".into());
        }
        let (w, h) = size.unwrap_or((bw, bh));
        if w <= 0 || h <= 0 || w > bw || h > bh {
            return Err(format!("a {w}×{h} frame in {bw}×{bh} buffers"));
        }
        let before = match &image {
            Some((img, _, _)) => Some(img.borrow()?.handle),
            None => None,
        };
        let handle = Apps::image_for(id, image, w, h)?;
        state::draw(|g| {
            let idx = g.canvas_index(handle, "Compositor")?;
            // A new image for a new size, the same buffers: they go with it.
            if let (None, Some(before)) = (&buffers, before.filter(|&b| b != handle)) {
                let from = g.canvas_index(before, "Compositor")?;
                g.move_shared_frames(from, idx);
            }
            let buffers = buffers.as_ref().map(|(b, w, h)| (b.as_slice(), *w as usize, *h as usize));
            // Shine's own buffers, in its order (a Wayland app's come
            // through the bridge the same way, taken as Shine's too).
            g.show_shared_frame(idx, buffers, index, false, opaque)
        })??;
        with_server(|s| {
            s.happened.push(Happened::Frame(id));
            Ok(())
        })
    }

    /// Make the app's latest frame the window's image.
    /// Show the frame in the window's shared memory: all of it, or only
    /// the rectangle `part` (x, y, w, h) where that is all that changed.
    fn commit(from: ConnId, id: i64, part: Option<(i64, i64, i64, i64)>) -> Result<(), String> {
        // Read the frame (the part of it that changed) and what image there
        // is, then let go of the server before calling into the renderer.
        let (pixels, w, h, image, part, opaque) = with_server(|s| {
            let win = Apps::owned(s, from, id)?;
            let frame = win.frame.as_ref().ok_or("a frame committed before any attach")?;
            let (fw, fh) = (frame.w, frame.h);
            // Only a part of an image there is already, of this size; and
            // all of it where the window has glass, whose alpha is kept.
            let opaque = win.glass.is_empty();
            let part = part
                .filter(|_| opaque)
                .filter(|_| matches!(&win.image, Some((_, iw, ih)) if (*iw, *ih) == (fw, fh)))
                .filter(|&(x, y, w, h)| x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= fw && y + h <= fh)
                .filter(|&(_, _, w, h)| w * h < fw * fh)
                .map(|(x, y, w, h)| (x as usize, y as usize, w as usize, h as usize));
            let all = frame.mem.as_slice();
            let pixels = match part {
                Some((x, y, w, h)) => {
                    let stride = fw as usize * BYTES_PER_PIXEL;
                    let mut rows = Vec::with_capacity(w * h * BYTES_PER_PIXEL);
                    for row in y..y + h {
                        let at = row * stride + x * BYTES_PER_PIXEL;
                        rows.extend_from_slice(&all[at..at + w * BYTES_PER_PIXEL]);
                    }
                    rows
                }
                None => all.to_vec(),
            };
            Ok((pixels, fw, fh, win.image.clone(), part, opaque))
        })?;
        let handle = Apps::image_for(id, image, w, h)?;
        match part {
            Some(rect) => state::draw(|g| g.upload_opaque_rect(handle, &pixels, rect))??,
            None => state::draw(|g| g.upload_window_frame(handle, &pixels, opaque))??,
        }
        with_server(|s| {
            s.happened.push(Happened::Frame(id));
            Ok(())
        })
    }
}

impl Handler for Apps {
    fn call(
        &mut self,
        looper: &mut Looper,
        from: ConnId,
        _key: u64,
        method: &str,
        args: Vec<Wire>,
    ) -> Result<Vec<Wire>, String> {
        match method {
            "createWindow" => {
                // `resizable` came later, last: a client from before it
                // sends four, and its window is resizable, as they all were.
                let (title, w, h, events, resizable) = match args.as_slice() {
                    [Wire::Str(title), w, h, Wire::Object(ObjRef::Remote { id: events, .. })] => {
                        (title, w, h, events, true)
                    }
                    [
                        Wire::Str(title),
                        w,
                        h,
                        Wire::Object(ObjRef::Remote { id: events, .. }),
                        Wire::Bool(resizable),
                    ] => (title, w, h, events, *resizable),
                    _ => return Err("createWindow(title, w, h, events, resizable?)".into()),
                };
                let (w, h) = (int(w)?, int(h)?);
                let pid = looper.peer(from).and_then(|p| p.pid);
                let title = title.clone();
                let events = *events;
                let (id, opening) = with_server(|s| {
                    s.next_id += 1;
                    let id = s.next_id;
                    s.windows.insert(
                        id,
                        Win {
                            conn: from,
                            events,
                            title: title.clone(),
                            pid,
                            app: String::new(),
                            frame: None,
                            image: None,
                            #[cfg(target_os = "linux")]
                            shared: None,
                            shared_size: (0, 0),
                            glass: Vec::new(),
                            told_touch: None,
                            focused: false,
                            holds: false,
                        },
                    );
                    s.happened.push(Happened::Opened(id, title, w, h, resizable));
                    Ok((id, (s.opening, s.opening_insets)))
                })?;
                // Said before the answer, so the app has them before it
                // draws at all: its first frame is at the size and scale it
                // will be shown at, and it is not laid out twice.
                let ((width, height, scale), (top, right, bottom, left)) = opening;
                if scale > 0.0 {
                    let _ = looper.send(from, events, "scale", vec![Wire::Float(scale)]);
                }
                if top > 0 || right > 0 || bottom > 0 || left > 0 {
                    let insets = vec![Wire::Int(top), Wire::Int(right), Wire::Int(bottom), Wire::Int(left)];
                    let _ = looper.send(from, events, "insets", insets);
                }
                if resizable && width > 0 && height > 0 {
                    let _ = looper.send(from, events, "configure", vec![Wire::Int(width), Wire::Int(height)]);
                }
                Ok(vec![Wire::Int(id)])
            }
            "attach" => {
                let mut args = args.into_iter();
                let (Some(id), Some(Wire::Shm(handle, len)), Some(w), Some(h)) =
                    (args.next(), args.next(), args.next(), args.next())
                else {
                    return Err("attach(id, pixels, w, h)".into());
                };
                let (id, w, h) = (int(&id)?, int(&w)?, int(&h)?);
                if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
                    return Err(format!("attach: a {w}×{h} frame"));
                }
                let need = (w * h) as usize * BYTES_PER_PIXEL;
                if (len as usize) < need {
                    return Err(format!("attach: {len} bytes for a {w}×{h} frame"));
                }
                let mem = SharedMemory::from_fd(handle, need).map_err(|e| format!("attach: {e}"))?;
                with_server(|s| {
                    Apps::owned(s, from, id)?.frame = Some(Frame { mem, w, h });
                    Ok(Vec::new())
                })
            }
            "commit" => {
                let id = int(args.first().ok_or("commit(id)")?)?;
                // `commit(id, x, y, w, h)`: only that part changed.
                let part = match args.get(1..5) {
                    Some([x, y, w, h]) => Some((int(x)?, int(y)?, int(w)?, int(h)?)),
                    _ => None,
                };
                Apps::commit(from, id, part)?;
                Ok(Vec::new())
            }
            // An app drawing on the GPU shares two buffers for its frames
            // instead of shared memory: what each holds is described with
            // it, as dma-buf importers need (see `gpu::dmabuf`).
            #[cfg(target_os = "linux")]
            "attachShared" => {
                let mut args = args.into_iter();
                let id = int(&args.next().ok_or("attachShared(id, …)")?)?;
                let (w, h) = (int(&args.next().ok_or("attachShared: w")?)?, int(&args.next().ok_or("attachShared: h")?)?);
                if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
                    return Err(format!("attachShared: a {w}×{h} frame"));
                }
                // As many as the app draws in turn: a Shine app two, a
                // Wayland app (through a bridge) as many as it made.
                let mut buffers = Vec::with_capacity(2);
                while let Some(first) = args.next() {
                    let (Wire::Fd(fd), Some(fourcc), Some(stride), Some(offset), Some(modifier)) =
                        (first, args.next(), args.next(), args.next(), args.next())
                    else {
                        return Err("attachShared(id, w, h, [fd, fourcc, stride, offset, modifier] × 1 to 8)".into());
                    };
                    buffers.push(crate::gpu::dmabuf::DmaBuf {
                        fd,
                        fourcc: int(&fourcc)? as u32,
                        stride: int(&stride)? as u32,
                        offset: int(&offset)? as u32,
                        modifier: int(&modifier)? as u64,
                    });
                }
                if buffers.is_empty() || buffers.len() > 8 {
                    return Err(format!("attachShared: {} buffers", buffers.len()));
                }
                with_server(|s| {
                    let win = Apps::owned(s, from, id)?;
                    win.shared = Some((buffers, w, h));
                    win.shared_size = (w, h);
                    Ok(Vec::new())
                })
            }
            #[cfg(target_os = "linux")]
            "commitShared" => {
                let (id, index, size) = match args.as_slice() {
                    [id, index] => (id, index, None),
                    [id, index, w, h] => (id, index, Some((int(w)?, int(h)?))),
                    _ => return Err("commitShared(id, index [, w, h])".into()),
                };
                Apps::commit_shared(from, int(id)?, int(index)? as usize, size)?;
                Ok(Vec::new())
            }
            // What the GPU here can do for an app drawing on its own:
            // whether it takes its buffers (`attachShared`), and its OpenGL
            // version, OpenGL ES or not. All false and 0 with no GPU.
            "gpu" => {
                let (imports, major, minor, es) =
                    state::draw(|g| g.gpu_for_apps())?.unwrap_or((false, 0, 0, false));
                Ok(vec![Wire::Bool(imports), Wire::Int(major.into()), Wire::Int(minor.into()), Wire::Bool(es)])
            }
            // One clipboard for every app: the server's own, which is the
            // desktop's where the server is a window on one.
            "getClipboard" => Ok(vec![Wire::Str(crate::clipboard::text())]),
            "setClipboard" => {
                let [Wire::Str(text)] = args.as_slice() else {
                    return Err("setClipboard(text)".into());
                };
                crate::clipboard::put(text.clone())?;
                Ok(Vec::new())
            }
            "setTitle" | "setCursor" => {
                let [id, Wire::Str(text)] = args.as_slice() else {
                    return Err(format!("{method}(id, text)"));
                };
                let id = int(id)?;
                let text = text.clone();
                with_server(|s| {
                    let win = Apps::owned(s, from, id)?;
                    if method == "setTitle" {
                        win.title = text.clone();
                        s.happened.push(Happened::Title(id, text));
                    } else {
                        s.happened.push(Happened::Cursor(id, text));
                    }
                    Ok(Vec::new())
                })
            }
            "setTextInput" => {
                let [id, Wire::Bool(on)] = args.as_slice() else {
                    return Err("setTextInput(id, on)".into());
                };
                let (id, on) = (int(id)?, *on);
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(Happened::TextInput(id, on));
                    Ok(Vec::new())
                })
            }
            "holdPointer" => {
                let [id, Wire::Bool(on)] = args.as_slice() else {
                    return Err("holdPointer(id, on)".into());
                };
                let (id, on) = (int(id)?, *on);
                with_server(|s| {
                    Apps::owned(s, from, id)?.holds = on;
                    Ok(Vec::new())
                })
            }
            "setFullscreen" => {
                let [id, Wire::Bool(on)] = args.as_slice() else {
                    return Err("setFullscreen(id, on)".into());
                };
                let (id, on) = (int(id)?, *on);
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(Happened::Fullscreen(id, on));
                    Ok(Vec::new())
                })
            }
            "setTitleBar" => {
                let [id, height] = args.as_slice() else {
                    return Err("setTitleBar(id, height)".into());
                };
                let id = int(id)?;
                let height = match height {
                    Wire::Float(f) if f.is_finite() => f.max(0.0),
                    Wire::Int(i) => (*i).max(0) as f64,
                    _ => 0.0,
                };
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(Happened::TitleBar(id, height));
                    Ok(Vec::new())
                })
            }
            "setGlass" => {
                let [id, Wire::List(rects)] = args.as_slice() else {
                    return Err("setGlass(id, rects)".into());
                };
                let id = int(id)?;
                let mut glass = Vec::new();
                for rect in rects {
                    let Wire::List(sides) = rect else {
                        return Err("setGlass: each part is {x, y, w, h}".into());
                    };
                    let [x, y, w, h] = sides.as_slice() else {
                        return Err("setGlass: each part is {x, y, w, h}".into());
                    };
                    let (w, h) = (int(w)?, int(h)?);
                    if w > 0 && h > 0 {
                        glass.push([int(x)?, int(y)?, w, h]);
                    }
                }
                with_server(|s| {
                    let win = Apps::owned(s, from, id)?;
                    if win.glass != glass {
                        win.glass = glass;
                        s.happened.push(Happened::Glass(id));
                    }
                    Ok(Vec::new())
                })
            }
            "setOwnFrame" => {
                let [id, Wire::Bool(on)] = args.as_slice() else {
                    return Err("setOwnFrame(id, on)".into());
                };
                let id = int(id)?;
                let on = *on;
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(Happened::OwnFrame(id, on));
                    Ok(Vec::new())
                })
            }
            "minimise" | "zoom" => {
                let id = int(args.first().ok_or_else(|| format!("{method}(id)"))?)?;
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(if method == "minimise" { Happened::Minimise(id) } else { Happened::Zoom(id) });
                    Ok(Vec::new())
                })
            }
            "startMove" | "titleAction" => {
                let id = int(args.first().ok_or_else(|| format!("{method}(id)"))?)?;
                with_server(|s| {
                    Apps::owned(s, from, id)?;
                    s.happened.push(if method == "startMove" { Happened::Move(id) } else { Happened::TitleAction(id) });
                    Ok(Vec::new())
                })
            }
            "setApp" => {
                let [id, Wire::Str(app)] = args.as_slice() else {
                    return Err("setApp(id, app)".into());
                };
                let id = int(id)?;
                let app = app.clone();
                with_server(|s| {
                    Apps::owned(s, from, id)?.app = app;
                    Ok(Vec::new())
                })
            }
            "close" => {
                let id = int(args.first().ok_or("close(id)")?)?;
                with_server(|s| {
                    if s.windows.get(&id).is_some_and(|w| w.conn == from) {
                        s.windows.remove(&id);
                        s.happened.push(Happened::Closed(id));
                    }
                    Ok(Vec::new())
                })
            }
            other => Err(format!("the display server has no call `{other}`")),
        }
    }

    fn disconnected(&mut self, _: &mut Looper, conn: ConnId) {
        // The app ended or crashed: its windows go with it.
        let _ = with_server(|s| {
            let gone: Vec<i64> = s
                .windows
                .iter()
                .filter(|(_, w)| w.conn == conn)
                .map(|(&id, _)| id)
                .collect();
            for id in gone {
                s.windows.remove(&id);
                s.happened.push(Happened::Closed(id));
            }
            Ok(())
        });
    }
}

/// A one-way call to window `id`'s app. A window whose app has gone is
/// reported closed by the next `poll`, so this does not fail for it.
fn tell(id: i64, method: &str, args: Vec<Wire>) -> Result<(), String> {
    with_server(|s| {
        // A window that has closed is still on the screen for a moment
        // where the server shows it going: what is said to it meanwhile
        // goes nowhere.
        let Some(win) = s.windows.get(&id) else {
            return Ok(());
        };
        let (conn, events) = (win.conn, win.events);
        if let Some(lp) = s.looper.as_mut() {
            let _ = lp.send(conn, events, method, args);
        }
        Ok(())
    })
}

// --- Exports -------------------------------------------------------------------------

/// `Compositor.start([service])` — become the display server: Shine
/// programs this process starts from now on open their windows here. The
/// service defaults to `"saule.display"`. Open this process's own window
/// first: the windows of others are drawn into it.
#[saule_export(class = "Compositor", name = "start")]
fn compositor_start(service: Option<String>) -> Result<(), String> {
    state::with(|_| ()).map_err(|_| "Compositor.start: open a window first (Window.create)")?;
    if SERVER.with(|s| s.borrow().is_some()) {
        return Err("Compositor.start: already started".into());
    }
    let name = service.unwrap_or_else(|| DEFAULT_SERVICE.to_string());
    let mut looper = Looper::new();
    looper
        .publish(&name, 0)
        .map_err(|e| format!("Compositor.start: {e}"))?;
    // Safety: set before the programs that read it are started, and Saule
    // runs one thread; nothing else is reading the environment meanwhile.
    unsafe { std::env::set_var(DISPLAY_ENV, &name) };
    SERVER.with(|s| {
        *s.borrow_mut() = Some(Server {
            name,
            looper: Some(looper),
            windows: BTreeMap::new(),
            next_id: 0,
            opening: (0, 0, 0.0),
            opening_insets: (0, 0, 0, 0),
            happened: Vec::new(),
        })
    });
    Ok(())
}

/// `Compositor.poll()` — answer what apps have sent, and return what
/// happened to their windows since the last poll, in order, as
/// `WindowEvent`s: `match ev.kind` on `WindowEventKind.Opened`, `Frame`
/// (new pixels in `image(id)`), `Title`, `Cursor` and `Closed`.
#[saule_export(class = "Compositor", name = "poll")]
fn compositor_poll() -> Result<Vec<WindowEvent>, String> {
    let mut looper = with_server(|s| {
        s.looper
            .take()
            .ok_or_else(|| "Compositor.poll: already polling".to_string())
    })?;
    let mut result = Ok(());
    // Everything that has arrived, without waiting.
    for _ in 0..64 {
        match looper.dispatch(&mut Apps, Some(Duration::ZERO)) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                result = Err(format!("Compositor.poll: {e}"));
                break;
            }
        }
    }
    let happened = with_server(|s| {
        s.looper = Some(looper);
        Ok(std::mem::take(&mut s.happened))
    })?;
    result?;
    let holder = with_server(|s| Ok(s.holder()))?;
    crate::pointer::hold(holder.is_some());
    if let (Some(id), Some(moved)) = (holder, crate::pointer::take_held()) {
        tell(id, "moved", Vec::from(moved.map(Wire::Float)))?;
    }

    Ok(happened.into_iter().map(WindowEvent::from_happened).collect())
}

/// `Compositor.windows()` — the ids of every open window, oldest first.
#[saule_export(class = "Compositor", name = "windows")]
fn compositor_windows() -> Result<Vec<i64>, String> {
    with_server(|s| Ok(s.windows.keys().copied().collect()))
}

/// `Compositor.image(id)` — the window's latest frame, to draw with
/// `Graphics.draw`; `nil` until the app has presented one. The same image
/// every call, updated in place as frames arrive — a new one only when the
/// window's size changes.
#[saule_export(class = "Compositor", name = "image")]
fn compositor_image(id: i64) -> Result<Option<SObject<Image>>, String> {
    with_server(|s| Ok(s.windows.get(&id).and_then(|w| w.image.as_ref().map(|(i, _, _)| i.clone()))))
}

/// `Compositor.title(id)` — the window's title, `nil` for no such window.
#[saule_export(class = "Compositor", name = "title")]
fn compositor_title(id: i64) -> Result<Option<String>, String> {
    with_server(|s| Ok(s.windows.get(&id).map(|w| w.title.clone())))
}

/// `Compositor.app(id)` — what app the window says it is (`setApp`), "" where
/// it said nothing: a window a Wayland bridge shows for another program
/// says which.
#[saule_export(class = "Compositor", name = "app")]
fn compositor_app(id: i64) -> Result<String, String> {
    with_server(|s| Ok(s.windows.get(&id).map(|w| w.app.clone()).unwrap_or_default()))
}

/// `Compositor.pid(id)` — the process id of the window's app, as the system
/// reports it.
#[saule_export(class = "Compositor", name = "pid")]
fn compositor_pid(id: i64) -> Result<Option<i64>, String> {
    with_server(|s| Ok(s.windows.get(&id).and_then(|w| w.pid).map(i64::from)))
}

/// `Compositor.configure(id, width, height)` — give window `id` its size.
///
/// The window manager decides how big every window is. The size an app
/// asks for in `Window.create` only arrives as a request — `ev.width` and
/// `ev.height` of its `Opened` event — and a window keeps that size until it
/// is configured. After this call the app's `Window.getSize()` returns the
/// new size, it gets a `Resized` event, and it redraws at that size; its
/// next frame arrives in `image(id)` at the new size.
///
/// Call it when a window opens, and again whenever the layout changes: a
/// window opens or closes, or the screen's own size (`Window.getSize()`)
/// changes. To fill the screen:
///
/// ```saule
/// local width, height = Window.getSize()
/// Compositor.configure(ev.id, width, height)
/// ```
#[saule_export(class = "Compositor", name = "configure")]
fn compositor_configure(id: i64, width: i64, height: i64) -> Result<(), String> {
    if width <= 0 || height <= 0 {
        return Err("Compositor.configure: width and height must be positive".into());
    }
    tell(id, "configure", vec![Wire::Int(width), Wire::Int(height)])
}

/// `Compositor.setOpening(width, height, scale)` — what every window that
/// opens from now on is told before its first frame: its size, as
/// `configure` gives it (0 by 0 leaves it the size it asked for; a window
/// that cannot be resized keeps its own), and its scale, as `sendScale`
/// gives it (0 for none). A window that opens at the size and scale it is
/// shown at draws its first frame laid out as it stays, with no second
/// layout once it is configured.
///
/// ```saule
/// local width, height = Window.getSize()
/// Compositor.setOpening(width, height, Window.getScale())
/// ```
#[saule_export(class = "Compositor", name = "setOpening")]
fn compositor_set_opening(width: i64, height: i64, scale: f64) -> Result<(), String> {
    with_server(|s| {
        s.opening = (width.max(0), height.max(0), if scale.is_finite() { scale.max(0.0) } else { 0.0 });
        Ok(())
    })
}

/// `Compositor.setOpeningInsets(top, right, bottom, left)` — the insets
/// every window that opens from now on is told before its first frame,
/// as `setInsets` gives them (all 0 for none).
#[saule_export(class = "Compositor", name = "setOpeningInsets")]
fn compositor_set_opening_insets(top: i64, right: i64, bottom: i64, left: i64) -> Result<(), String> {
    with_server(|s| {
        s.opening_insets = (top.max(0), right.max(0), bottom.max(0), left.max(0));
        Ok(())
    })
}

/// `Compositor.setInsets(id, top, right, bottom, left)` — how far in from
/// each edge the window's content is to keep, in the units of `configure`:
/// the server draws over the strip outside (a status bar over the top of
/// an app), and the app keeps its buttons and text out of it, its
/// background running on under it (`Window.getInsets`). All 0 for none.
#[saule_export(class = "Compositor", name = "setInsets")]
fn compositor_set_insets(id: i64, top: i64, right: i64, bottom: i64, left: i64) -> Result<(), String> {
    let side = |v: i64| Wire::Int(v.max(0));
    tell(id, "insets", vec![side(top), side(right), side(bottom), side(left)])
}

/// `Compositor.setTitleBar(id, on, left, right)` — the answer to a
/// window's `TitleBar`: whether the server takes the strip the app draws
/// (`on`: it draws no title bar of its own, only the window's buttons over
/// the strip), and how far in from the window's left and right edges
/// those buttons reach, for the app to keep its controls out of
/// (`Window.getTitleBar`).
#[saule_export(class = "Compositor", name = "setTitleBar")]
fn compositor_set_title_bar(id: i64, on: bool, left: f64, right: f64) -> Result<(), String> {
    let keep = |v: f64| Wire::Float(if v.is_finite() { v.max(0.0) } else { 0.0 });
    tell(id, "titleBar", vec![Wire::Bool(on), keep(left), keep(right)])
}

/// `Compositor.glass(id)` — the parts of the window its app said are glass
/// (`Window.setGlass`), each `{x, y, w, h}` in the window's pixels: the
/// server draws what is behind the window there, blurred, before the
/// window, whose pixels there are see-through as the app drew them. Empty
/// for a window with none, or no such window.
#[saule_export(class = "Compositor", name = "glass")]
fn compositor_glass(id: i64) -> Result<Vec<Vec<i64>>, String> {
    with_server(|s| Ok(s.windows.get(&id).map(|w| w.glass.iter().map(|r| r.to_vec()).collect()).unwrap_or_default()))
}

/// `Compositor.sendScale(id, scale)` — the scale the window is to draw
/// at: the server's own (`Window.getScale()`), so that a window is as
/// large and as sharp as what is around it. The window's size
/// (`configure`) and the pointer's position are in pixels all the same.
#[saule_export(class = "Compositor", name = "sendScale")]
fn compositor_send_scale(id: i64, scale: f64) -> Result<(), String> {
    tell(id, "scale", vec![Wire::Float(scale)])
}

/// `Compositor.sendInputTiming(id, repeatDelay, repeatInterval, doubleClick)`
/// — how the window's app is to time held keys and double clicks, in
/// seconds: the server's own (`Keyboard.getKeyRepeatTiming`,
/// `Mouse.getDoubleClickTime`), so that every window repeats and counts
/// clicks alike.
#[saule_export(class = "Compositor", name = "sendInputTiming")]
fn compositor_send_input_timing(
    id: i64,
    repeat_delay: f64,
    repeat_interval: f64,
    double_click: f64,
) -> Result<(), String> {
    tell(
        id,
        "timing",
        vec![
            Wire::Float(repeat_delay),
            Wire::Float(repeat_interval),
            Wire::Float(double_click),
        ],
    )
}

/// `Compositor.sendKey(id, key, down, shift, ctrl, alt)` — a key pressed or
/// released, by Shine's key name, to the window's app.
#[saule_export(class = "Compositor", name = "sendKey")]
fn compositor_send_key(
    id: i64,
    key: String,
    down: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
) -> Result<(), String> {
    tell(
        id,
        "key",
        vec![
            Wire::Str(key),
            Wire::Bool(down),
            Wire::Bool(shift),
            Wire::Bool(ctrl),
            Wire::Bool(alt),
        ],
    )
}

/// `Compositor.sendText(id, text)` — typed text, to the window's app.
#[saule_export(class = "Compositor", name = "sendText")]
fn compositor_send_text(id: i64, text: String) -> Result<(), String> {
    tell(id, "text", vec![Wire::Str(text)])
}

/// `Compositor.sendPointer(id, x, y)` — the pointer is over the window, at
/// `(x, y)` in the window's own coordinates.
#[saule_export(class = "Compositor", name = "sendPointer")]
fn compositor_send_pointer(id: i64, x: f64, y: f64) -> Result<(), String> {
    tell_touch(id)?;
    tell(id, "pointer", vec![Wire::Float(x), Wire::Float(y)])
}

/// Tell the app whether the pointer is a finger, before what it does: a
/// finger hovers nothing (`Mouse.isTouch`). Before every move too, not
/// only a press: an app that has just opened, or not been pressed in yet,
/// would take a finger's first move for a mouse's and light what is under
/// it. Said only when it changes.
fn tell_touch(id: i64) -> Result<(), String> {
    let touching = crate::pointer::touching();
    let changed = with_server(|s| {
        let Some(win) = s.windows.get_mut(&id) else {
            return Ok(false);
        };
        let changed = touch_to_tell(win.told_touch, touching);
        win.told_touch = Some(touching);
        Ok(changed)
    })?;
    if changed {
        tell(id, "touch", vec![Wire::Bool(touching)])?;
    }
    Ok(())
}

/// Whether the app is to be told the pointer is a finger, or is not, as
/// it now is: the first time, and when it changes.
fn touch_to_tell(told: Option<bool>, touching: bool) -> bool {
    told != Some(touching)
}

/// `Compositor.sendLeave(id)` — the pointer has left the window.
#[saule_export(class = "Compositor", name = "sendLeave")]
fn compositor_send_leave(id: i64) -> Result<(), String> {
    tell(id, "leave", Vec::new())
}

/// `Compositor.sendButton(id, button, down)` — a mouse button (1 left,
/// 2 right, 3 middle) pressed or released over the window.
#[saule_export(class = "Compositor", name = "sendButton")]
fn compositor_send_button(id: i64, button: i64, down: bool) -> Result<(), String> {
    // Whether a finger pressed it, first: an app scrolls by a finger's
    // drag (`Mouse.isTouch`). An app from before this ignores it.
    tell_touch(id)?;
    tell(id, "button", vec![Wire::Int(button), Wire::Bool(down)])
}

/// `Compositor.sendWheel(id, dx, dy)` — wheel movement in notches, positive
/// `dy` away from the user.
#[saule_export(class = "Compositor", name = "sendWheel")]
fn compositor_send_wheel(id: i64, dx: f64, dy: f64) -> Result<(), String> {
    tell(id, "wheel", vec![Wire::Float(dx), Wire::Float(dy)])
}

/// `Compositor.sendZoom(id, scale, x, y)` — two fingers drawn apart
/// (`scale` above 1) or together, about `x`, `y` in the window's own
/// points: a pinch, to zoom. An app from before this ignores it.
#[saule_export(class = "Compositor", name = "sendZoom")]
fn compositor_send_zoom(id: i64, scale: f64, x: f64, y: f64) -> Result<(), String> {
    tell(id, "zoom", vec![Wire::Float(scale), Wire::Float(x), Wire::Float(y)])
}

/// `Compositor.sendFocus(id, focused)` — the window gained or lost keyboard
/// focus.
#[saule_export(class = "Compositor", name = "sendFocus")]
fn compositor_send_focus(id: i64, focused: bool) -> Result<(), String> {
    with_server(|s| {
        if let Some(win) = s.windows.get_mut(&id) {
            win.focused = focused;
        }
        crate::pointer::hold(s.holder().is_some());
        Ok(())
    })?;
    tell(id, "focus", vec![Wire::Bool(focused)])
}

/// `Compositor.requestClose(id)` — ask the window's app to close it, as a
/// title bar's close button does. The app decides; `poll` reports a
/// `WindowEventKind.Closed` event when it has.
#[saule_export(class = "Compositor", name = "requestClose")]
fn compositor_request_close(id: i64) -> Result<(), String> {
    tell(id, "close", Vec::new())
}

#[cfg(test)]
mod touch_tests {
    use super::touch_to_tell;

    #[test]
    fn an_app_is_told_a_finger_points_before_its_first_move_and_on_each_change() {
        // Never told: told, finger or mouse.
        assert!(touch_to_tell(None, true));
        assert!(touch_to_tell(None, false));
        // Told already, and still so: not again, on every move.
        assert!(!touch_to_tell(Some(true), true));
        assert!(!touch_to_tell(Some(false), false));
        // A mouse after a finger, or a finger after a mouse.
        assert!(touch_to_tell(Some(true), false));
        assert!(touch_to_tell(Some(false), true));
    }
}

#[cfg(test)]
mod hold_tests {
    use super::holder;

    #[test]
    fn the_pointer_is_held_only_for_the_window_with_the_keyboard_that_asked() {
        assert_eq!(holder([]), None);
        assert_eq!(holder([(1, true, false), (2, false, true)]), None, "asked, but another has the keyboard");
        assert_eq!(holder([(1, false, false), (2, true, true)]), Some(2));
    }
}

#[cfg(test)]
mod frame_tests {
    use super::{Happened, WindowEvent, WindowEventKind};

    #[test]
    fn an_app_that_draws_its_whole_frame_and_its_buttons_asks_are_passed_on() {
        let own = WindowEvent::from_happened(Happened::OwnFrame(4, true));
        assert!(own.kind == WindowEventKind::OwnFrame && own.own_frame && own.id == 4);
        let given_back = WindowEvent::from_happened(Happened::OwnFrame(4, false));
        assert!(!given_back.own_frame);
        assert!(WindowEvent::from_happened(Happened::Minimise(4)).kind == WindowEventKind::Minimise);
        assert!(WindowEvent::from_happened(Happened::Zoom(4)).kind == WindowEventKind::Zoom);
    }
}
