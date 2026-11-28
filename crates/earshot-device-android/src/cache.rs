//! The last readings, in memory: written by the poller (and once by `nativeInit`), read by
//! [`crate::PhoneThermal`] and [`crate::PhonePower`] without any call into Java.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

#[cfg(any(target_os = "android", test))]
use crate::{PLUGGED_METHOD, THERMAL_METHOD};

/// The stored form of "nothing could be asked": outside every `i32`, so every answer Kotlin
/// can give is kept exactly.
const NOT_ASKED: i64 = i64::MAX;

#[cfg(any(target_os = "android", test))]
fn encode(answer: Option<i32>) -> i64 {
    answer.map_or(NOT_ASKED, i64::from)
}

fn decode(stored: i64) -> Option<i32> {
    i32::try_from(stored).ok()
}

/// The readings and whether they were started.
pub(crate) struct Cache {
    started: AtomicBool,
    thermal: AtomicI64,
    plugged: AtomicI64,
}

impl Cache {
    pub(crate) const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            thermal: AtomicI64::new(NOT_ASKED),
            plugged: AtomicI64::new(NOT_ASKED),
        }
    }

    // Written only on Android (by `nativeInit` and the poller) and by tests.
    #[cfg(any(target_os = "android", test))]
    /// Asks `read` for both readings (by the Kotlin function's name) and keeps the answers: the
    /// latest answer always stands, a failed read included.
    pub(crate) fn poll(&self, read: impl Fn(&str) -> Option<i32>) {
        self.thermal
            .store(encode(read(THERMAL_METHOD)), Ordering::Relaxed);
        self.plugged
            .store(encode(read(PLUGGED_METHOD)), Ordering::Relaxed);
    }

    #[cfg(any(target_os = "android", test))]
    /// Marks the readings started (after their first [`Cache::poll`]).
    pub(crate) fn mark_started(&self) {
        self.started.store(true, Ordering::Release);
    }

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub(crate) fn thermal(&self) -> Option<i32> {
        decode(self.thermal.load(Ordering::Relaxed))
    }

    pub(crate) fn plugged(&self) -> Option<i32> {
        decode(self.plugged.load(Ordering::Relaxed))
    }
}

/// The process's readings.
pub(crate) static CACHE: Cache = Cache::new();
