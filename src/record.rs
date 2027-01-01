//! Recording the screen, for a display server (`Compositor.record`).
//!
//! The frames are only here: nothing else of the system sees the screen,
//! and an app is given no way to. So the display server names a program
//! that takes raw frames on its standard input (an encoder, `ffmpeg`), and
//! this hands it the frames that changed, no more often than asked for,
//! each the size the recording started with.
//!
//! The desktop comes first. Reading a frame back is the display server's
//! to do, and is done only when there is room for another; what is
//! slow (scaling, the pipe) is a thread's, and the encoder runs behind
//! everything else. There are three buffers, and a frame there is no buffer
//! for is left out: a slow machine records fewer frames, not a longer and
//! longer queue of them. The encoder tells the time by its clock, so
//! frames left out are not missing time.
//!
//! None of it exists while nothing is recorded: a frame presented then
//! costs a look at one flag.
//!
//! Only a program that is a display server may (`Compositor.start`), and
//! what it records is its own window: an app that started one of its own
//! records itself.

use std::cell::RefCell;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use saule_sdk::prelude::*;
use saule_sdk::saule_export;

use crate::state::{self, Engine};

/// How it stands, as `Compositor.recordingState` says it.
const NONE: u8 = 0;
const RECORDING: u8 = 1;
const FINISHING: u8 = 2;
const DONE: u8 = 3;
const FAILED: u8 = 4;

/// Buffers there are: the frame the encoder is taking, one waiting, and
/// the last one it took, which it is given again at the end.
const BUFFERS: usize = 3;

/// The mouse pointer, which is not in the frames.
#[derive(Clone, PartialEq)]
pub(crate) struct Pointer {
    /// Where its picture's top-left corner is on the screen.
    pub(crate) at: (i32, i32),
    /// ARGB, `wide` to a row, the colours multiplied by the alpha already.
    pub(crate) picture: Vec<u32>,
    pub(crate) wide: usize,
    pub(crate) opacity: f32,
}

struct Shot {
    pixels: Vec<u8>,
    size: (usize, usize),
}

/// What the thread says of itself.
#[derive(Default)]
struct Said {
    state: AtomicU8,
    frames: AtomicI64,
}

struct Recording {
    /// None once it is stopped: the thread then finishes.
    shots: Option<Sender<Shot>>,
    empty: Receiver<Vec<u8>>,
    /// The part of the screen recorded now; nothing of it while it is empty.
    part: [usize; 4],
    every: Duration,
    last: Option<Instant>,
    /// Something is on the screen that is not in the recording yet.
    changed: bool,
    pointer: Option<Pointer>,
    said: Arc<Said>,
}

thread_local! {
    static RECORDING_NOW: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

/// A frame was presented: into the recording with it, if there is one.
pub(crate) fn presented(engine: &mut Engine, drawn: bool) {
    RECORDING_NOW.with(|now| {
        if let Some(recording) = now.borrow_mut().as_mut() {
            recording.changed |= drawn;
            recording.take(engine);
        }
    });
}

impl Recording {
    /// Take what is on the screen, if it is something new, it is time for
    /// another frame and there is a buffer for it.
    fn take(&mut self, engine: &mut Engine) {
        let Some(shots) = &self.shots else { return };
        let [x, y, w, h] = self.part;
        if w == 0 || h == 0 {
            return;
        }
        let now = Instant::now();
        if self.last.is_some_and(|last| now < last + self.every) {
            return;
        }
        let pointer = engine.backend.pointer_picture();
        if !self.changed && pointer == self.pointer {
            return;
        }
        let Ok(mut pixels) = self.empty.try_recv() else {
            self.changed = true;
            return;
        };
        if engine.r.screen_part((x, y), (w, h), &mut pixels) {
            if let Some(pointer) = &pointer {
                draw(pointer, &mut pixels, (x, y), (w, h));
            }
            let _ = shots.send(Shot { pixels, size: (w, h) });
        }
        self.pointer = pointer;
        self.changed = false;
        self.last = Some(now);
    }
}

/// Draw the pointer into the `w` × `h` part of the screen at `origin`.
fn draw(pointer: &Pointer, pixels: &mut [u8], origin: (usize, usize), (w, h): (usize, usize)) {
    for (i, argb) in pointer.picture.iter().enumerate() {
        let [b, g, r, a] = argb.to_le_bytes();
        let x = pointer.at.0 + (i % pointer.wide) as i32 - origin.0 as i32;
        let y = pointer.at.1 + (i / pointer.wide) as i32 - origin.1 as i32;
        if a == 0 || x < 0 || y < 0 || x as usize >= w || y as usize >= h {
            continue;
        }
        let at = (y as usize * w + x as usize) * 4;
        let left = 1.0 - f32::from(a) / 255.0 * pointer.opacity;
        for (under, over) in pixels[at..at + 3].iter_mut().zip([b, g, r]) {
            *under = (f32::from(*under) * left + f32::from(over) * pointer.opacity).round().min(255.0) as u8;
        }
    }
}

/// `from`, a frame of `size`, as large as fits in the middle of `into`, one
/// of `room`, on black: a window made larger, a tablet turned on its side.
fn fit(from: &[u8], size: (usize, usize), into: &mut [u8], room: (usize, usize)) {
    into.fill(0);
    let scale = (room.0 as f64 / size.0 as f64).min(room.1 as f64 / size.1 as f64);
    let w = ((size.0 as f64 * scale).round() as usize).clamp(1, room.0);
    let h = ((size.1 as f64 * scale).round() as usize).clamp(1, room.1);
    let (left, top) = ((room.0 - w) / 2, (room.1 - h) / 2);
    // Where each pixel is taken from: the two beside it, and how far it is
    // to the second in 256ths.
    let taken = |at: usize, of: usize, count: usize| {
        let place = ((at as f64 + 0.5) * count as f64 / of as f64 - 0.5).max(0.0);
        let first = (place as usize).min(count - 1);
        (first, (first + 1).min(count - 1), ((place - first as f64) * 256.0) as u32)
    };
    let across: Vec<_> = (0..w).map(|x| taken(x, w, size.0)).collect();
    for y in 0..h {
        let (y0, y1, down) = taken(y, h, size.1);
        let above = &from[y0 * size.0 * 4..][..size.0 * 4];
        let below = &from[y1 * size.0 * 4..][..size.0 * 4];
        let row = &mut into[((top + y) * room.0 + left) * 4..][..w * 4];
        for (pixel, &(x0, x1, right)) in row.chunks_exact_mut(4).zip(&across) {
            for (c, value) in pixel.iter_mut().enumerate().take(3) {
                let mix = |line: &[u8]| {
                    u32::from(line[x0 * 4 + c]) * (256 - right) + u32::from(line[x1 * 4 + c]) * right
                };
                *value = ((mix(above) * (256 - down) + mix(below) * down) >> 16) as u8;
            }
        }
    }
}

/// The thread: each frame to the encoder, its buffer back, and at the end
/// the last frame once more, which is what says how long it was shown.
fn feed(
    mut encoder: Child,
    shots: Receiver<Shot>,
    back: Sender<Vec<u8>>,
    room: (usize, usize),
    said: Arc<Said>,
) {
    let mut fitted: Vec<u8> = Vec::new();
    let mut last: Option<Shot> = None;
    let mut well = true;
    if let Some(mut pipe) = encoder.stdin.take() {
        let mut write = |shot: &Shot, fitted: &mut Vec<u8>| {
            if shot.size == room {
                return pipe.write_all(&shot.pixels).is_ok();
            }
            fitted.resize(room.0 * room.1 * 4, 0);
            fit(&shot.pixels, shot.size, fitted, room);
            pipe.write_all(fitted).is_ok()
        };
        while let Ok(shot) = shots.recv() {
            well = write(&shot, &mut fitted);
            if !well {
                break;
            }
            said.frames.fetch_add(1, Ordering::Relaxed);
            // The one before goes back only now, so that the last one is
            // still here when the recording stops.
            if let Some(before) = last.replace(shot) {
                let _ = back.send(before.pixels);
            }
        }
        if let (true, Some(shot)) = (well, &last) {
            well = write(shot, &mut fitted);
        }
    }
    said.state.store(if well { FINISHING } else { FAILED }, Ordering::Release);
    // Its input is closed, which is how it is told to finish.
    let ended = encoder.wait().is_ok_and(|status| status.success());
    said.state.store(if well && ended { DONE } else { FAILED }, Ordering::Release);
}

/// Whether this program is a display server.
fn serves() -> bool {
    #[cfg(unix)]
    return !crate::compositor::wait_fds().is_empty();
    #[cfg(not(unix))]
    return false;
}

fn part_of(x: i64, y: i64, w: i64, h: i64) -> [usize; 4] {
    [x, y, w, h].map(|n| usize::try_from(n).unwrap_or(0))
}

/// `Compositor.record(program, arguments, x, y, width, height, fps)` —
/// start recording the part of the screen at (`x`, `y`), in its own
/// pixels, into `program`: each frame that differs from the last comes on
/// its standard input as it is shown, `width` × `height` pixels of four
/// bytes (blue, green, red, unused), `fps` a second at the most. They
/// carry no times: a frame is of when it arrives. While nothing new is
/// shown nothing comes, so an encoder that is to take in sound as well is
/// one of its own. The program is to finish when its input ends
/// ([`Compositor.stopRecording`]).
///
/// For a display server, after `Compositor.start`. An error where the
/// program cannot be started, or a recording is under way.
#[saule_export(class = "Compositor", name = "record")]
#[allow(clippy::too_many_arguments)]
fn compositor_record(
    program: String,
    arguments: STable<SString>,
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    fps: i64,
) -> Result<(), String> {
    if !serves() {
        return Err("Compositor.record: only a display server records its screen".into());
    }
    if RECORDING_NOW.with(|now| now.borrow().as_ref().is_some_and(Recording::going)) {
        return Err("Compositor.record: a recording is under way".into());
    }
    let part = part_of(x, y, width, height);
    if part[2] == 0 || part[3] == 0 || fps <= 0 {
        return Err("Compositor.record: the part and the rate must be more than nothing".into());
    }
    let mut command = Command::new(&program);
    for value in arguments.to_vec()? {
        command.arg(value.as_str().ok_or("Compositor.record: `arguments` must hold strings")?);
    }
    command.stdin(Stdio::piped()).stdout(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // Behind the desktop it records and the apps in it.
        // SAFETY: a system call that allocates nothing, in the child.
        unsafe {
            command.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
                Ok(())
            });
        }
    }
    let encoder = command.spawn().map_err(|e| format!("Compositor.record: cannot start {program:?}: {e}"))?;

    let (shots, taken) = channel();
    let (back, empty) = channel();
    for _ in 0..BUFFERS {
        let _ = back.send(Vec::new());
    }
    let said = Arc::new(Said::default());
    said.state.store(RECORDING, Ordering::Release);
    let (room, says) = ((part[2], part[3]), Arc::clone(&said));
    std::thread::Builder::new()
        .name("recording".into())
        .spawn(move || feed(encoder, taken, back, room, says))
        .map_err(|e| format!("Compositor.record: {e}"))?;
    RECORDING_NOW.with(|now| {
        *now.borrow_mut() = Some(Recording {
            shots: Some(shots),
            empty,
            part,
            // A little under, so that a screen's own rate is not halved by
            // a frame that came a moment early.
            every: Duration::from_secs_f64(0.9 / fps as f64),
            last: None,
            changed: true,
            pointer: None,
            said,
        });
    });
    Ok(())
}

impl Recording {
    fn going(&self) -> bool {
        matches!(self.said.state.load(Ordering::Acquire), RECORDING | FINISHING)
    }
}

/// `Compositor.recordPart(x, y, width, height)` — the part of the screen
/// recorded from now on: a window's, as it is moved. One of another size
/// is fitted into the recording's; an empty one records nothing until the
/// next. To be called every frame round of the program's loop, also when
/// it drew nothing: the pointer moving is recorded by it.
#[saule_export(class = "Compositor", name = "recordPart")]
fn compositor_record_part(x: i64, y: i64, width: i64, height: i64) -> Result<(), String> {
    state::with(|engine| {
        RECORDING_NOW.with(|now| {
            if let Some(recording) = now.borrow_mut().as_mut() {
                let part = part_of(x, y, width, height);
                recording.changed |= part != recording.part;
                recording.part = part;
                recording.take(engine);
            }
        });
    })
}

/// `Compositor.stopRecording()` — no more frames. The program finishes by
/// itself, which `Compositor.recordingState` tells.
#[saule_export(class = "Compositor", name = "stopRecording")]
fn compositor_stop_recording() {
    RECORDING_NOW.with(|now| {
        if let Some(recording) = now.borrow_mut().as_mut() {
            recording.shots = None;
        }
    });
}

/// `Compositor.recordingState()` — `"recording"`, `"finishing"` (stopped,
/// the program not done yet), `"done"`, `"failed"` (the program ended by
/// itself or with an error), or `""` where nothing was recorded.
#[saule_export(class = "Compositor", name = "recordingState")]
fn compositor_recording_state() -> String {
    RECORDING_NOW.with(|now| {
        let now = now.borrow();
        let state = now.as_ref().map_or(NONE, |r| {
            match r.said.state.load(Ordering::Acquire) {
                RECORDING if r.shots.is_none() => FINISHING,
                state => state,
            }
        });
        match state {
            RECORDING => "recording",
            FINISHING => "finishing",
            DONE => "done",
            FAILED => "failed",
            _ => "",
        }
        .to_string()
    })
}

/// `Compositor.recordedFrames()` — how many frames the program has taken.
#[saule_export(class = "Compositor", name = "recordedFrames")]
fn compositor_recorded_frames() -> i64 {
    RECORDING_NOW.with(|now| now.borrow().as_ref().map_or(0, |r| r.said.frames.load(Ordering::Relaxed)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::raster::Surface;

    /// `feed` with `program` for an encoder: what sends it frames, what
    /// gives the buffers back, and what it says.
    fn feeding(program: &str, room: (usize, usize)) -> (Sender<Shot>, Receiver<Vec<u8>>, Arc<Said>, std::thread::JoinHandle<()>) {
        let encoder = Command::new("sh").args(["-c", program]).stdin(Stdio::piped()).spawn().expect("sh runs");
        let (shots, taken) = channel();
        let (back, empty) = channel();
        let said = Arc::new(Said::default());
        said.state.store(RECORDING, Ordering::Release);
        let says = Arc::clone(&said);
        let thread = std::thread::spawn(move || feed(encoder, taken, back, room, says));
        (shots, empty, said, thread)
    }

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("shine-record-{}-{name}", std::process::id()))
    }

    #[test]
    fn frames_arrive_whole_and_the_last_one_twice() {
        let path = file("frames");
        let (shots, _empty, said, thread) = feeding(&format!("cat > '{}'", path.display()), (2, 1));
        for value in [1u8, 2] {
            shots.send(Shot { pixels: vec![value; 8], size: (2, 1) }).expect("the thread listens");
        }
        drop(shots);
        thread.join().expect("the thread ends");
        assert_eq!(std::fs::read(&path).expect("written"), [[1u8; 8], [2; 8], [2; 8]].concat());
        assert_eq!(said.state.load(Ordering::Acquire), DONE);
        assert_eq!(said.frames.load(Ordering::Relaxed), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_encoder_that_ends_by_itself_has_failed() {
        let (shots, _empty, said, thread) = feeding("exit 1", (512, 512));
        // More than a pipe holds, so that the write finds nobody there.
        let _ = shots.send(Shot { pixels: vec![0; 512 * 512 * 4], size: (512, 512) });
        thread.join().expect("the thread ends");
        assert_eq!(said.state.load(Ordering::Acquire), FAILED);
    }

    #[test]
    fn an_encoder_that_is_slow_is_given_no_more_than_there_are_buffers() {
        let (shots, empty, _said, thread) = feeding("sleep 1; cat > /dev/null", (512, 512));
        for _ in 0..BUFFERS {
            let _ = shots.send(Shot { pixels: vec![0; 512 * 512 * 4], size: (512, 512) });
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(empty.try_recv().is_err(), "a buffer came back from an encoder that took nothing");
        drop(shots);
        thread.join().expect("the thread ends");
        assert_eq!(empty.try_iter().count(), BUFFERS - 1);
    }

    #[test]
    fn a_part_of_another_size_is_fitted_on_black() {
        // Two pixels beside each other into a square: a band across it.
        let from = [[200u8, 200, 200, 0], [200, 200, 200, 0]].concat();
        let mut into = vec![9u8; 4 * 4 * 4];
        fit(&from, (2, 1), &mut into, (4, 4));
        let lit: Vec<bool> = into.chunks_exact(16).map(|row| row.chunks_exact(4).all(|p| p[..3] == [200; 3])).collect();
        assert_eq!(lit, [false, true, true, false]);
        assert!(into[..16].iter().all(|b| *b == 0));
    }

    #[test]
    fn a_part_of_the_screen_is_read_and_the_pointer_drawn_over_it() {
        let mut r = crate::render::Renderer::headless(4, 3);
        r.screen = Surface { buf: (0..12).map(|n| 0xFF00_0000 | n).collect(), w: 4, h: 3 };
        let mut out = Vec::new();
        assert!(r.screen_part((1, 1), (2, 2), &mut out));
        assert_eq!(out.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>(), [5, 6, 9, 10]);
        assert!(!r.screen_part((3, 0), (2, 1), &mut out), "past the screen's edge");

        assert!(r.screen_part((1, 1), (2, 2), &mut out));
        let pointer = Pointer { at: (2, 0), picture: vec![0xFFFF_FFFF; 4], wide: 2, opacity: 1.0 };
        draw(&pointer, &mut out, (1, 1), (2, 2));
        assert_eq!(out.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>(), [5, 255, 9, 10]);
    }

    #[test]
    fn a_program_that_is_no_display_server_records_nothing() {
        assert!(!serves());
    }
}
