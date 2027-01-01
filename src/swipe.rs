//! What three fingers (or four) are doing on a touchpad: `Mouse.swipe` and
//! the rest, asked once a frame by whatever moves with them (a window
//! manager's desktops).
//!
//! The touchpad's reports come at a pace of their own, eighty to a hundred
//! and forty a second, which is not the screen's. A picture put where the
//! last report has the fingers goes on by one report's worth in one frame
//! and by two in the next: a shake that can be seen. So where the fingers
//! are is asked for the moment a report's worth ago ([`BEHIND`]), which
//! lies between two reports, and is worked out from those.
//!
//! The bare screen tells it (`state::console`); in a window on another
//! desktop, three fingers are that desktop's.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use saule_sdk::saule_export;

/// How long ago the moment is that the fingers' place is asked for, in
/// seconds.
const BEHIND: f64 = 0.0125;
/// After the last report, frames are asked for so long: until what is
/// shown is where the fingers are, and a little over.
const SETTLES: f64 = 0.04;
/// How far back the speed of the fingers is measured as they lift, seconds.
const SPEED_OVER: f64 = 0.1;

/// Where the fingers were, and when (seconds since 1970, as the kernel
/// times what they do).
type Place = (f64, f64, f64);

struct Swipe {
    /// Which swipe it is: one more for each.
    number: i64,
    down: bool,
    path: Vec<Place>,
    /// How fast it went as it was let go of.
    speed: (f64, f64),
}

static SWIPE: Mutex<Swipe> = Mutex::new(Swipe {
    number: 0,
    down: false,
    path: Vec::new(),
    speed: (0.0, 0.0),
});

fn swipe() -> std::sync::MutexGuard<'static, Swipe> {
    SWIPE.lock().unwrap_or_else(|e| e.into_inner())
}

impl Swipe {
    fn begin(&mut self, at: f64) {
        self.number += 1;
        self.down = true;
        self.path.clear();
        self.path.push((at, 0.0, 0.0));
        self.speed = (0.0, 0.0);
    }

    fn moved(&mut self, at: f64, (x, y): (f64, f64)) {
        if !self.down {
            return;
        }
        // One further back than the speed is measured over, for where the
        // fingers were as that time began.
        while self.path.len() > 2 && (at - self.path[1].0 > SPEED_OVER || self.path.len() > 64) {
            self.path.remove(0);
        }
        self.path.push((at, x, y));
    }

    /// The fingers lifted at `at`: their speed is what they did in the
    /// tenth of a second before, so fingers that had come to rest have none.
    fn end(&mut self, at: f64) {
        if !std::mem::take(&mut self.down) {
            return;
        }
        let since = at - SPEED_OVER;
        let (then, now) = (self.place(since), self.place(at));
        let took = (at - self.path.first().map_or(at, |p| p.0)).clamp(0.02, SPEED_OVER);
        self.speed = ((now.0 - then.0) / took, (now.1 - then.1) / took);
    }

    /// Where the fingers were at `at`, between the reports round it.
    fn place(&self, at: f64) -> (f64, f64) {
        let Some(&last) = self.path.last() else {
            return (0.0, 0.0);
        };
        let Some(next) = self.path.iter().position(|p| p.0 > at) else {
            return (last.1, last.2);
        };
        let to = self.path[next];
        if next == 0 {
            return (to.1, to.2);
        }
        let from = self.path[next - 1];
        let share = (at - from.0) / (to.0 - from.0);
        (from.1 + (to.1 - from.1) * share, from.2 + (to.2 - from.2) * share)
    }

    /// Where the fingers are to be shown at `now`; once lifted, where they
    /// were as they did.
    fn shown(&self, now: f64) -> (f64, f64) {
        self.place(if self.down { now - BEHIND } else { f64::MAX })
    }

    fn settling(&self, now: f64) -> bool {
        self.down && self.path.last().is_some_and(|p| (0.0..SETTLES).contains(&(now - p.0)))
    }
}

/// The kernel's clock, as it times what a device reports.
fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64())
}

/// Three fingers have set off, at `at` (seconds, the kernel's).
pub(crate) fn begin(at: f64) {
    swipe().begin(at);
}

/// They have come so far, in widths of the pad across and down.
pub(crate) fn moved(at: f64, to: (f64, f64)) {
    swipe().moved(at, to);
}

/// They have lifted, or do something else.
pub(crate) fn end(at: f64) {
    swipe().end(at);
}

/// The pad has gone while it was touched: nobody let go with any speed.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn lost() {
    swipe().down = false;
}

/// Whether what is shown of a swipe is still on its way to where the
/// fingers are, so that a frame is due though no report comes. False with
/// no fingers on the pad, and while they are held still.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn settling() -> bool {
    let swipe = swipe();
    swipe.down && swipe.settling(now())
}

/// A swipe's end for a made-up one, which says its speed itself.
pub(crate) fn end_with(speed: (f64, f64)) {
    let mut swipe = swipe();
    if std::mem::take(&mut swipe.down) {
        swipe.speed = speed;
    }
}

/// Whether fingers are swiping now.
pub(crate) fn down() -> bool {
    swipe().down
}

/// `Mouse.swipe()` — what three or four fingers swiping a touchpad have
/// done: which swipe it is (a number, one more for each; 0 before the
/// first) and how far they have gone since it began, to the right and
/// down, in widths of the pad. A swipe goes across or up and down, and
/// stays that way: the other is 0. It stays as it was after they lift.
#[saule_export(class = "Mouse", name = "swipe")]
fn mouse_swipe() -> (f64, f64, f64) {
    let swipe = swipe();
    if swipe.number == 0 {
        return (0.0, 0.0, 0.0);
    }
    let (x, y) = swipe.shown(now());
    (swipe.number as f64, x, y)
}

/// `Mouse.isSwiping()` — whether the fingers of the last swipe are still
/// on the pad.
#[saule_export(class = "Mouse", name = "isSwiping")]
fn mouse_is_swiping() -> bool {
    down()
}

/// `Mouse.swipeSpeed()` — how fast the last swipe went as it was let go
/// of, to the right and down, in widths of the pad a second: 0 where the
/// fingers had stopped, or are still on it.
#[saule_export(class = "Mouse", name = "swipeSpeed")]
fn mouse_swipe_speed() -> (f64, f64) {
    swipe().speed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Swipe {
        Swipe { number: 0, down: false, path: Vec::new(), speed: (0.0, 0.0) }
    }

    /// Fingers moving evenly, reported every `every` seconds, for `count`
    /// reports: `pace` widths of the pad a second.
    fn even(every: f64, count: u32, pace: f64) -> (Swipe, f64) {
        let mut swipe = fresh();
        swipe.begin(100.0);
        let mut at = 100.0;
        for n in 1..=count {
            at = 100.0 + f64::from(n) * every;
            swipe.moved(at, (f64::from(n) * every * pace, 0.0));
        }
        (swipe, at)
    }

    #[test]
    fn fingers_moving_evenly_move_what_follows_them_evenly_whatever_the_screens_pace() {
        // Reports 90 times a second, frames 60 times: by the last report a
        // frame goes on by one or by two of them.
        let mut swipe = fresh();
        swipe.begin(0.0);
        let (mut shown, mut last): (Vec<f64>, Vec<f64>) = (vec![], vec![]);
        let mut n = 0;
        for frame in 1..40 {
            let now = f64::from(frame) / 60.0;
            while f64::from(n + 1) / 90.0 <= now {
                n += 1;
                swipe.moved(f64::from(n) / 90.0, (f64::from(n) / 90.0, 0.0));
            }
            shown.push(swipe.shown(now).0);
            last.push(f64::from(n) / 90.0);
        }
        let steps = |places: &[f64]| {
            let steps: Vec<f64> = places.windows(2).skip(3).map(|w| w[1] - w[0]).collect();
            let least = steps.iter().copied().fold(f64::MAX, f64::min);
            let most = steps.iter().copied().fold(0.0, f64::max);
            most / least.max(1e-9)
        };
        assert!(steps(&shown) < 1.01, "{shown:?}");
        assert!(steps(&last) > 1.9, "the reports themselves are uneven");
    }

    #[test]
    fn fingers_held_still_are_shown_where_they_are_and_then_nothing_more_is_asked_for() {
        let (swipe, at) = even(0.0125, 10, 1.0);
        assert!(swipe.settling(at + 0.01));
        assert_eq!(swipe.shown(at + 0.03).0, swipe.path.last().unwrap().1);
        assert!(!swipe.settling(at + 0.05));
    }

    #[test]
    fn let_go_of_while_moving_it_has_that_speed_and_at_rest_none() {
        let (mut swipe, at) = even(0.0125, 20, 2.0);
        swipe.end(at + 0.008);
        assert!((swipe.speed.0 - 2.0).abs() < 0.25, "{:?}", swipe.speed);
        assert!(!swipe.down && !swipe.settling(at + 0.01));
        // Where it ended is where the fingers were, not a report before.
        assert_eq!(swipe.shown(at + 0.008).0, swipe.path.last().unwrap().1);

        let (mut swipe, at) = even(0.0125, 20, 2.0);
        swipe.end(at + 0.2);
        assert_eq!(swipe.speed, (0.0, 0.0));
    }

    #[test]
    fn a_flick_of_a_few_reports_has_its_speed() {
        let (mut swipe, at) = even(0.0125, 4, 3.0);
        swipe.end(at);
        assert!((swipe.speed.0 - 3.0).abs() < 0.2, "{:?}", swipe.speed);
    }

    #[test]
    fn each_swipe_has_a_number_of_its_own_and_begins_at_nothing() {
        let (mut swipe, at) = even(0.0125, 4, 3.0);
        swipe.end(at);
        // Told of a move after it ended, it stays ended.
        swipe.moved(at + 0.01, (9.0, 0.0));
        assert!(swipe.shown(at + 1.0).0 < 1.0);
        swipe.begin(at + 1.0);
        assert_eq!((swipe.number, swipe.speed), (2, (0.0, 0.0)));
        assert_eq!(swipe.shown(at + 1.1), (0.0, 0.0));
    }
}
