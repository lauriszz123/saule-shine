//! `SoundQueue`: sound handed over a block at a time while it plays, for a
//! program that works its sound out as it goes. Love2D's `QueueableSource`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rodio::Sink;
use saule_sdk::prelude::*;

/// The most sound a queue holds, in seconds: past it, whoever fills it is
/// not looking how much there is.
const MOST: usize = 30;

/// How long a queue with nothing in it goes on in silence before it lets go
/// of the device, which the next block opens again.
const DRY: usize = 1;

/// How much is left of the last sample at each one after it, when a queue
/// runs dry: down to nothing in a few thousandths of a second, where
/// stopping at once would click.
const FADE: f32 = 0.98;

/// What the program and the device's own thread share.
struct Waiting {
    samples: VecDeque<f32>,
    /// Frames of silence played since there was nothing left.
    dry: usize,
    /// Times it ran dry with more to come.
    gaps: u64,
}

struct Shared {
    channels: u16,
    rate: u32,
    waiting: Mutex<Waiting>,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The queue as the device plays it.
struct Voice {
    shared: Arc<Shared>,
    /// The frame being played, and which of its channels is next.
    frame: [f32; 2],
    next: usize,
}

impl Voice {
    fn new(shared: &Arc<Shared>) -> Voice {
        Voice { shared: Arc::clone(shared), frame: [0.0; 2], next: 0 }
    }
}

impl Iterator for Voice {
    type Item = f32;

    /// A whole frame at a time, so that left stays left whenever the queue
    /// runs dry.
    fn next(&mut self) -> Option<f32> {
        if self.next == 0 {
            let channels = usize::from(self.shared.channels);
            let mut waiting = self.shared.waiting();
            if waiting.samples.len() >= channels {
                waiting.dry = 0;
                for slot in &mut self.frame[..channels] {
                    *slot = waiting.samples.pop_front().unwrap_or(0.0);
                }
            } else {
                if waiting.dry >= DRY * self.shared.rate as usize {
                    return None;
                }
                waiting.dry += 1;
                self.frame = self.frame.map(|s| s * FADE);
            }
        }
        let sample = self.frame[self.next];
        self.next = (self.next + 1) % usize::from(self.shared.channels);
        Some(sample * super::master())
    }
}

impl rodio::Source for Voice {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.shared.channels
    }

    fn sample_rate(&self) -> u32 {
        self.shared.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Sound handed over a block at a time while it plays: `queue.push(bytes)`
/// whenever `queue.getQueued()` runs low. With no audio device it takes
/// blocks and uses them up as fast, unheard.
#[saule_class]
pub struct SoundQueue {
    shared: Arc<Shared>,
    sink: Option<Arc<Sink>>,
    playing: bool,
    volume: f32,
    /// With no device: when its samples were last used up as if played.
    unheard: Option<Instant>,
}

/// Samples out of `bytes`.
fn samples_of(bytes: &[u8], format: &str) -> Result<Vec<f32>, String> {
    let whole = |each: usize| {
        if bytes.len().is_multiple_of(each) {
            Ok(())
        } else {
            Err(format!("SoundQueue.push: {} bytes are not {each} a sample", bytes.len()))
        }
    };
    match format {
        "s16" => {
            whole(2)?;
            Ok(bytes.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect())
        }
        "f32" => {
            whole(4)?;
            let sample = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            // Nothing louder than loud, and no number that is none.
            Ok(bytes.chunks_exact(4).map(|b| sample(b).clamp(-1.0, 1.0)).map(|v| if v.is_nan() { 0.0 } else { v }).collect())
        }
        _ => Err(format!("SoundQueue.push: the format is \"s16\" or \"f32\", not {format:?}")),
    }
}

impl SoundQueue {
    /// Hand `samples` over; whether there was room.
    fn take(&mut self, samples: Vec<f32>) -> Result<bool, String> {
        let channels = usize::from(self.shared.channels);
        if !samples.len().is_multiple_of(channels) {
            return Err(format!("SoundQueue.push: {} samples are not {channels} a frame", samples.len()));
        }
        self.pass_time();
        let mut waiting = self.shared.waiting();
        if waiting.samples.len() + samples.len() > MOST * self.shared.rate as usize * channels {
            return Ok(false);
        }
        if waiting.samples.is_empty() && waiting.dry > 0 && !samples.is_empty() {
            waiting.gaps += 1;
        }
        waiting.samples.extend(samples);
        drop(waiting);
        if self.playing {
            self.start();
        }
        Ok(true)
    }

    /// Have the device play it, if it is not already: a queue left dry has
    /// let go of it.
    fn start(&mut self) {
        if self.sink.as_ref().is_some_and(|s| !s.empty()) {
            return;
        }
        self.shared.waiting().dry = 0;
        let voice = Voice::new(&self.shared);
        self.sink = super::with_output(|out| {
            let sink = Arc::new(Sink::try_new(out?).ok()?);
            sink.set_volume(self.volume);
            sink.append(voice);
            super::remember(&sink);
            Some(sink)
        });
        if self.sink.is_none() && self.unheard.is_none() {
            self.unheard = Some(crate::headless::now());
        }
    }

    /// With no device, use up what one would have played by now.
    fn pass_time(&mut self) {
        let Some(since) = self.unheard.filter(|_| self.playing) else { return };
        let now = crate::headless::now();
        let frames = now.duration_since(since).as_secs_f64() * f64::from(self.shared.rate);
        let samples = frames as usize * usize::from(self.shared.channels);
        if samples == 0 {
            return;
        }
        let mut waiting = self.shared.waiting();
        let used = samples.min(waiting.samples.len());
        waiting.samples.drain(..used);
        if used < samples {
            waiting.dry = 1;
        }
        drop(waiting);
        self.unheard = Some(now);
    }
}

impl Drop for SoundQueue {
    fn drop(&mut self) {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
    }
}

#[saule_methods]
impl SoundQueue {
    /// `SoundQueue([rate, channels])`: `rate` samples a second (44100), one
    /// channel (mono) or two (stereo, left then right).
    pub fn new(rate: Option<i64>, channels: Option<i64>) -> Result<Self, String> {
        let rate = rate.unwrap_or(44_100);
        if !(1_000..=384_000).contains(&rate) {
            return Err("SoundQueue: the rate must be between 1000 and 384000".into());
        }
        let channels = channels.unwrap_or(1);
        if !(1..=2).contains(&channels) {
            return Err("SoundQueue: one channel or two".into());
        }
        let waiting = Mutex::new(Waiting { samples: VecDeque::new(), dry: 0, gaps: 0 });
        Ok(SoundQueue {
            shared: Arc::new(Shared { channels: channels as u16, rate: rate as u32, waiting }),
            sink: None,
            playing: false,
            volume: 1.0,
            unheard: None,
        })
    }

    /// `queue.push(bytes[, format])`: play this after all there is already.
    /// `format` is `"s16"` (the default), whole numbers of two bytes, or
    /// `"f32"`, numbers of four from -1 to 1, both the low byte first.
    /// `false`, and nothing taken, when half a minute is waiting.
    pub fn push(&mut self, bytes: SBytes, format: Option<String>) -> Result<bool, String> {
        let samples = samples_of(bytes.as_slice(), format.as_deref().unwrap_or("s16"))?;
        self.take(samples)
    }

    /// `queue.pushSamples(values)`: the same from a table of numbers from -1
    /// to 1.
    pub fn push_samples(&mut self, values: Vec<f64>) -> Result<bool, String> {
        self.take(values.into_iter().map(|v| if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) as f32 }).collect())
    }

    /// Start, or go on after `pause`. It plays on in silence when there is
    /// nothing left, until there is more.
    pub fn play(&mut self) {
        if !self.playing {
            self.playing = true;
            self.unheard = self.unheard.map(|_| crate::headless::now());
        }
        if let Some(s) = &self.sink {
            s.play();
        }
        if !self.shared.waiting().samples.is_empty() {
            self.start();
        }
    }

    /// Stop where it is; `play` goes on from there.
    pub fn pause(&mut self) {
        self.pass_time();
        self.playing = false;
        if let Some(s) = &self.sink {
            s.pause();
        }
    }

    /// Stop, and forget all that is waiting.
    pub fn stop(&mut self) {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        self.playing = false;
        self.unheard = None;
        let mut waiting = self.shared.waiting();
        waiting.samples.clear();
        waiting.dry = 0;
    }

    /// Whether it is between `play` and `pause` or `stop`, with sound
    /// waiting or without.
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// How much is waiting to be played, in seconds. The device takes a
    /// few hundredths of a second ahead.
    pub fn get_queued(&mut self) -> f64 {
        self.pass_time();
        let frames = self.shared.waiting().samples.len() / usize::from(self.shared.channels);
        frames as f64 / f64::from(self.shared.rate)
    }

    /// How many times it ran out before the next block came: a gap that was
    /// heard.
    pub fn get_gaps(&self) -> i64 {
        self.shared.waiting().gaps as i64
    }

    /// `0.0` is silent, `1.0` as handed over.
    pub fn set_volume(&mut self, volume: f64) {
        self.volume = volume.max(0.0) as f32;
        if let Some(s) = &self.sink {
            s.set_volume(self.volume);
        }
    }

    pub fn get_volume(&self) -> f64 {
        f64::from(self.volume)
    }

    pub fn get_sample_rate(&self) -> i64 {
        i64::from(self.shared.rate)
    }

    pub fn get_channel_count(&self) -> i64 {
        i64::from(self.shared.channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // What the device would be given is looked at here, and no device opened.

    #[test]
    fn blocks_are_played_one_after_another_each_channel_in_its_place() {
        let mut q = SoundQueue::new(Some(8000), Some(2)).unwrap();
        let block = |v: &[i16]| SBytes::new(v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
        assert!(q.push(block(&[16384, -16384]), None).unwrap());
        assert!(q.push(block(&[8192, -32768]), None).unwrap());
        assert_eq!(q.get_queued(), 2.0 / 8000.0);
        let mut voice = Voice::new(&q.shared);
        assert_eq!((&mut voice).take(4).collect::<Vec<_>>(), [0.5, -0.5, 0.25, -1.0]);
        assert_eq!(q.get_queued(), 0.0);
        assert!(q.push(block(&[1, 2, 3]), None).is_err(), "half a frame");
        assert!(q.push(SBytes::new(vec![0; 3]), None).is_err(), "half a sample");
        assert!(q.push(SBytes::new(vec![0; 4]), Some("mp3".into())).is_err());
    }

    #[test]
    fn a_dry_queue_fades_out_waits_and_goes_on() {
        let mut q = SoundQueue::new(Some(1000), None).unwrap();
        q.push_samples(vec![1.0]).unwrap();
        let mut voice = Voice::new(&q.shared);
        assert_eq!(voice.next(), Some(1.0));
        let after: Vec<f32> = (&mut voice).take(400).collect();
        assert!(after.windows(2).all(|w| w[1] <= w[0]) && after[0] > 0.9 && after[399] < 0.001, "no click");
        assert!(q.push_samples(vec![0.5, 0.25]).unwrap());
        assert_eq!(q.get_gaps(), 1);
        assert_eq!((voice.next(), voice.next()), (Some(0.5), Some(0.25)));
        // Dry for a whole second: the device is let go of.
        assert_eq!(voice.count(), 1000);
    }

    #[test]
    fn any_rate_and_numbers_of_four_bytes() {
        assert!(SoundQueue::new(Some(500), None).is_err());
        assert!(SoundQueue::new(None, Some(3)).is_err());
        let mut q = SoundQueue::new(Some(15_625), None).unwrap();
        let bytes: Vec<u8> = [0.5f32, 7.0, f32::NAN].iter().flat_map(|v| v.to_le_bytes()).collect();
        q.push(SBytes::new(bytes), Some("f32".into())).unwrap();
        let voice = Voice::new(&q.shared);
        assert_eq!(rodio::Source::sample_rate(&voice), 15_625);
        assert_eq!(voice.take(3).collect::<Vec<_>>(), [0.5, 1.0, 0.0]);
    }

    #[test]
    fn a_queue_no_one_plays_fills_up_and_says_so() {
        let mut q = SoundQueue::new(Some(1000), None).unwrap();
        assert!(q.push_samples(vec![0.0; 1000 * MOST]).unwrap());
        assert!(!q.push_samples(vec![0.0]).unwrap());
        q.stop();
        assert_eq!(q.get_queued(), 0.0);
    }

    #[test]
    fn with_no_device_time_uses_it_up() {
        let mut q = SoundQueue::new(Some(1000), None).unwrap();
        q.push_samples(vec![0.1; 5000]).unwrap();
        // As `play` leaves it where there is no device to open.
        q.playing = true;
        q.unheard = Some(crate::headless::now() - Duration::from_secs(2));
        let left = q.get_queued();
        assert!((2.9..=3.0).contains(&left), "{left}");
        q.pause();
        assert!((q.get_queued() - left).abs() < 0.05);
    }
}
