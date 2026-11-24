//! Speed and time-remaining estimates from `(time, bytes done)` samples.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Source of the current time, injected so that estimates can be tested without waiting.
pub trait Clock {
    fn now(&self) -> Instant;
}

/// The system's monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that only moves when told to.
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    elapsed: std::cell::Cell<Duration>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            elapsed: std::cell::Cell::new(Duration::ZERO),
        }
    }
}

impl ManualClock {
    pub fn advance(&self, by: Duration) {
        self.elapsed.set(self.elapsed.get() + by);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }
}

impl<C: Clock + ?Sized> Clock for &C {
    fn now(&self) -> Instant {
        (**self).now()
    }
}

/// Speed averaged over this much recent running time.
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(10);
/// Running time the samples must cover before any estimate is given.
pub const DEFAULT_MIN_SPAN: Duration = Duration::from_secs(1);

/// Estimates how fast an operation moves bytes and when it will finish.
///
/// The speed is the average over the most recent `window` of *running* time: time spent
/// paused is cut out, so a pause neither slows the speed down nor leaves a gap in it.
/// Without new samples the speed decays towards zero as the window slides past the last
/// progress, which is how a stall shows up.
#[derive(Debug)]
pub struct Estimator<C: Clock = SystemClock> {
    clock: C,
    window: Duration,
    min_span: Duration,
    start: Instant,
    /// Running time spent paused so far, not counting the current pause.
    paused_total: Duration,
    paused_since: Option<Instant>,
    /// `(running time, bytes done)`, oldest first, with strictly increasing times.
    samples: VecDeque<(Duration, u64)>,
    total: Option<u64>,
}

impl Default for Estimator<SystemClock> {
    fn default() -> Self {
        Self::new(SystemClock)
    }
}

impl<C: Clock> Estimator<C> {
    pub fn new(clock: C) -> Self {
        Self::with_window(clock, DEFAULT_WINDOW, DEFAULT_MIN_SPAN)
    }

    /// `window` is the running time the speed is averaged over. Nothing is estimated before
    /// the samples cover `min_span`, which is capped at `window`.
    pub fn with_window(clock: C, window: Duration, min_span: Duration) -> Self {
        let start = clock.now();
        Self {
            clock,
            window,
            min_span: min_span.min(window),
            start,
            paused_total: Duration::ZERO,
            paused_since: None,
            samples: VecDeque::new(),
            total: None,
        }
    }

    /// Total bytes the operation will process, if known.
    pub fn set_total(&mut self, total: Option<u64>) {
        self.total = total;
    }

    /// Running time at the clock's current time. It stands still while paused.
    fn running_time(&self) -> Duration {
        let now = self.paused_since.unwrap_or_else(|| self.clock.now());
        now.saturating_duration_since(self.start)
            .saturating_sub(self.paused_total)
    }

    /// Record that `bytes_done` bytes are done at the clock's current time.
    ///
    /// A value lower than the previous one means the work started over, so earlier samples
    /// are dropped.
    pub fn record(&mut self, bytes_done: u64) {
        let at = self.running_time();
        if self
            .samples
            .back()
            .is_some_and(|&(_, last)| bytes_done < last)
        {
            self.samples.clear();
        }
        match self.samples.back_mut() {
            // Several samples at one instant: keep the latest
            Some(last) if last.0 >= at => last.1 = bytes_done,
            _ => self.samples.push_back((at, bytes_done)),
        }
        // Forget samples that left the window, but never the last one: with nothing inside
        // the window it still tells how long the work has stood still.
        let window_start = at.saturating_sub(self.window);
        while self.samples.len() > 1 && self.samples[0].0 < window_start {
            self.samples.pop_front();
        }
    }

    /// Stop the clock of the running time. Does nothing when already paused.
    pub fn pause(&mut self) {
        if self.paused_since.is_none() {
            self.paused_since = Some(self.clock.now());
        }
    }

    /// Start the clock of the running time again. Does nothing when not paused.
    pub fn resume(&mut self) {
        if let Some(since) = self.paused_since.take() {
            self.paused_total += self.clock.now().saturating_duration_since(since);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }

    /// Bytes done at the latest sample.
    pub fn bytes_done(&self) -> Option<u64> {
        self.samples.back().map(|&(_, bytes)| bytes)
    }

    /// Recent speed in bytes per second.
    ///
    /// Empty until the samples cover the minimum span. While paused this is the speed
    /// from just before the pause.
    pub fn speed(&self) -> Option<f64> {
        let &(_, latest) = self.samples.back()?;
        let now = self.running_time();
        let window_start = now.saturating_sub(self.window);
        // The oldest sample inside the window; with none inside it, the work has stalled for
        // longer than the window and the latest sample says so.
        let &(base_at, base) = self
            .samples
            .iter()
            .find(|&&(at, _)| at >= window_start)
            .or(self.samples.back())?;
        let span = now.saturating_sub(base_at);
        if span < self.min_span || span.is_zero() {
            return None;
        }
        Some(latest.saturating_sub(base) as f64 / span.as_secs_f64())
    }

    /// Time left at the recent speed.
    ///
    /// Empty while paused, until there is enough data, when the total is unknown, and
    /// when the speed is zero.
    pub fn remaining(&self) -> Option<Duration> {
        if self.is_paused() {
            return None;
        }
        let total = self.total?;
        let done = self.bytes_done()?;
        if done >= total {
            return Some(Duration::ZERO);
        }
        let speed = self.speed()?;
        if speed <= 0.0 || !speed.is_finite() {
            return None;
        }
        Duration::try_from_secs_f64((total - done) as f64 / speed).ok()
    }
}
