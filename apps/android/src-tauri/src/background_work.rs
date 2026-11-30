//! Whether the background sync work is enqueued (T10.8vb): every schedule and cancel decision of
//! the WorkManager worker (`BackgroundSync.kt`), made in Rust.
//!
//! The work should be enqueued exactly while this phone is paired and sync is on. Each decision
//! reads that state afresh through the latest [`Reader`] (made by
//! [`crate::phone_sync::PhoneSync::refresh_background`] over the open store) and, under one lock
//! with that reading, calls the Kotlin seam ([`WorkSeam`]). So whatever order two decisions run
//! in, the last call made follows the last reading taken. The rules:
//!
//! - **At a state change** ([`BackgroundWork::refresh`]): the store opening (by the screen's
//!   setup or a background run, in whichever process; on a thread of its own after the store is
//!   in its slot, so the slot never waits for the Keystore or JNI), the phone joining a vault, and
//!   the phone leaving it, whether or not the removal worked. It schedules or cancels, in any
//!   process, the worker's included (its store open): the state decides, never a pass's answer.
//! - **When the seam arrives** ([`BackgroundWork::attach`], then [`BackgroundWork::after_attach`]
//!   on the [`APPLY_THREAD`] thread, never Android's main thread: `nativeInit` only stores the
//!   seam): the state is read afresh and the work scheduled if it should run. It never cancels:
//!   cancelling follows a state change only. This covers a store opened before
//!   `BackgroundSync.start`, and a reading that failed at the open (the Keystore not started
//!   yet), each time the seam arrives in a process (once per process: the seam is kept for its
//!   life).
//! - **A reading that fails** (the store or the vault does not answer) calls nothing; the state
//!   change's refresh is tried once more after [`RETRY_WAIT`] on a thread of its own
//!   ([`BackgroundWork::refresh_retrying`]). If that fails too the work stays as it was until the
//!   next decision. Harmless both ways: enqueued work on a phone that left runs passes that answer
//!   Off and send nothing; work missing on a joined phone leaves the screen's own sync.
//!
//! The worker's own code never schedules or cancels: a pass that finds sync off is a success. So
//! a worker that read "off" just before the phone joined cannot cancel the work the join
//! scheduled.
//!
//! Locks: the decision lock, then the reader's leaf lock or the store's lock inside the reading. Nothing makes a decision
//! with the store's lock held, and Android's main thread takes neither.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// The Kotlin object's static method Rust calls to enqueue the work.
pub const SCHEDULE_METHOD: &str = "schedule";
/// The Kotlin object's static method Rust calls to cancel the work.
pub const CANCEL_METHOD: &str = "cancel";
/// Both methods' JNI signature: `(context: Context): Unit`.
pub const WORK_SIGNATURE: &str = "(Landroid/content/Context;)V";
/// The name of the threads that decide off the caller's thread (fixed text).
pub const APPLY_THREAD: &str = "earshot-sync-work";
/// How long a failed reading waits before its one retry (a judgement: a Keystore or store busy for
/// a moment).
pub const RETRY_WAIT: Duration = Duration::from_secs(2);

/// The Kotlin side: enqueue or cancel the unique periodic work. Each answers whether the call
/// went through (a JNI or Java failure is `false`, and the next decision tries again).
pub trait WorkSeam: Send + Sync {
    /// `BackgroundSync.schedule(context)`.
    fn schedule(&self) -> bool;
    /// `BackgroundSync.cancel(context)`.
    fn cancel(&self) -> bool;
}

/// Reads whether the work should be enqueued: `None` when the state could not be read.
pub type Reader = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// The decisions of one process (module docs).
#[derive(Default)]
pub struct BackgroundWork {
    /// The Kotlin seam, once `nativeInit` handed it over (set without any lock).
    seam: OnceLock<Arc<dyn WorkSeam>>,
    /// The latest reader (a leaf lock: never held across a reading).
    reader: Mutex<Option<Reader>>,
    /// Held across each reading and the call it decides.
    decide: Mutex<()>,
}

impl BackgroundWork {
    /// A state change (module docs): keeps `reader` as the latest, reads it and, under the same
    /// lock, schedules or cancels. Returns the reading.
    pub fn refresh(&self, reader: Reader) -> Option<bool> {
        // The reader is made the latest under the decision lock, so whoever sees it can wait for
        // this decision by taking the lock.
        let _held = self.decide.lock().unwrap_or_else(PoisonError::into_inner);
        *self.reader.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&reader));
        self.call(&reader, true)
    }

    /// [`Self::refresh`], and when its reading fails, one more decision with the latest reader
    /// after `wait` on a thread of its own.
    pub fn refresh_retrying(self: &Arc<Self>, reader: Reader, wait: Duration) -> Option<bool> {
        let read = self.refresh(reader);
        if read.is_none() {
            let work = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name(APPLY_THREAD.to_owned())
                .spawn(move || {
                    std::thread::sleep(wait);
                    work.refresh_latest();
                });
        }
        read
    }

    /// A decision with the latest reader (a retry): schedules or cancels; `None` with no reader.
    pub fn refresh_latest(&self) -> Option<bool> {
        let reader = self.latest()?;
        self.decide(&reader, true)
    }

    /// Takes the seam (the first one only; no lock is taken, so Android's main thread may call
    /// it); whether this call set it.
    pub fn attach(&self, seam: Arc<dyn WorkSeam>) -> bool {
        self.seam.set(seam).is_ok()
    }

    /// The seam arrived (module docs): reads the state afresh with the latest reader and
    /// schedules if the work should run; never cancels. `None` with no reader yet (the store's
    /// open then decides) or a failed reading.
    pub fn after_attach(&self) -> Option<bool> {
        let reader = self.latest()?;
        self.decide(&reader, false)
    }

    fn latest(&self) -> Option<Reader> {
        self.reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn decide(&self, reader: &Reader, may_cancel: bool) -> Option<bool> {
        let _held = self.decide.lock().unwrap_or_else(PoisonError::into_inner);
        self.call(reader, may_cancel)
    }

    /// Reads with `reader` and calls the seam; the caller holds the decision lock.
    fn call(&self, reader: &Reader, may_cancel: bool) -> Option<bool> {
        let wanted = reader()?;
        if let Some(seam) = self.seam.get() {
            if wanted {
                seam.schedule();
            } else if may_cancel {
                seam.cancel();
            }
        }
        Some(wanted)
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
    use std::sync::atomic::{AtomicU8, Ordering};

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

    fn calls(seam: &Recorded) -> Vec<&'static str> {
        seam.0.lock().unwrap().clone()
    }

    /// A reader answering what `state` holds: 0 unreadable, 1 off, 2 on.
    fn reader_of(state: &Arc<AtomicU8>) -> Reader {
        let state = Arc::clone(state);
        Arc::new(move || match state.load(Ordering::SeqCst) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        })
    }

    #[test]
    fn background_work_a_failed_reading_at_open_is_read_afresh_when_the_seam_arrives() {
        // The store opened before the Keystore started: the reading fails and nothing is kept.
        let state = Arc::new(AtomicU8::new(0));
        let work = BackgroundWork::default();
        assert_eq!(work.refresh(reader_of(&state)), None);
        // The Keystore is ready by the time the seam arrives: the attach reads again and
        // schedules a paired phone with sync on.
        state.store(2, Ordering::SeqCst);
        let seam = Arc::new(Recorded::default());
        assert!(work.attach(seam.clone()));
        assert_eq!(work.after_attach(), Some(true));
        assert_eq!(calls(&seam), [SCHEDULE_METHOD]);
    }

    #[test]
    fn background_work_attaching_never_cancels_and_state_changes_do() {
        let state = Arc::new(AtomicU8::new(1));
        let work = BackgroundWork::default();
        let seam = Arc::new(Recorded::default());
        // No reader yet: the attach decides nothing (the store's open will).
        work.attach(seam.clone());
        assert_eq!(work.after_attach(), None);
        assert!(calls(&seam).is_empty());
        // A state change reading off cancels; an attach reading off does not.
        work.refresh(reader_of(&state));
        assert_eq!(calls(&seam), [CANCEL_METHOD]);
        assert_eq!(work.after_attach(), Some(false));
        assert_eq!(calls(&seam), [CANCEL_METHOD]);
        // A failed reading calls nothing.
        state.store(0, Ordering::SeqCst);
        assert_eq!(work.refresh(reader_of(&state)), None);
        assert_eq!(calls(&seam), [CANCEL_METHOD]);
        state.store(2, Ordering::SeqCst);
        work.refresh_latest();
        assert_eq!(calls(&seam), [CANCEL_METHOD, SCHEDULE_METHOD]);
        // A second seam does not replace the first.
        let other = Arc::new(Recorded::default());
        assert!(!work.attach(other.clone()));
        work.refresh_latest();
        assert!(calls(&other).is_empty());
    }

    /// A seam that tells a channel of each schedule.
    struct Told(Mutex<std::sync::mpsc::Sender<()>>);

    impl WorkSeam for Told {
        fn schedule(&self) -> bool {
            let _ = self.0.lock().unwrap().send(());
            true
        }
        fn cancel(&self) -> bool {
            true
        }
    }

    #[test]
    fn background_work_a_failed_reading_is_retried_once() {
        // The first reading fails, the retry reads the state now.
        let state = Arc::new(AtomicU8::new(0));
        let work = Arc::new(BackgroundWork::default());
        let (tx, rx) = std::sync::mpsc::channel();
        work.attach(Arc::new(Told(Mutex::new(tx))));
        let reads = Arc::new(AtomicU8::new(0));
        let counted: Reader = {
            let state = Arc::clone(&state);
            let reads = Arc::clone(&reads);
            Arc::new(move || {
                // The second reading finds the store or vault answering again.
                if reads.fetch_add(1, Ordering::SeqCst) == 1 {
                    state.store(2, Ordering::SeqCst);
                }
                reader_of(&state)()
            })
        };
        assert_eq!(
            work.refresh_retrying(counted, Duration::from_millis(10)),
            None
        );
        rx.recv_timeout(Duration::from_secs(30))
            .expect("the retry scheduled");
        assert_eq!(reads.load(Ordering::SeqCst), 2, "exactly one retry");
    }

    /// A seam that records whether the decision lock was held at each call.
    struct Locked(Arc<BackgroundWork>, Mutex<Vec<bool>>);

    impl Locked {
        fn held(&self) -> bool {
            self.0.decide.try_lock().is_err()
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
        // The reading and the call it decides happen under the one lock, so no other decision
        // can read or call between them: the last call made follows the last reading taken.
        let work = Arc::new(BackgroundWork::default());
        let seam = Arc::new(Locked(Arc::clone(&work), Mutex::default()));
        work.attach(Arc::clone(&seam) as Arc<dyn WorkSeam>);
        // Off then on, so the attach after them schedules (it never cancels).
        for wanted in [false, true] {
            let read_held = Arc::new(Mutex::new(None));
            let witness = Arc::clone(&read_held);
            let observed = Arc::clone(&work);
            work.refresh(Arc::new(move || {
                *witness.lock().unwrap() = Some(observed.decide.try_lock().is_err());
                Some(wanted)
            }));
            assert_eq!(
                *read_held.lock().unwrap(),
                Some(true),
                "read under the lock"
            );
        }
        work.after_attach();
        assert_eq!(
            *seam.1.lock().unwrap(),
            [true, true, true],
            "called under the lock"
        );
        // The seam is taken without the decision lock (Android's main thread may attach).
        let held = work.decide.lock().unwrap();
        let fresh = BackgroundWork::default();
        let _also_held = fresh.decide.lock().unwrap();
        assert!(
            fresh.attach(Arc::new(Recorded::default())),
            "set with its lock held"
        );
        assert!(
            !work.attach(Arc::new(Recorded::default())),
            "returns at once, lock held"
        );
        drop(held);
    }
}
