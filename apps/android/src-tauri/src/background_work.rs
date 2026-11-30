//! Whether the background sync work is enqueued (T10.8vb): every schedule and cancel decision of
//! the WorkManager worker (`BackgroundSync.kt`), made in Rust at the state changes that decide it.
//!
//! The work should be enqueued exactly while this phone is paired and sync is on. At each change
//! of that state ([`crate::phone_sync::PhoneSync::refresh_background`]: the store opening, by the
//! screen's setup or a background run; the phone joining a vault; the phone leaving it, whether
//! or not the removal worked), the state is read again and [`BackgroundWork::refresh`] schedules
//! or cancels through the Kotlin seam ([`WorkSeam`]). The reading and the call it decides are made
//! under one lock, so whatever order two refreshes run in, the last call made follows the last
//! reading taken, which is taken after the last change committed: the work ends as the state says.
//! A reading that fails (the store or the vault does not answer) changes nothing.
//!
//! The worker never schedules or cancels anything: a pass that finds sync off is only a success.
//! So a worker that read "off" just before the phone joined cannot cancel the work the join
//! scheduled, and joining while the screen is in front schedules at once.
//!
//! The seam is the Kotlin object's static `schedule` and `cancel`, reached over JNI
//! (`background_jni`, Android only) once `BackgroundSync.nativeInit` handed Rust the class and the
//! application context. A reading taken before that (the store can open before
//! `MainActivity.onCreate` reaches `BackgroundSync.start`) is kept, and applied when the seam
//! arrives ([`BackgroundWork::attach`], then [`BackgroundWork::apply_pending`] on a thread of its
//! own). Every call happens off Android's main thread: on the store's open thread, a command's
//! thread, or that thread.
//!
//! Lock order: this lock, then the store's lock inside the reading. Nothing calls a refresh with
//! the store's lock held.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The Kotlin object's static method Rust calls to enqueue the work.
pub const SCHEDULE_METHOD: &str = "schedule";
/// The Kotlin object's static method Rust calls to cancel the work.
pub const CANCEL_METHOD: &str = "cancel";
/// Both methods' JNI signature: `(context: Context): Unit`.
pub const WORK_SIGNATURE: &str = "(Landroid/content/Context;)V";
/// The name of the thread that applies a reading kept until the seam arrived (fixed text).
pub const APPLY_THREAD: &str = "earshot-sync-work";

/// The Kotlin side: enqueue or cancel the unique periodic work. Each answers whether the call
/// went through (a JNI or Java failure is `false`, and the next refresh tries again).
pub trait WorkSeam: Send + Sync {
    /// `BackgroundSync.schedule(context)`.
    fn schedule(&self) -> bool;
    /// `BackgroundSync.cancel(context)`.
    fn cancel(&self) -> bool;
}

/// What [`BackgroundWork`] holds.
#[derive(Default)]
struct State {
    /// The Kotlin seam, once `nativeInit` handed it over.
    seam: Option<Arc<dyn WorkSeam>>,
    /// The last reading: whether the work should be enqueued.
    wanted: Option<bool>,
}

/// The decisions of one process (module docs).
#[derive(Default)]
pub struct BackgroundWork {
    state: Mutex<State>,
}

impl BackgroundWork {
    /// Reads the state with `wanted` (whether this phone is paired with sync on; `None` when it
    /// could not be read) and, under the same lock, schedules or cancels through the seam, or
    /// keeps the reading for it. Returns the reading.
    pub fn refresh(&self, wanted: impl FnOnce() -> Option<bool>) -> Option<bool> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = wanted()?;
        state.wanted = Some(wanted);
        if let Some(seam) = &state.seam {
            apply(seam.as_ref(), wanted);
        }
        Some(wanted)
    }

    /// Takes the seam (the first one only); whether a reading waits for it
    /// ([`Self::apply_pending`]).
    pub fn attach(&self, seam: Arc<dyn WorkSeam>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.seam.is_none() {
            state.seam = Some(seam);
        }
        state.wanted.is_some()
    }

    /// Applies the last reading through the seam, when both are there.
    pub fn apply_pending(&self) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(seam), Some(wanted)) = (&state.seam, state.wanted) {
            apply(seam.as_ref(), wanted);
        }
    }

    /// The last reading (tests).
    #[must_use]
    pub fn wanted(&self) -> Option<bool> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wanted
    }
}

fn apply(seam: &dyn WorkSeam, wanted: bool) {
    if wanted {
        seam.schedule();
    } else {
        seam.cancel();
    }
}

/// The process's decisions, shared by the phone's sync host and the JNI entry.
#[must_use]
pub fn process() -> &'static Arc<BackgroundWork> {
    static WORK: OnceLock<Arc<BackgroundWork>> = OnceLock::new();
    WORK.get_or_init(Arc::default)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A seam that records each call.
    #[derive(Default)]
    pub(crate) struct Recorded(pub(crate) Mutex<Vec<&'static str>>);

    impl WorkSeam for Recorded {
        fn schedule(&self) -> bool {
            self.0.lock().unwrap().push(SCHEDULE_METHOD);
            true
        }
        fn cancel(&self) -> bool {
            self.0.lock().unwrap().push(CANCEL_METHOD);
            true
        }
    }

    #[test]
    fn background_work_applies_each_reading_and_keeps_one_until_the_seam_arrives() {
        let work = BackgroundWork::default();
        // Before the seam: kept, nothing called.
        assert_eq!(work.refresh(|| Some(true)), Some(true));
        let seam = Arc::new(Recorded::default());
        assert!(work.attach(seam.clone()));
        assert!(seam.0.lock().unwrap().is_empty());
        work.apply_pending();
        assert_eq!(*seam.0.lock().unwrap(), [SCHEDULE_METHOD]);
        // A failed reading changes nothing and calls nothing.
        assert_eq!(work.refresh(|| None), None);
        assert_eq!(work.wanted(), Some(true));
        work.refresh(|| Some(false));
        assert_eq!(*seam.0.lock().unwrap(), [SCHEDULE_METHOD, CANCEL_METHOD]);
        // A second seam does not replace the first.
        let other = Arc::new(Recorded::default());
        work.attach(other.clone());
        work.refresh(|| Some(true));
        assert!(other.0.lock().unwrap().is_empty());
        // Nothing waits for a seam with no reading.
        assert!(!BackgroundWork::default().attach(Arc::new(Recorded::default())));
    }

    /// A seam that records whether the decisions' lock was held at each call.
    struct Locked(Arc<BackgroundWork>, Mutex<Vec<bool>>);

    impl Locked {
        fn held(&self) -> bool {
            self.0.state.try_lock().is_err()
        }
    }

    impl WorkSeam for Locked {
        fn schedule(&self) -> bool {
            let held = self.held();
            self.1.lock().unwrap().push(held);
            true
        }
        fn cancel(&self) -> bool {
            let held = self.held();
            self.1.lock().unwrap().push(held);
            true
        }
    }

    #[test]
    fn background_work_reads_and_calls_under_one_lock() {
        // The reading and the call it decides happen under the one lock, so no other refresh can
        // read or call between them: the last call made follows the last reading taken.
        let work = Arc::new(BackgroundWork::default());
        let seam = Arc::new(Locked(Arc::clone(&work), Mutex::default()));
        work.attach(Arc::clone(&seam) as Arc<dyn WorkSeam>);
        for wanted in [true, false] {
            let read_held = Mutex::new(None);
            work.refresh(|| {
                *read_held.lock().unwrap() = Some(work.state.try_lock().is_err());
                Some(wanted)
            });
            assert_eq!(
                *read_held.lock().unwrap(),
                Some(true),
                "read under the lock"
            );
        }
        assert_eq!(
            *seam.1.lock().unwrap(),
            [true, true],
            "called under the lock"
        );
        work.apply_pending();
        assert_eq!(*seam.1.lock().unwrap(), [true, true, true]);
    }
}
