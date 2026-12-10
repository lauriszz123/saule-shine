//! A touchscreen's fingers, each by itself (`ABS_MT_SLOT`,
//! `ABS_MT_TRACKING_ID`, `ABS_MT_POSITION_*`), made into what a program
//! is told: one pointer pressed by one finger, and two fingers drawn
//! apart or together, a zoom.
//!
//! The kernel's own pointer for a screen (`ABS_X`, `BTN_TOUCH`) follows
//! the oldest finger and stays down while any is: typing fast, the next
//! key's finger lands before the last one's lifts, and that key is never
//! pressed (the pointer slides from the one key to the other instead). So
//! the fingers are followed here:
//!
//! - One finger presses where it lands, moves the pointer, and lets go
//!   where it lifts.
//! - Another landing while one presses lets go of the first (its tap is
//!   done) and the two are a pair. Two landing in the same report (a
//!   pinch's fingers usually do) are a pair at once, and press nothing. Drawn apart or together, the pair is a
//!   zoom, and presses nothing. Otherwise, when one of them lifts, the one
//!   left presses where it is (the next key); when both lift together the
//!   second was a tap of its own.
//!
//! A press after a let-go waits for a look of its own (`due`), so that
//! the let-go is seen where it happened, not where the next press is.

/// Slots the kernel may number; fingers past these are not followed.
const SLOTS: usize = 10;

/// How far the pair's distance must change, as a share of where it
/// began, before it is a zoom and not two taps.
const ZOOM_START: f64 = 0.08;

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Idle,
    /// One finger presses.
    Lead(usize),
    /// Two fingers: `base` their distance when the second landed, `last`
    /// at the last report, `zooming` once it has changed enough.
    Pair {
        a: usize,
        b: usize,
        base: f64,
        last: f64,
        zooming: bool,
    },
    /// A finger to press with on the next look (`held`: still down; not,
    /// a tap there).
    Waiting { slot: usize, held: bool },
    /// A zoom is over: nothing more until every finger has lifted.
    Rest,
}

/// What one report of the screen comes to.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Report {
    /// The press lets go, where the pointer is now.
    pub release: bool,
    /// The pointer goes here (in the screen's own units), before a press.
    pub to: Option<(i32, i32)>,
    /// The button goes down, at `to`.
    pub press: bool,
    /// The pair drawn apart (above 1) or together, by this much since the
    /// report before, about this point.
    pub zoom: Option<(f64, (i32, i32))>,
}

/// A press waited for: where, and whether the finger is still down (if
/// not, it was a tap: let go again a moment later).
#[derive(Debug, PartialEq)]
pub(super) struct Due {
    pub at: (i32, i32),
    pub held: bool,
}

#[derive(Debug)]
pub(super) struct Fingers {
    slot: usize,
    ids: [i32; SLOTS],
    at: [(i32, i32); SLOTS],
    /// Which slots got a finger, and lost one, since the last report.
    landed: [bool; SLOTS],
    lifted: [bool; SLOTS],
    state: State,
}

impl Fingers {
    pub(super) fn new() -> Fingers {
        Fingers {
            slot: 0,
            ids: [-1; SLOTS],
            at: [(0, 0); SLOTS],
            landed: [false; SLOTS],
            lifted: [false; SLOTS],
            state: State::Idle,
        }
    }

    /// One of the screen's `ABS_MT_*` values: `code` as the kernel numbers
    /// it.
    pub(super) fn axis(&mut self, code: u16, value: i32) {
        match code {
            ABS_MT_SLOT => self.slot = value.max(0) as usize,
            _ if self.slot >= SLOTS => {}
            ABS_MT_TRACKING_ID => {
                let s = self.slot;
                if value >= 0 && self.ids[s] < 0 {
                    self.landed[s] = true;
                } else if value < 0 && self.ids[s] >= 0 {
                    self.lifted[s] = true;
                }
                self.ids[s] = value;
            }
            ABS_MT_POSITION_X => self.at[self.slot].0 = value,
            ABS_MT_POSITION_Y => self.at[self.slot].1 = value,
            _ => {}
        }
    }

    /// The touch as a whole begun (`BTN_TOUCH`): with no finger said to
    /// be down, the one whose slot was last named is (a virtual machine's
    /// screen names a finger anew by the number it had, which the kernel
    /// does not pass on).
    pub(super) fn touched(&mut self) {
        if (0..SLOTS).any(|s| self.ids[s] >= 0) || self.slot >= SLOTS {
            return;
        }
        self.ids[self.slot] = 0;
        self.landed[self.slot] = true;
    }

    /// Every finger lifted: the touch as a whole is over (`BTN_TOUCH`).
    pub(super) fn all_up(&mut self) {
        for s in 0..SLOTS {
            if self.ids[s] >= 0 {
                self.ids[s] = -1;
                self.lifted[s] = true;
            }
        }
    }

    /// The fingers down now: the number each has, and where it is (in the
    /// screen's own units).
    pub(super) fn held(&self) -> Vec<(i32, (i32, i32))> {
        (0..SLOTS).filter(|&s| self.down(s)).map(|s| (self.ids[s], self.at[s])).collect()
    }

    fn down(&self, slot: usize) -> bool {
        self.ids[slot] >= 0
    }

    fn distance(&self, a: usize, b: usize) -> f64 {
        let (ax, ay) = self.at[a];
        let (bx, by) = self.at[b];
        ((ax - bx) as f64).hypot((ay - by) as f64).max(1.0)
    }

    fn middle(&self, a: usize, b: usize) -> (i32, i32) {
        ((self.at[a].0 + self.at[b].0) / 2, (self.at[a].1 + self.at[b].1) / 2)
    }

    /// The end of a report (`SYN_REPORT`): what it comes to.
    pub(super) fn report(&mut self) -> Report {
        let landed = std::mem::replace(&mut self.landed, [false; SLOTS]);
        let lifted = std::mem::replace(&mut self.lifted, [false; SLOTS]);
        // A finger that landed and lifted within one report touched.
        let new = (0..SLOTS).find(|&s| landed[s] && self.down(s));
        let second = new.and_then(|first| (first + 1..SLOTS).find(|&s| landed[s] && self.down(s)));
        let quick = (0..SLOTS).find(|&s| landed[s] && lifted[s] && !self.down(s));
        let mut out = Report::default();
        self.state = match self.state {
            State::Idle => match (new, quick) {
                (Some(a), _) if second.is_some() => {
                    let b = second.unwrap_or(a);
                    let base = self.distance(a, b);
                    State::Pair { a, b, base, last: base, zooming: false }
                }
                (Some(s), _) => {
                    out.to = Some(self.at[s]);
                    out.press = true;
                    State::Lead(s)
                }
                (None, Some(s)) => State::Waiting { slot: s, held: false },
                (None, None) => State::Idle,
            },
            State::Lead(lead) => {
                // Any other finger down: one that landed with the lead's
                // report and was not seen until now is the pair's too.
                let other = new
                    .filter(|&s| s != lead)
                    .or_else(|| (0..SLOTS).find(|&s| s != lead && self.down(s)));
                if !self.down(lead) {
                    out.release = true;
                    match other {
                        // Landed as the first lifted: the next press.
                        Some(s) => State::Waiting { slot: s, held: true },
                        None => State::Idle,
                    }
                } else if let Some(s) = other {
                    out.release = true;
                    let base = self.distance(lead, s);
                    State::Pair { a: lead, b: s, base, last: base, zooming: false }
                } else {
                    out.to = Some(self.at[lead]);
                    State::Lead(lead)
                }
            }
            State::Pair { a, b, base, last, zooming } => match (self.down(a), self.down(b)) {
                (true, true) => {
                    let now = self.distance(a, b);
                    let started = !zooming && (now / base - 1.0).abs() > ZOOM_START;
                    if zooming || started {
                        // Its first step from where the pair began: the
                        // way to `ZOOM_START` is part of the zoom.
                        let from = if started { base } else { last };
                        out.zoom = Some((now / from, self.middle(a, b)));
                    }
                    let zooming = zooming || started;
                    State::Pair { a, b, base, last: now, zooming }
                }
                _ if zooming => State::Rest,
                (true, false) => State::Waiting { slot: a, held: true },
                (false, true) => State::Waiting { slot: b, held: true },
                // Both lifted: the second was a tap.
                (false, false) => State::Waiting { slot: b, held: false },
            },
            State::Waiting { slot, held } => {
                if held && !self.down(slot) {
                    State::Waiting { slot, held: false }
                } else {
                    State::Waiting { slot, held }
                }
            }
            State::Rest => {
                if (0..SLOTS).any(|s| self.down(s)) {
                    State::Rest
                } else {
                    State::Idle
                }
            }
        };
        out
    }

    /// A press waited for, now that a let-go has been seen: where, and
    /// whether its finger is still down.
    pub(super) fn due(&mut self) -> Option<Due> {
        let State::Waiting { slot, held } = self.state else {
            return None;
        };
        let held = held && self.down(slot);
        self.state = if held { State::Lead(slot) } else { State::Idle };
        Some(Due { at: self.at[slot], held })
    }
}

pub(super) const ABS_MT_SLOT: u16 = 0x2f;
pub(super) const ABS_MT_POSITION_X: u16 = 0x35;
pub(super) const ABS_MT_POSITION_Y: u16 = 0x36;
pub(super) const ABS_MT_TRACKING_ID: u16 = 0x39;

#[cfg(test)]
mod tests {
    use super::*;

    fn land(f: &mut Fingers, slot: i32, id: i32, x: i32, y: i32) {
        f.axis(ABS_MT_SLOT, slot);
        f.axis(ABS_MT_TRACKING_ID, id);
        f.axis(ABS_MT_POSITION_X, x);
        f.axis(ABS_MT_POSITION_Y, y);
    }

    fn lift(f: &mut Fingers, slot: i32) {
        f.axis(ABS_MT_SLOT, slot);
        f.axis(ABS_MT_TRACKING_ID, -1);
    }

    #[test]
    fn one_finger_presses_moves_and_lets_go() {
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 100, 200);
        assert_eq!(f.report(), Report { to: Some((100, 200)), press: true, ..Report::default() });
        f.axis(ABS_MT_POSITION_X, 110);
        assert_eq!(f.report(), Report { to: Some((110, 200)), ..Report::default() });
        lift(&mut f, 0);
        assert_eq!(f.report(), Report { release: true, ..Report::default() });
        assert_eq!(f.due(), None);
    }

    #[test]
    fn typing_fast_presses_every_key() {
        let mut f = Fingers::new();
        // H pressed; I lands before H lifts.
        land(&mut f, 0, 1, 100, 500);
        assert!(f.report().press);
        land(&mut f, 1, 2, 300, 500);
        assert_eq!(f.report(), Report { release: true, ..Report::default() });
        // H lifts: I presses, on a look of its own.
        lift(&mut f, 0);
        assert_eq!(f.report(), Report::default());
        assert_eq!(f.due(), Some(Due { at: (300, 500), held: true }));
        lift(&mut f, 1);
        assert_eq!(f.report(), Report { release: true, ..Report::default() });
    }

    #[test]
    fn the_second_lifting_first_was_a_tap() {
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 100, 500);
        f.report();
        land(&mut f, 1, 2, 300, 500);
        f.report();
        lift(&mut f, 0);
        lift(&mut f, 1);
        f.report();
        assert_eq!(f.due(), Some(Due { at: (300, 500), held: false }));
    }

    #[test]
    fn two_fingers_drawn_apart_zoom_and_press_nothing() {
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 400, 600);
        f.report();
        land(&mut f, 1, 2, 500, 600);
        f.report();
        // Apart by a few: not yet a zoom.
        f.axis(ABS_MT_SLOT, 1);
        f.axis(ABS_MT_POSITION_X, 504);
        assert_eq!(f.report().zoom, None);
        // Apart by half again: a zoom, about the middle.
        f.axis(ABS_MT_POSITION_X, 550);
        let (by, about) = f.report().zoom.expect("a zoom");
        assert!((by - 150.0 / 100.0).abs() < 1e-9);
        assert_eq!(about, (475, 600));
        // Lifted: nothing pressed, and nothing until both are up.
        lift(&mut f, 1);
        assert_eq!(f.report(), Report::default());
        assert_eq!(f.due(), None);
        f.axis(ABS_MT_SLOT, 0);
        f.axis(ABS_MT_POSITION_X, 300);
        assert_eq!(f.report(), Report::default());
        lift(&mut f, 0);
        f.report();
        land(&mut f, 0, 3, 10, 10);
        assert!(f.report().press);
    }

    #[test]
    fn two_fingers_landing_together_zoom() {
        let mut f = Fingers::new();
        // Both in one report: a pair at once, nothing pressed.
        land(&mut f, 0, 1, 400, 600);
        land(&mut f, 1, 2, 500, 600);
        assert_eq!(f.report(), Report::default());
        f.axis(ABS_MT_SLOT, 1);
        f.axis(ABS_MT_POSITION_X, 600);
        let (by, about) = f.report().zoom.expect("a zoom");
        assert!((by - 2.0).abs() < 1e-9);
        assert_eq!(about, (500, 600));
        f.axis(ABS_MT_POSITION_X, 500);
        let (by, _) = f.report().zoom.expect("a zoom");
        assert!((by - 0.5).abs() < 1e-9);
        lift(&mut f, 0);
        lift(&mut f, 1);
        assert_eq!(f.report(), Report::default());
        assert_eq!(f.due(), None);
    }

    #[test]
    fn the_touch_over_lifts_every_finger() {
        // A virtual machine's screen: a finger's lifting is not said, only
        // the touch's end.
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 70, 80);
        assert!(f.report().press);
        f.all_up();
        assert_eq!(f.report(), Report { release: true, ..Report::default() });
    }

    #[test]
    fn a_finger_named_as_before_still_lands() {
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 70, 80);
        f.report();
        f.all_up();
        f.report();
        // Its number not said again: only where it is, and the touch.
        f.axis(ABS_MT_POSITION_X, 300);
        f.axis(ABS_MT_POSITION_Y, 400);
        f.touched();
        assert_eq!(f.report(), Report { to: Some((300, 400)), press: true, ..Report::default() });
    }

    #[test]
    fn a_touch_within_one_report_is_a_tap() {
        let mut f = Fingers::new();
        land(&mut f, 0, 1, 70, 80);
        lift(&mut f, 0);
        assert_eq!(f.report(), Report::default());
        assert_eq!(f.due(), Some(Due { at: (70, 80), held: false }));
    }
}
