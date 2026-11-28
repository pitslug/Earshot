//! The last readings, in memory: written by [`start`] and the poller, read by
//! [`crate::PhoneThermal`] and [`crate::PhonePower`] without any call into Java.
//!
//! What holds: an answer is given only while the readings are started (a first poll done and
//! the poller running) and the last completed poll is at most [`STALE_AFTER`] old; otherwise
//! every reading is `None` (Unknown). A start whose poller could not be spawned resets the
//! cache to "not asked", so no first reading is ever left frozen.
//!
//! Times are readings of one monotonic clock as a [`Duration`] since an arbitrary origin
//! ([`now`] in production, any value in tests).

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::{PLUGGED_METHOD, POLL_INTERVAL, THERMAL_METHOD};

/// How old the last completed poll may be before the readings answer nothing (a judgement:
/// three poll intervals, so one slow or skipped poll is not enough).
pub const STALE_AFTER: Duration = Duration::from_secs(3 * POLL_INTERVAL.as_secs());

/// The stored form of "nothing could be asked": outside every `i32`, so every answer Kotlin
/// can give is kept exactly.
const NOT_ASKED: i64 = i64::MAX;

/// The stored form of "no poll completed" (a completed poll stores its time plus one).
const NO_POLL: u64 = 0;

fn encode(answer: Option<i32>) -> i64 {
    answer.map_or(NOT_ASKED, i64::from)
}

fn decode(stored: i64) -> Option<i32> {
    i32::try_from(stored).ok()
}

/// The process's monotonic clock as a [`Duration`] since its first reading.
pub(crate) fn now() -> Duration {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed()
}

/// The readings, when they were last polled and whether they were started.
pub(crate) struct Cache {
    starting: Mutex<()>,
    started: AtomicBool,
    thermal: AtomicI64,
    plugged: AtomicI64,
    polled_at: AtomicU64,
}

impl Cache {
    pub(crate) const fn new() -> Self {
        Self {
            starting: Mutex::new(()),
            started: AtomicBool::new(false),
            thermal: AtomicI64::new(NOT_ASKED),
            plugged: AtomicI64::new(NOT_ASKED),
            polled_at: AtomicU64::new(NO_POLL),
        }
    }

    /// Asks `read` for both readings (by the Kotlin function's name) and keeps the answers,
    /// polled at `now`: the latest answer always stands, a failed read included.
    pub(crate) fn poll(&self, read: impl Fn(&str) -> Option<i32>, now: Duration) {
        self.thermal
            .store(encode(read(THERMAL_METHOD)), Ordering::Relaxed);
        self.plugged
            .store(encode(read(PLUGGED_METHOD)), Ordering::Relaxed);
        let at = u64::try_from(now.as_nanos())
            .unwrap_or(u64::MAX - 1)
            .saturating_add(1);
        self.polled_at.store(at, Ordering::Release);
    }

    /// Back to "never started, nothing asked".
    fn reset(&self) {
        self.started.store(false, Ordering::Release);
        self.thermal.store(NOT_ASKED, Ordering::Relaxed);
        self.plugged.store(NOT_ASKED, Ordering::Relaxed);
        self.polled_at.store(NO_POLL, Ordering::Release);
    }

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// How long before `now` the last poll completed (`None`: no poll completed).
    pub(crate) fn age(&self, now: Duration) -> Option<Duration> {
        let at = self.polled_at.load(Ordering::Acquire);
        (at != NO_POLL).then(|| {
            let polled = Duration::from_nanos(at - 1);
            now.saturating_sub(polled)
        })
    }

    /// Whether a reading may be answered at `now` (module docs).
    fn answers(&self, now: Duration) -> bool {
        self.started() && self.age(now).is_some_and(|age| age <= STALE_AFTER)
    }

    /// The last thermal answer, if it may be answered at `now`.
    pub(crate) fn thermal(&self, now: Duration) -> Option<i32> {
        if !self.answers(now) {
            return None;
        }
        decode(self.thermal.load(Ordering::Relaxed))
    }

    /// The last plugged answer, if it may be answered at `now`.
    pub(crate) fn plugged(&self, now: Duration) -> Option<i32> {
        if !self.answers(now) {
            return None;
        }
        decode(self.plugged.load(Ordering::Relaxed))
    }
}

/// Starts the readings once: polls at `now`, then spawns the poller through `spawn`; marks
/// them started only when the spawn worked, and resets the cache when it failed (a later call
/// tries again). A call while started does nothing. Answers whether they are started.
pub(crate) fn start(
    cache: &Cache,
    read: impl Fn(&str) -> Option<i32>,
    now: Duration,
    spawn: impl FnOnce() -> io::Result<()>,
) -> bool {
    let _starting = cache
        .starting
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cache.started() {
        return true;
    }
    cache.poll(read, now);
    if spawn().is_err() {
        cache.reset();
        return false;
    }
    cache.started.store(true, Ordering::Release);
    true
}

/// The process's readings.
pub(crate) static CACHE: Cache = Cache::new();
