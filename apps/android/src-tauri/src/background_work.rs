//! Whether the background sync work is enqueued (T10.8vb): every schedule and cancel decision of
//! the WorkManager worker (`BackgroundSync.kt`), made in Rust.
//!
//! The work should be enqueued exactly while this phone is paired and sync is on. Each decision
//! reads that state afresh through the latest [`Reader`] (made by
//! [`crate::phone_sync::PhoneSync::refresh_background`] over the open store) and, under one lock
//! with that reading, schedules or cancels through the Kotlin seam ([`WorkSeam`]). So whatever
//! order two decisions run in, the last call made follows the last reading taken, and no decision
//! acts on a stale reading. A decision is made:
//!
//! - **at a state change** ([`BackgroundWork::refresh_soon`]): the store opening (by the screen's
//!   setup or a background run, in whichever process, the worker's included), the phone joining a
//!   vault, and the phone leaving it, whether or not the removal worked;
//! - **when the seam arrives** ([`BackgroundWork::attach`], then
//!   [`BackgroundWork::decide_soon`]): `nativeInit` only stores the seam, once per process, and the
//!   state is read afresh. This covers a store opened before `BackgroundSync.start` (the screen:
//!   the open's own decision found no seam and called nothing) and a reading that failed at the
//!   open (the Keystore not started yet). It decides fully, cancelling too: the reading is fresh,
//!   so a cancel here is what the state says, never a pass's stale answer, and it removes work an
//!   earlier process left enqueued (a leave whose cancel failed).
//!
//! Every decision runs on an [`APPLY_THREAD`] thread of its own, so no caller waits for the
//! decision lock, the store, the Keystore or JNI: the store's slot is filled without waiting,
//! a join or leave command answers at once, and Android's main thread takes no lock. A decision
//! whose reading fails (the store or the vault does not answer) is tried exactly once more, after
//! [`RETRY_WAIT`], on the same thread; after that the work stays as it was until the next
//! decision. Harmless both ways: enqueued work on a phone that left runs passes that answer Off and
//! send nothing; work missing on a joined phone leaves the screen's own sync. A thread that cannot
//! start decides nothing; the next decision does.
//!
//! The worker's own code never schedules or cancels: a pass that finds sync off is a success. So
//! a worker that read "off" just before the phone joined cannot cancel the work the join
//! scheduled.
//!
//! Locks: the decision lock, then the reader's leaf lock or the store's lock inside the reading.
//! Only the decision threads take the decision lock.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// The Kotlin object's static method Rust calls to enqueue the work.
pub const SCHEDULE_METHOD: &str = "schedule";
/// The Kotlin object's static method Rust calls to cancel the work.
pub const CANCEL_METHOD: &str = "cancel";
/// Both methods' JNI signature: `(context: Context): Unit`.
pub const WORK_SIGNATURE: &str = "(Landroid/content/Context;)V";
/// The name of the threads that decide (fixed text).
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
    /// Held across each reading and the call it decides; taken only by decision threads.
    decide: Mutex<()>,
    /// How many decision threads were started (a witness for tests).
    started: AtomicUsize,
    /// How many decision threads ended (a witness for tests).
    finished: AtomicUsize,
}

impl BackgroundWork {
    /// A state change (module docs): on a thread of its own, makes `reader` the latest and
    /// decides with it, then once more after `wait` if the reading failed. The thread, when it
    /// started.
    pub fn refresh_soon(
        self: &Arc<Self>,
        reader: Reader,
        wait: Duration,
    ) -> Option<JoinHandle<()>> {
        self.spawn(Some(reader), wait)
    }

    /// The seam arrived (module docs): on a thread of its own, decides with the latest reader,
    /// then once more after `wait` if the reading failed. Nothing with no reader yet (the store's
    /// open then decides). The thread, when it started.
    pub fn decide_soon(self: &Arc<Self>, wait: Duration) -> Option<JoinHandle<()>> {
        self.spawn(None, wait)
    }

    /// Takes the seam (the first one only; no lock is taken, so Android's main thread may call
    /// it); whether this call set it.
    pub fn attach(&self, seam: Arc<dyn WorkSeam>) -> bool {
        self.seam.set(seam).is_ok()
    }

    /// How many decision threads were started (tests' witness that none was).
    #[must_use]
    pub fn decisions_started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    /// How many decision threads ended (tests' witness that the ones started are done).
    #[must_use]
    pub fn decisions_finished(&self) -> usize {
        self.finished.load(Ordering::SeqCst)
    }

    fn spawn(self: &Arc<Self>, reader: Option<Reader>, wait: Duration) -> Option<JoinHandle<()>> {
        let work = Arc::clone(self);
        let thread = std::thread::Builder::new()
            .name(APPLY_THREAD.to_owned())
            .spawn(move || {
                let first = match reader {
                    Some(reader) => work.refresh(reader),
                    None => work.decide_latest(),
                };
                if first.is_none() && work.latest().is_some() {
                    std::thread::sleep(wait);
                    work.decide_latest();
                }
                work.finished.fetch_add(1, Ordering::SeqCst);
            })
            .ok()?;
        self.started.fetch_add(1, Ordering::SeqCst);
        Some(thread)
    }

    /// Makes `reader` the latest and decides with it, under the decision lock (the reader is set
    /// under it, so whoever sees it can wait for this decision by taking the lock).
    fn refresh(&self, reader: Reader) -> Option<bool> {
        let _held = self.decide.lock().unwrap_or_else(PoisonError::into_inner);
        *self.reader.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&reader));
        self.call(&reader)
    }

    /// Decides with the latest reader; `None` with no reader or a failed reading.
    fn decide_latest(&self) -> Option<bool> {
        let reader = self.latest()?;
        let _held = self.decide.lock().unwrap_or_else(PoisonError::into_inner);
        self.call(&reader)
    }

    fn latest(&self) -> Option<Reader> {
        self.reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reads with `reader` and calls the seam; the caller holds the decision lock.
    fn call(&self, reader: &Reader) -> Option<bool> {
        let wanted = reader()?;
        if let Some(seam) = self.seam.get() {
            if wanted {
                seam.schedule();
            } else {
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
    use std::sync::atomic::AtomicU8;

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

    /// A short retry wait for tests.
    const WAIT: Duration = Duration::from_millis(10);

    /// A reader answering what `state` holds: 0 unreadable, 1 off, 2 on.
    fn reader_of(state: &Arc<AtomicU8>) -> Reader {
        let state = Arc::clone(state);
        Arc::new(move || match state.load(Ordering::SeqCst) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        })
    }

    /// A reader that fails its first `failures` readings, then answers on; counts its readings.
    fn failing(failures: usize, reads: &Arc<AtomicUsize>) -> Reader {
        let reads = Arc::clone(reads);
        Arc::new(move || (reads.fetch_add(1, Ordering::SeqCst) >= failures).then_some(true))
    }

    fn joined(thread: Option<JoinHandle<()>>) {
        thread.expect("the decision thread started").join().unwrap();
    }

    #[test]
    fn background_work_a_failed_reading_at_open_is_read_afresh_when_the_seam_arrives() {
        // The store opened before the Keystore started: the open's reading fails twice (its retry
        // too) and nothing is called or kept but the reader.
        let state = Arc::new(AtomicU8::new(0));
        let work = Arc::new(BackgroundWork::default());
        joined(work.refresh_soon(reader_of(&state), WAIT));
        // The Keystore is ready by the time the seam arrives: the attach reads again and
        // schedules a paired phone with sync on.
        state.store(2, Ordering::SeqCst);
        let seam = Arc::new(Recorded::default());
        assert!(work.attach(seam.clone()));
        joined(work.decide_soon(WAIT));
        assert_eq!(calls(&seam), [SCHEDULE_METHOD]);
    }

    #[test]
    fn background_work_the_seams_arrival_decides_fully() {
        // An open that read "off" before the seam arrived called nothing; the attach, reading
        // afresh, cancels work an earlier process left enqueued.
        let state = Arc::new(AtomicU8::new(1));
        let work = Arc::new(BackgroundWork::default());
        joined(work.refresh_soon(reader_of(&state), WAIT));
        let seam = Arc::new(Recorded::default());
        work.attach(seam.clone());
        joined(work.decide_soon(WAIT));
        assert_eq!(calls(&seam), [CANCEL_METHOD]);
        // And schedules when the state says on.
        state.store(2, Ordering::SeqCst);
        joined(work.decide_soon(WAIT));
        assert_eq!(calls(&seam), [CANCEL_METHOD, SCHEDULE_METHOD]);
        // With no reader yet nothing is decided (the store's open decides).
        let early = Arc::new(BackgroundWork::default());
        let none = Arc::new(Recorded::default());
        early.attach(none.clone());
        joined(early.decide_soon(WAIT));
        assert!(calls(&none).is_empty());
        // A second seam does not replace the first.
        assert!(!work.attach(Arc::new(Recorded::default())));
    }

    #[test]
    fn background_work_a_failed_reading_is_retried_exactly_once() {
        let seam = Arc::new(Recorded::default());
        // Fails once: the one retry reads again and schedules.
        let work = Arc::new(BackgroundWork::default());
        work.attach(seam.clone());
        let reads = Arc::new(AtomicUsize::new(0));
        joined(work.refresh_soon(failing(1, &reads), WAIT));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(calls(&seam), [SCHEDULE_METHOD]);
        // Fails twice: the one retry fails too and no third reading follows (a chain of retries
        // would read a third time and schedule).
        let twice = Arc::new(BackgroundWork::default());
        let none = Arc::new(Recorded::default());
        twice.attach(none.clone());
        let reads = Arc::new(AtomicUsize::new(0));
        joined(twice.refresh_soon(failing(2, &reads), WAIT));
        assert_eq!(reads.load(Ordering::SeqCst), 2, "exactly one retry");
        assert!(calls(&none).is_empty());
        // The seam's arrival gets the same one retry.
        let attach = Arc::new(BackgroundWork::default());
        let reads = Arc::new(AtomicUsize::new(0));
        joined(attach.refresh_soon(failing(3, &reads), WAIT));
        let late = Arc::new(Recorded::default());
        attach.attach(late.clone());
        joined(attach.decide_soon(WAIT));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            4,
            "the attach read, then retried once"
        );
        assert_eq!(calls(&late), [SCHEDULE_METHOD]);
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
        for wanted in [false, true] {
            let read_held = Arc::new(Mutex::new(None));
            let witness = Arc::clone(&read_held);
            let observed = Arc::clone(&work);
            joined(work.refresh_soon(
                Arc::new(move || {
                    *witness.lock().unwrap() = Some(observed.decide.try_lock().is_err());
                    Some(wanted)
                }),
                WAIT,
            ));
            assert_eq!(
                *read_held.lock().unwrap(),
                Some(true),
                "read under the lock"
            );
        }
        joined(work.decide_soon(WAIT));
        assert_eq!(
            *seam.1.lock().unwrap(),
            [true, true, true],
            "called under the lock"
        );
    }

    #[test]
    fn background_work_no_caller_takes_the_decision_lock() {
        // With the decision lock held, attaching and starting decisions still return at once.
        let work = Arc::new(BackgroundWork::default());
        let held = work.decide.lock().unwrap();
        assert!(
            work.attach(Arc::new(Recorded::default())),
            "set with the lock held"
        );
        let state = Arc::new(AtomicU8::new(2));
        let refreshing = work.refresh_soon(reader_of(&state), WAIT);
        let deciding = work.decide_soon(WAIT);
        assert_eq!(work.decisions_started(), 2);
        drop(held);
        joined(refreshing);
        joined(deciding);
    }
}
