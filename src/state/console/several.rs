//! More than one display.
//!
//! The first is the one the program started on, driven by [`Console`]
//! itself as it always was. The others are here: each a [`Display`] of its
//! own, showing its part of the one frame there is (see `spread`). One that
//! is plugged in shows the whole frame, a mirror, until the program says
//! what goes where (`Displays.arrange`); from then on one plugged in later
//! is dark until the program has a place for it.
//!
//! Each is shown a frame only when something was drawn on its part, and
//! only once its last one is on the glass: a slow display does not hold up
//! a fast one, and one with nothing new on it costs nothing.
//!
//! On the chip that draws, the GPU puts each part on its display. One on
//! another chip (a laptop whose HDMI socket is the NVIDIA's) gets its
//! pixels copied: the GPU makes its part the size of the panel, and the
//! processor carries it over.
//!
//! With one display none of this is there but the wait for another
//! (`watch`), and frames, pointer and memory are as if it were not.

use std::rc::Rc;
use std::time::{Duration, Instant};

use super::card::Card;
use super::display::{Display, CURSOR_SIZE};
use super::spread;
use super::watch::{Plugged, Watch};
use super::{cursor, fade, gpu, turn, Console};
use crate::displays::{self, Found, View};
use crate::gpu::Texture;

/// How long a display is waited for that does not say its frame is shown.
const LOST: Duration = Duration::from_millis(500);

/// Pixels the processor drew, and how many a row and how many rows.
type Drawn<'a> = (&'a [u32], (usize, usize));

/// A display that is not the first.
pub(super) struct Other {
    // Before the display they are shown on.
    sheet: Option<gpu::OtherSheet>,
    display: Display,
    card: u32,
    pointer: Pointer,
    turn: Turn,
    /// Its part as it was read back from the GPU, for one on another chip.
    copied: Vec<u32>,
}

impl Other {
    fn is_owed(&self) -> bool {
        self.turn.owed && self.turn.view.is_some() && self.display.lit() && !self.display.asleep()
    }
}

/// When a display is next to be shown a frame.
struct Turn {
    /// The part of the frame it shows; none while it is dark.
    view: Option<View>,
    /// Something was drawn there that it does not show yet.
    owed: bool,
    /// When it was last given a frame.
    given: Instant,
}

impl Turn {
    fn new(view: Option<View>) -> Turn {
        Turn { view, owed: true, given: Instant::now() }
    }

    fn give(&mut self) {
        self.given = Instant::now();
        self.owed = false;
    }
}

/// The pointer on a display whose controller draws it by itself.
#[derive(Default)]
struct Pointer {
    /// The controller does; where not, it is drawn into the frames.
    own: bool,
    /// What it was last given to draw, and the picture of it.
    look: Option<(cursor::Look, u8)>,
    picture: Option<cursor::Picture>,
    shown: Option<(i32, i32)>,
}

pub(super) struct Several {
    others: Vec<Other>,
    watch: Watch,
    first: Turn,
    first_pointer: Pointer,
    /// The frame's size, once the program has laid the displays out.
    arranged: Option<(usize, usize)>,
    /// The parts are not those the renderer was last told.
    news: bool,
    /// A turned first display's part, before it is turned.
    upright: Vec<u32>,
}

impl Several {
    pub(super) fn start() -> Several {
        Several {
            others: Vec::new(),
            watch: Watch::start(),
            first: Turn::new(None),
            first_pointer: Pointer::default(),
            arranged: None,
            news: false,
            upright: Vec::new(),
        }
    }

    /// What says that a display was plugged in or out.
    pub(super) fn fd(&self) -> Option<std::os::fd::RawFd> {
        self.watch.fd()
    }

    pub(super) fn due(&self, now: Instant) -> Option<Duration> {
        self.watch.due(now)
    }

    /// The frame's size as the program set it.
    pub(super) fn size(&self) -> Option<(usize, usize)> {
        self.arranged
    }

    /// The other displays' panels off, or on again.
    pub(super) fn set_power(&mut self, on: bool) {
        for other in &mut self.others {
            if other.display.lit() {
                other.display.set_power(on);
            }
        }
        self.owe_all();
    }

    /// The GPU is gone: the processor draws from here on.
    pub(super) fn without_gpu(&mut self) {
        for other in &mut self.others {
            other.sheet = None;
        }
        self.owe_all();
    }

    fn owe_all(&mut self) {
        self.first.owed = true;
        for other in &mut self.others {
            other.turn.owed = true;
        }
    }
}

/// The ids of what is plugged in: a display's own, with its socket added
/// where two say they are the same one.
fn ids(all: &[Plugged]) -> Vec<String> {
    let keys: Vec<String> = all.iter().map(Plugged::key).collect();
    all.iter()
        .zip(&keys)
        .map(|(one, key)| match keys.iter().filter(|k| *k == key).count() {
            1 => key.clone(),
            _ => format!("{key}@{}", one.connector),
        })
        .collect()
}

/// What of `seen` is a display beside the first, which is in `place` of
/// card `card`. Not the firmware's picture of a screen a driver has since
/// taken over, nor a laptop's own panel said a second time by its other
/// chip, which could show on it too.
fn beside<'a>(seen: &'a [Plugged], card: u32, place: &str) -> Vec<&'a Plugged> {
    let first = seen.iter().find(|p| p.card == card && p.connector == place);
    let mut found: Vec<&Plugged> = Vec::new();
    for one in seen {
        let same = |other: &Plugged| {
            other.built_in() && one.built_in() && one.edid.is_some() && other.edid == one.edid && other.card != one.card
        };
        let is_first = first.is_some_and(|f| std::ptr::eq(f, one));
        let twice = first.is_some_and(same) || found.iter().any(|f| same(f));
        if !is_first && !twice && !one.connector.starts_with("Unknown") {
            found.push(one);
        }
    }
    found
}

impl Console {
    /// Whether the displays are driven here: there is more than one, or the
    /// one there is does not simply show the frame as it is.
    pub(super) fn several(&self) -> bool {
        !self.several.others.is_empty() || self.first_view() != self.upright_panel()
    }

    /// All of the first display's panel, as the program has it.
    fn upright_panel(&self) -> View {
        View::whole(turn::turned_size(self.display.size(), self.turns))
    }

    /// What the first display shows, or would.
    fn first_view(&self) -> View {
        match self.several.arranged {
            Some(_) => self.several.first.view.unwrap_or_default(),
            None => self.upright_panel(),
        }
    }

    /// Whether the first display shows something.
    fn first_shows(&self) -> bool {
        self.display.lit() && self.first_view().w > 0
    }

    /// The parts of the frame that are shown, the first display's first.
    fn views(&self) -> Vec<View> {
        let first = self.first_shows().then(|| self.first_view());
        first.into_iter().chain(self.several.others.iter().filter_map(|o| o.turn.view)).collect()
    }

    fn displays(&self) -> impl Iterator<Item = &Display> {
        std::iter::once(&self.display).chain(self.several.others.iter().map(|o| &o.display))
    }

    /// Take in what the kernel said of the displays, if anything.
    pub(super) fn watch_displays(&mut self) {
        let first = self.display.card();
        let Several { watch, others, .. } = &mut self.several;
        let ask = || {
            first.ask();
            for (i, other) in others.iter().enumerate() {
                let known = |c: u32| c == first.number || others[..i].iter().any(|o| o.card == c);
                if !known(other.card) {
                    other.display.card().ask();
                }
            }
        };
        if watch.changed(Instant::now(), ask) {
            self.follow_displays();
        }
    }

    /// Light what was plugged in, and let go of what was pulled out.
    pub(super) fn follow_displays(&mut self) {
        let seen = self.several.watch.seen.clone();
        let card = self.display.card().number;
        let there = |card: u32, place: &str| seen.iter().any(|p| p.card == card && p.connector == place);
        self.several.others.retain_mut(|other| {
            let stays = there(other.card, &other.display.place);
            if !stays {
                other.display.put_out();
            }
            stays
        });
        let beside: Vec<Plugged> = beside(&seen, card, &self.display.place).into_iter().cloned().collect();

        // The first pulled out: dark, once there is another to look at, and
        // lit again when it is back. With no other it is left as it is, and
        // a cable put back in finds it so.
        let first_there = there(card, &self.display.place);
        if !first_there && !beside.is_empty() {
            self.display.put_out();
        } else if first_there && self.display.lit() {
            self.display.say_again();
        } else if first_there && self.several.arranged.is_none() {
            self.relight_first();
        }

        for plugged in beside {
            let known = |o: &Other| o.card == plugged.card && o.display.place == plugged.connector;
            if self.several.others.iter().any(known) {
                continue;
            }
            match self.light(&plugged) {
                Ok(other) => self.several.others.push(other),
                Err(e) => eprintln!("shine: {} is plugged in but cannot be used: {e}", plugged.connector),
            }
        }
        self.laid_out(None);
    }

    fn relight_first(&mut self) {
        let taken = self.taken(self.display.card().number);
        let relit = self.display.light_again(&taken);
        if let Err(e) = relit.and_then(|()| self.fit_first_sheet()) {
            eprintln!("shine: {} cannot be used again: {e}", self.display.place);
        }
        self.several.first_pointer = Pointer::default();
    }

    /// The GPU's buffers for the first display, the size of its mode.
    fn fit_first_sheet(&mut self) -> Result<(), String> {
        match self.gpu.as_mut() {
            Some(gpu) => gpu.resize(&self.display),
            None => Ok(()),
        }
    }

    /// The display controllers of card `card` in use.
    fn taken(&self, card: u32) -> Vec<drm::control::crtc::Handle> {
        self.displays().filter(|d| d.lit() && d.card().number == card).map(Display::crtc).collect()
    }

    /// Light the display `plugged` tells of.
    fn light(&self, plugged: &Plugged) -> Result<Other, String> {
        let open = self.displays().map(Display::card).find(|c| c.number == plugged.card);
        let card = match open {
            Some(card) => Rc::clone(card),
            None => {
                let failed = |e| format!("/dev/dri/card{}: {e}", plugged.card);
                Rc::new(Card::open(plugged.card).map_err(failed)?)
            }
        };
        let display = Display::at(card, &plugged.connector, &self.taken(plugged.card))?;
        // Until the program arranges them, a mirror.
        let view = self.several.arranged.is_none().then(|| self.upright_panel());
        let mut other = Other {
            sheet: None,
            display,
            card: plugged.card,
            pointer: Pointer::default(),
            turn: Turn::new(view),
            copied: Vec::new(),
        };
        self.give_sheet(&mut other);
        Ok(other)
    }

    /// Have the GPU draw on `other`, where it is on the GPU's chip and its
    /// controller draws the pointer; else its pixels are copied.
    fn give_sheet(&self, other: &mut Other) {
        other.sheet = None;
        let blank = vec![0; CURSOR_SIZE * CURSOR_SIZE];
        other.pointer = Pointer { own: other.display.set_cursor_image(&blank), ..Pointer::default() };
        let same = Rc::ptr_eq(other.display.card(), self.display.card());
        if let Some(gpu) = self.gpu.as_ref().filter(|_| same && other.pointer.own) {
            match gpu.sheet_for(&other.display) {
                Ok(sheet) => other.sheet = Some(sheet),
                Err(e) => eprintln!("shine: {}: {e}; its picture is copied", other.display.place),
            }
        }
    }

    fn renew_sheet(&mut self, n: usize) {
        let mut other = self.several.others.remove(n);
        self.give_sheet(&mut other);
        self.several.others.insert(n, other);
    }

    /// The first display's picture was turned on it: what mirrors it shows
    /// another shape.
    pub(super) fn turned(&mut self) {
        if self.several() {
            self.laid_out(None);
        }
    }

    /// The displays or their parts are others: tell the input, the renderer
    /// and the program. `pointer` is where it goes, along with the display
    /// it was on; none for where it is.
    fn laid_out(&mut self, pointer: Option<(f64, f64)>) {
        let several = self.several();
        let whole = self.upright_panel();
        if self.several.arranged.is_none() {
            for other in self.several.others.iter_mut().filter(|o| o.display.lit()) {
                other.turn.view = Some(whole);
            }
        }
        self.several.owe_all();
        self.several.news = true;

        let size = self.several.arranged.unwrap_or((whole.w, whole.h));
        let first = self.first_view();
        let touched = (several && first.w > 0).then(|| (first, spread::fit(first, (whole.w, whole.h))));
        let views = if several { self.views() } else { Vec::new() };
        let pointer = pointer.unwrap_or(self.input.pos);
        self.input.lay_out(size, views, touched, pointer);
        // Given anew: as with one display from the start, or each its own.
        self.several.first_pointer = Pointer::default();
        if self.hardware_cursor {
            if self.shows_cursor() {
                self.upload_cursor();
            } else {
                self.hide_hardware_cursor();
            }
        } else if several {
            self.place_pointers();
        }
        self.publish();
    }

    /// Say what displays there are (`Displays.list`).
    fn publish(&self) {
        let seen = &self.several.watch.seen;
        let ids = ids(seen);
        let found = |display: &Display, view: Option<View>| {
            let at = seen.iter().position(|p| p.card == display.card().number && p.connector == display.place);
            let plugged = at.map(|n| &seen[n]);
            Found {
                id: at.map_or_else(|| display.place.clone(), |n| ids[n].clone()),
                name: plugged.and_then(|p| p.edid.as_ref()).map(|e| e.name.clone()).unwrap_or_default(),
                place: display.place.clone(),
                built_in: plugged.is_some_and(Plugged::built_in),
                pixels: display.size(),
                rate: display.rate(),
                millimetres: display.millimetres(),
                modes: display.modes(),
                view,
            }
        };
        let mut all = Vec::new();
        // One pulled out is no display, but for the only one there is: a
        // chip that never says what is plugged into it has one all the same.
        let card = self.display.card().number;
        let first_there = seen.iter().any(|p| p.card == card && p.connector == self.display.place);
        if first_there || self.several.others.is_empty() {
            all.push(found(&self.display, self.first_shows().then(|| self.first_view())));
        }
        all.extend(self.several.others.iter().map(|o| found(&o.display, o.turn.view)));
        // Without a GPU a frame is memory, and as large as there is of it.
        let largest = self.gpu.as_ref().map_or(0, gpu::ConsoleGpu::largest);
        displays::set(all, largest);
    }

    /// The display called `id`: `None` for the first, or which other.
    fn called(&self, id: &str) -> Option<Option<usize>> {
        let seen = &self.several.watch.seen;
        let at = ids(seen).iter().position(|i| i == id).map(|n| &seen[n]);
        let is = |d: &Display| match at {
            Some(p) => d.card().number == p.card && d.place == p.connector,
            None => d.place == id,
        };
        match self.several.others.iter().position(|o| is(&o.display)) {
            Some(n) => Some(Some(n)),
            None => is(&self.display).then_some(None),
        }
    }

    /// See `Displays.arrange`.
    pub(super) fn arrange(&mut self, size: (usize, usize), places: &[(String, View)]) -> bool {
        let Some(named) = places.iter().map(|(id, v)| Some((self.called(id)?, *v))).collect::<Option<Vec<_>>>() else {
            return false;
        };
        let part = |which: Option<usize>| named.iter().find(|(n, _)| *n == which).map(|(_, v)| *v);
        // Where on its display the pointer is, to be there still.
        let pointer = self.input.pos;
        let others = self.several.others.iter().enumerate();
        let went = std::iter::once((None, self.first_view()))
            .chain(others.filter_map(|(n, o)| Some((Some(n), o.turn.view?))))
            .find(|(_, view)| view.holds(pointer))
            .and_then(|(which, old)| {
                let shape = View::whole((old.w, old.h));
                Some(spread::in_frame(spread::on_panel(pointer, old, shape)?, part(which)?, shape))
            });

        self.several.arranged = Some(size);
        self.several.first.view = part(None);
        // Those left out first: theirs are the controllers the others may
        // need.
        if part(None).is_none() {
            self.display.put_out();
        }
        for (n, other) in self.several.others.iter_mut().enumerate() {
            other.turn.view = part(Some(n));
            if other.turn.view.is_none() {
                other.display.put_out();
                other.sheet = None;
            }
        }
        let mut all = true;
        if part(None).is_some() && !self.display.lit() {
            self.relight_first();
            all &= self.display.lit();
        }
        for n in 0..self.several.others.len() {
            if self.several.others[n].turn.view.is_none() || self.several.others[n].display.lit() {
                continue;
            }
            let taken = self.taken(self.several.others[n].card);
            let other = &mut self.several.others[n];
            if let Err(e) = other.display.light_again(&taken) {
                eprintln!("shine: {} cannot be used: {e}", other.display.place);
                other.turn.view = None;
                all = false;
                continue;
            }
            self.renew_sheet(n);
        }
        // Back to one display that shows the frame as it is: nothing is
        // arranged any more, and it turns and changes as one always did.
        let whole = self.upright_panel();
        if self.several.others.is_empty() && self.first_view() == whole && size == (whole.w, whole.h) {
            self.several.arranged = None;
        }
        self.laid_out(went);
        all
    }

    /// See `Displays.setMode`.
    pub(super) fn set_mode(&mut self, id: &str, (w, h): (usize, usize), rate: f64) -> bool {
        let done = match self.called(id) {
            None => return false,
            Some(None) => {
                let done = self.display.set_mode(w, h, rate).and_then(|()| self.fit_first_sheet());
                self.input.turn(self.display.size(), self.turns);
                done
            }
            Some(Some(n)) => {
                let done = self.several.others[n].display.set_mode(w, h, rate);
                if done.is_ok() && self.several.others[n].display.lit() {
                    self.renew_sheet(n);
                }
                done
            }
        };
        if let Err(e) = &done {
            eprintln!("shine: {id}: {e}");
        }
        self.laid_out(None);
        done.is_ok()
    }

    /// See `Backend::new_parts`.
    pub(super) fn parts(&mut self) -> Option<Vec<View>> {
        if !std::mem::take(&mut self.several.news) {
            return None;
        }
        Some(if self.several() { self.views() } else { Vec::new() })
    }

    /// See `Backend::drawn_on`: the bits are in the order of [`Console::views`].
    pub(super) fn drew_on(&mut self, parts: u64) {
        let mut bit = 0;
        let mut drawn = |shown: bool| {
            let on = shown && parts >> bit.min(63) & 1 == 1;
            bit += usize::from(shown);
            on
        };
        let first = self.first_shows();
        self.several.first.owed |= drawn(first);
        for other in &mut self.several.others {
            other.turn.owed |= drawn(other.turn.view.is_some());
        }
    }

    /// A display has not been shown all that was drawn on it.
    pub(super) fn owing(&self) -> bool {
        self.several() && (self.first_is_owed() || self.several.others.iter().any(Other::is_owed))
    }

    fn first_is_owed(&self) -> bool {
        self.several.first.owed && self.first_shows() && !self.display.asleep()
    }

    /// Every lit display's controller draws the pointer by itself.
    pub(super) fn pointers_drawn(&self) -> bool {
        self.hardware_cursor && self.several.others.iter().all(|o| o.pointer.own || !o.display.lit())
    }

    /// The pointer drawn into frames moved: those displays need new ones.
    fn pointer_went(&mut self) {
        self.several.first.owed |= !self.hardware_cursor;
        for other in &mut self.several.others {
            other.turn.owed |= !other.pointer.own;
        }
    }

    /// Put the pointer where it is, on the displays that show that place,
    /// and take it off the others.
    pub(super) fn place_pointers(&mut self) {
        let at = self.shows_cursor().then_some(self.input.pos);
        let opacity = (self.opacity * 255.0).round() as u8;
        let look = self.look();
        if self.hardware_cursor && self.display.lit() {
            let (view, whole) = (self.first_view(), self.upright_panel());
            let (turns, panel) = (self.turns, self.display.size());
            let fit = spread::fit(view, (whole.w, whole.h));
            let on = at.and_then(|at| spread::on_panel(at, view, fit)).map(|at| {
                let (x, y) = turn::to_panel(at, (panel.0 as f64, panel.1 as f64), turns);
                (x as i32, y as i32)
            });
            self.several.first_pointer.show(&mut self.display, on, scaled(look, view, fit), opacity);
        }
        for other in &mut self.several.others {
            let Some(view) = other.turn.view.filter(|_| other.pointer.own && other.display.lit()) else {
                continue;
            };
            let fit = spread::fit(view, other.display.size());
            let on = at.and_then(|at| spread::on_panel(at, view, fit)).map(|(x, y)| (x as i32, y as i32));
            other.pointer.show(&mut other.display, on, scaled(look, view, fit), opacity);
        }
    }

    /// Show the frame on the displays that are owed one: `texture`, where
    /// the GPU drew it, or else `buf`. Waits only while none of them can
    /// take it.
    pub(super) fn show_several(&mut self, buf: Option<Drawn>, texture: Option<&Texture>) -> Result<(), String> {
        let drawn = self.drawn();
        if drawn != self.shown {
            self.pointer_went();
            self.shown = drawn;
        }
        let size = buf.map(|(_, size)| size).or(texture.map(|t| (t.w, t.h)));
        // Laid out anew, and the program has not drawn at that size yet.
        if self.several.arranged.is_some() && self.several.arranged != size {
            return Ok(());
        }
        let started = Instant::now();
        while self.owing() && started.elapsed() < LOST {
            let mut any = false;
            for card in self.cards() {
                card.hear(Duration::ZERO);
            }
            if self.first_is_owed() && self.display.ready(self.several.first.given.elapsed()) {
                self.show_first(buf, texture)?;
                self.several.first.give();
                any = true;
            }
            for n in 0..self.several.others.len() {
                let other = &mut self.several.others[n];
                if other.is_owed() && other.display.ready(other.turn.given.elapsed()) {
                    self.show_other(n, buf, texture)?;
                    self.several.others[n].turn.give();
                    any = true;
                }
            }
            if any {
                break;
            }
            self.wait_for_a_display();
        }
        Ok(())
    }

    /// The cards the displays are on, each once.
    fn cards(&self) -> Vec<Rc<Card>> {
        let mut cards: Vec<Rc<Card>> = Vec::new();
        for display in self.displays() {
            if !cards.iter().any(|c| Rc::ptr_eq(c, display.card())) {
                cards.push(Rc::clone(display.card()));
            }
        }
        cards
    }

    fn wait_for_a_display(&self) {
        let cards = self.cards();
        let mut fds: Vec<libc::pollfd> =
            cards.iter().map(|c| libc::pollfd { fd: c.fd(), events: libc::POLLIN, revents: 0 }).collect();
        // SAFETY: a valid array of that many pollfd structs, their
        // descriptors open for as long as `cards` is there.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
    }

    fn show_first(&mut self, buf: Option<Drawn>, texture: Option<&Texture>) -> Result<(), String> {
        let view = self.first_view();
        if let Some((gpu, texture)) = self.gpu.as_mut().zip(texture) {
            return gpu.present_part(&mut self.display, texture, view, self.turns);
        }
        let Some((buf, size)) = buf else {
            return Ok(());
        };
        let drawn = (!self.hardware_cursor && self.shows_cursor()).then(|| (self.input.pos, self.look(), self.opacity));
        if self.turns == 0 {
            self.display.present_part(buf, size, view, |bytes, pitch, w, h| {
                draw_pointer(drawn, view, bytes, pitch, (w, h));
            });
            return Ok(());
        }
        // Turned: made upright first, the pointer on it, and turned whole.
        let upright = turn::turned_size(self.display.size(), self.turns);
        let copy = &mut self.several.upright;
        copy.resize(upright.0 * upright.1, 0);
        // SAFETY: the same memory as bytes; any four bytes are a pixel.
        let bytes = unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr().cast::<u8>(), copy.len() * 4) };
        spread::copy_part(buf, size, view, bytes, upright.0 * 4, upright, spread::fit(view, upright));
        draw_pointer(drawn, view, bytes, upright.0 * 4, upright);
        self.display.present(copy, upright.0, upright.1, self.turns, |_, _, _, _| {});
        Ok(())
    }

    fn show_other(&mut self, n: usize, buf: Option<Drawn>, texture: Option<&Texture>) -> Result<(), String> {
        let pointer = self.shows_cursor().then(|| (self.input.pos, self.look(), self.opacity));
        let other = &mut self.several.others[n];
        let Some(view) = other.turn.view else {
            return Ok(());
        };
        let drawn = pointer.filter(|_| !other.pointer.own);
        let on_it = |bytes: &mut [u8], pitch: usize, w: usize, h: usize| {
            draw_pointer(drawn, view, bytes, pitch, (w, h));
        };
        if let Some((gpu, texture)) = self.gpu.as_mut().zip(texture) {
            if let Some(sheet) = other.sheet.as_mut() {
                return gpu.present_other(sheet, &mut other.display, texture, view);
            }
            let size = gpu.read_part(texture, view, other.display.size(), &mut other.copied)?;
            other.display.present_part(&other.copied, size, View::whole(size), on_it);
        } else if let Some((buf, size)) = buf {
            other.display.present_part(buf, size, view, on_it);
        }
        Ok(())
    }
}

/// `look` as large as it is on a display that shows `view` at `fit`.
fn scaled(look: cursor::Look, view: View, fit: View) -> cursor::Look {
    cursor::Look { scale: look.scale * fit.w as f64 / view.w.max(1) as f64, ..look }
}

/// Draw the pointer into the frame of a panel `panel` big that shows `view`,
/// where it is there.
fn draw_pointer(
    drawn: Option<((f64, f64), cursor::Look, f32)>,
    view: View,
    bytes: &mut [u8],
    pitch: usize,
    panel: (usize, usize),
) {
    let Some((at, look, opacity)) = drawn else {
        return;
    };
    let fit = spread::fit(view, panel);
    if let Some((x, y)) = spread::on_panel(at, view, fit) {
        let picture = cursor::Picture::of(scaled(look, view, fit));
        picture.draw_at(bytes, pitch, panel.0, panel.1, x as i32, y as i32, opacity);
    }
}

impl Pointer {
    /// Have `display`'s controller show it at `at`, or not at all.
    fn show(&mut self, display: &mut Display, at: Option<(i32, i32)>, look: cursor::Look, opacity: u8) {
        let Some((x, y)) = at else {
            // Nothing given yet is also something to take off: the pointer
            // of before.
            if self.shown.take().is_some() || self.look.is_none() {
                display.hide_cursor();
                self.look = Some((look, 0));
                self.picture = None;
            }
            return;
        };
        if self.look != Some((look, opacity)) || self.shown.is_none() || self.picture.is_none() {
            let picture = cursor::Picture::of(look);
            let mut image = picture.argb(CURSOR_SIZE);
            fade::faded(&mut image, f32::from(opacity) / 255.0);
            self.own = display.set_cursor_image(&image);
            self.look = Some((look, opacity));
            self.picture = Some(picture);
            self.shown = None;
        }
        if let Some(picture) = self.picture.as_ref().filter(|_| self.shown != Some((x, y))) {
            display.move_cursor(x - picture.hotspot.0, y - picture.hotspot.1);
            self.shown = Some((x, y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::edid;
    use super::super::edid::tests::made;
    use super::*;

    fn plugged(card: u32, connector: &str, serial: u32) -> Plugged {
        let edid = (serial > 0).then(|| edid::parse(&made("DEL", 0xa0b1, serial, "DELL U2415", "")).unwrap());
        Plugged { card, connector: connector.into(), edid }
    }

    #[test]
    fn two_displays_that_say_the_same_have_their_sockets_told_apart() {
        let all = [plugged(1, "DP-1", 7), plugged(1, "DP-2", 7), plugged(1, "HDMI-A-1", 8), plugged(1, "VGA-1", 0)];
        let ids = ids(&all);
        assert_eq!(ids[0], format!("{}@DP-1", all[0].key()));
        assert_eq!(ids[1], format!("{}@DP-2", all[1].key()));
        assert_eq!(ids[2], all[2].key());
        assert_eq!(ids[3], "VGA-1");
    }

    #[test]
    fn a_laptops_panel_said_by_both_its_chips_is_one() {
        let seen =
            [plugged(0, "Unknown-1", 0), plugged(1, "eDP-1", 7), plugged(2, "HDMI-A-1", 9), plugged(2, "eDP-2", 7)];
        let found: Vec<&str> = beside(&seen, 1, "eDP-1").iter().map(|p| p.connector.as_str()).collect();
        assert_eq!(found, ["HDMI-A-1"]);
        // The first pulled out: whatever else there is, is beside it.
        assert_eq!(beside(&[plugged(1, "DP-2", 8)], 1, "DP-1").len(), 1);
    }
}
