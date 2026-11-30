//! Whether the background sync work is enqueued (T10.8vb): every schedule and cancel decision of
//! the WorkManager worker (`BackgroundSync.kt`), made in Rust.
//!
//! The work should be enqueued exactly while this phone is paired and sync is on. Each decision
//! reads that state afresh through the latest [`Reader`] (made by
//! [`crate::phone_sync::PhoneSync::refresh_background`] over the open store) and, with that
//! reading, schedules or cancels through the Kotlin seam ([`WorkSeam`]). A decision is asked for:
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
//! **One decider at a time.** Decisions run on one [`APPLY_THREAD`] thread at a time, which
//! decides, then decides again while more decisions were asked for meanwhile, each time with the
//! latest reader. A decision asked for while one runs only marks that another is wanted. So no
//! caller waits (the store's slot is filled at once, a join or leave command answers at once, and
//! Android's main thread takes only a short leaf lock), at most one decision waits behind a
//! running one, threads stay bounded whatever stalls (a Keystore or binder call that never
//! returns keeps one thread, and every later decision only marks itself wanted), and the last
//! decision made reads the newest state. The decisions run in order on that thread, so the last
//! call made follows the last reading taken.
//!
//! **A failed decision is tried once more.** A reading that fails (the store or the vault does
//! not answer) or a seam call that does not go through is tried exactly once more, after
//! [`RETRY_WAIT`], on the same thread; after that the work stays as it was until the next
//! decision. Harmless both ways: enqueued work on a phone that left runs passes that answer Off and
//! send nothing; work missing on a joined phone leaves the screen's own sync. A thread that cannot
//! start decides nothing; the next request starts one.
//!
//! The worker's own code never schedules or cancels: a pass that finds sync off is a success. So
//! a worker that read "off" just before the phone joined cannot cancel the work the join
//! scheduled.
//!
//! Locks: the decider holds the decision lock across a reading and its call; the state lock is a
//! leaf, never held across a reading or a call, and is the only lock a caller takes.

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
/// The name of the thread that decides (fixed text).
pub const APPLY_THREAD: &str = "earshot-sync-work";
/// How long a failed decision waits before its one retry (a judgement: a Keystore, store or JNI
/// call failing for a moment).
pub const RETRY_WAIT: Duration = Duration::from_secs(2);

/// The Kotlin side: enqueue or cancel the unique periodic work. Each answers whether the call
/// went through; `false` (a JNI or Java failure) makes the decision fail, and it is tried once
/// more like a failed reading.
pub trait WorkSeam: Send + Sync {
    /// `BackgroundSync.schedule(context)`.
    fn schedule(&self) -> bool;
    /// `BackgroundSync.cancel(context)`.
    fn cancel(&self) -> bool;
}

/// Reads whether the work should be enqueued: `None` when the state could not be read.
pub type Reader = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// What callers and the decider share (a leaf lock).
#[derive(Default)]
struct Asked {
    /// The latest reader.
    reader: Option<Reader>,
    /// A decider thread runs.
    running: bool,
    /// Another decision was asked for while it ran.
    again: bool,
}

/// The decisions of one process (module docs).
#[derive(Default)]
pub struct BackgroundWork {
    /// The Kotlin seam, once `nativeInit` handed it over (set without any lock).
    seam: OnceLock<Arc<dyn WorkSeam>>,
    /// The latest reader and whether a decider runs or another decision is wanted.
    asked: Mutex<Asked>,
    /// Held by the decider across each reading and the call it decides.
    decide: Mutex<()>,
    /// How many decider threads were started (a witness for tests).
    started: AtomicUsize,
    /// How many decider threads ended (a witness for tests).
    finished: AtomicUsize,
}

impl BackgroundWork {
    /// A state change (module docs): makes `reader` the latest and asks for a decision; `wait` is
    /// the retry's wait. The decider thread, when this call started one.
    pub fn refresh_soon(
        self: &Arc<Self>,
        reader: Reader,
        wait: Duration,
    ) -> Option<JoinHandle<()>> {
        self.ask(Some(reader), wait)
    }

    /// The seam arrived (module docs): asks for a decision with the latest reader (none without a
    /// reader yet: the store's open then decides). The decider thread, when this call started one.
    pub fn decide_soon(self: &Arc<Self>, wait: Duration) -> Option<JoinHandle<()>> {
        self.ask(None, wait)
    }

    /// Takes the seam (the first one only; no lock is taken, so Android's main thread may call
    /// it); whether this call set it.
    pub fn attach(&self, seam: Arc<dyn WorkSeam>) -> bool {
        self.seam.set(seam).is_ok()
    }

    /// How many decider threads were started (tests' witness).
    #[must_use]
    pub fn decisions_started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    /// How many decider threads ended (tests' witness that the ones started are done).
    #[must_use]
    pub fn decisions_finished(&self) -> usize {
        self.finished.load(Ordering::SeqCst)
    }

    /// Whether no decider runs and no decision is wanted (tests' witness).
    #[must_use]
    pub fn idle(&self) -> bool {
        let asked = self.lock_asked();
        !asked.running && !asked.again
    }

    fn lock_asked(&self) -> std::sync::MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(self: &Arc<Self>, reader: Option<Reader>, wait: Duration) -> Option<JoinHandle<()>> {
        let mut asked = self.lock_asked();
        if let Some(reader) = reader {
            asked.reader = Some(reader);
        }
        if asked.running {
            asked.again = true;
            return None;
        }
        asked.running = true;
        drop(asked);
        let work = Arc::clone(self);
        let started = std::thread::Builder::new()
            .name(APPLY_THREAD.to_owned())
            .spawn(move || work.decider(wait));
        match started {
            Ok(thread) => {
                self.started.fetch_add(1, Ordering::SeqCst);
                Some(thread)
            }
            Err(_) => {
                self.lock_asked().running = false;
                None
            }
        }
    }

    /// The decider: decides, then again while more decisions were asked for meanwhile. A panic in
    /// a reading or a seam call still lets the next request start a decider: the guard clears
    /// `running` on the way out (batch 29 review).
    fn decider(&self, wait: Duration) {
        /// Clears `running` when the decider leaves by a panic.
        struct Leaving<'a>(&'a BackgroundWork);
        impl Drop for Leaving<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.lock_asked().running = false;
                }
            }
        }
        let _leaving = Leaving(self);
        loop {
            self.lock_asked().again = false;
            if self.decide_latest().is_none() && self.latest().is_some() {
                std::thread::sleep(wait);
                self.decide_latest();
            }
            let mut asked = self.lock_asked();
            if !asked.again {
                asked.running = false;
                break;
            }
        }
        self.finished.fetch_add(1, Ordering::SeqCst);
    }

    fn latest(&self) -> Option<Reader> {
        self.lock_asked().reader.clone()
    }

    /// Decides with the latest reader under the decision lock: the reading, or `None` with no
    /// reader, a failed reading or a seam call that did not go through.
    fn decide_latest(&self) -> Option<bool> {
        let reader = self.latest()?;
        let _held = self.decide.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = reader()?;
        let went = match self.seam.get() {
            Some(seam) if wanted => seam.schedule(),
            Some(seam) => seam.cancel(),
            None => true,
        };
        went.then_some(wanted)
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
    use std::sync::mpsc;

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

    /// How long a test waits for something that should happen at once (a failing case only).
    const BOUND: Duration = Duration::from_secs(30);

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
        thread.expect("the decider started").join().unwrap();
    }

    #[test]
    fn background_work_a_failed_reading_at_open_is_read_afresh_when_the_seam_arrives() {
        // The store opened before the Keystore started: the open's reading fails twice (its retry
        // too) and nothing is called.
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

    /// A seam whose first `failures` calls do not go through; counts its calls.
    struct Flaky {
        failures: usize,
        tried: AtomicUsize,
    }

    impl Flaky {
        fn call(&self) -> bool {
            self.tried.fetch_add(1, Ordering::SeqCst) >= self.failures
        }
    }

    impl WorkSeam for Flaky {
        fn schedule(&self) -> bool {
            self.call()
        }
        fn cancel(&self) -> bool {
            self.call()
        }
    }

    #[test]
    fn background_work_a_failed_seam_call_is_retried_exactly_once() {
        let state = Arc::new(AtomicU8::new(2));
        // Fails once, then goes through: the retry calls again.
        let once = Arc::new(BackgroundWork::default());
        let flaky = Arc::new(Flaky {
            failures: 1,
            tried: AtomicUsize::new(0),
        });
        once.attach(flaky.clone());
        joined(once.refresh_soon(reader_of(&state), WAIT));
        assert_eq!(flaky.tried.load(Ordering::SeqCst), 2);
        // Fails twice: exactly one retry, no third call.
        let twice = Arc::new(BackgroundWork::default());
        let stuck = Arc::new(Flaky {
            failures: 2,
            tried: AtomicUsize::new(0),
        });
        twice.attach(stuck.clone());
        joined(twice.refresh_soon(reader_of(&state), WAIT));
        assert_eq!(stuck.tried.load(Ordering::SeqCst), 2, "exactly one retry");
    }

    #[test]
    fn background_work_a_decider_that_panics_does_not_stop_later_decisions() {
        let work = Arc::new(BackgroundWork::default());
        let seam = Arc::new(Recorded::default());
        work.attach(seam.clone());
        // A reading that panics ends the decider by a panic.
        let panics: Reader = Arc::new(|| panic!("a reading that panics (test)"));
        let thread = work
            .refresh_soon(panics, WAIT)
            .expect("the decider started");
        assert!(thread.join().is_err(), "the decider panicked");
        // The next decision still starts a decider and is made.
        let state = Arc::new(AtomicU8::new(2));
        joined(work.refresh_soon(reader_of(&state), WAIT));
        assert_eq!(*seam.0.lock().unwrap(), vec![SCHEDULE_METHOD]);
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
        // The reading and the call it decides happen under the decision lock.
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
        // With the decision lock held, attaching and asking for decisions still return at once
        // (checked within a bound, so a regression fails rather than hangs).
        let work = Arc::new(BackgroundWork::default());
        let held = work.decide.lock().unwrap();
        let (done_tx, done) = mpsc::channel();
        let caller = Arc::clone(&work);
        let thread = std::thread::spawn(move || {
            let attached = caller.attach(Arc::new(Recorded::default()));
            let state = Arc::new(AtomicU8::new(2));
            let first = caller.refresh_soon(reader_of(&state), WAIT);
            let second = caller.decide_soon(WAIT);
            let _ = done_tx.send((attached, first.is_some(), second.is_some()));
            (first, second)
        });
        let answered = done.recv_timeout(BOUND);
        drop(held);
        assert_eq!(
            answered,
            Ok((true, true, false)),
            "the callers answered at once"
        );
        let (first, _second) = thread.join().unwrap();
        joined(first);
        assert!(work.idle());
    }

    /// A reader that blocks until released, telling a channel each time it is entered.
    fn stalled(
        state: &Arc<AtomicU8>,
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    ) -> Reader {
        let state = Arc::clone(state);
        let entered = Mutex::new(entered);
        let release = Mutex::new(release);
        Arc::new(move || {
            let _ = entered.lock().unwrap().send(());
            let _ = release.lock().unwrap().recv();
            reader_of(&state)()
        })
    }

    #[test]
    fn background_work_decisions_behind_a_stalled_one_wait_as_one() {
        // A reading that stalls holds the one decider; every decision asked for meanwhile only
        // marks itself wanted (no new thread), and the one waiting decision, run after the stall
        // ends, reads the newest state.
        let state = Arc::new(AtomicU8::new(1));
        let work = Arc::new(BackgroundWork::default());
        let seam = Arc::new(Recorded::default());
        work.attach(seam.clone());
        let (entered_tx, entered) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let decider = work.refresh_soon(stalled(&state, entered_tx, release), WAIT);
        entered.recv_timeout(BOUND).expect("the decider read");
        for i in 0..50 {
            state.store(if i % 2 == 0 { 2 } else { 1 }, Ordering::SeqCst);
            assert!(work.decide_soon(WAIT).is_none(), "no second decider");
        }
        state.store(2, Ordering::SeqCst);
        assert_eq!(
            work.decisions_started(),
            1,
            "one thread, whatever the stall"
        );
        // Release the stalled reading and the one waiting decision behind it.
        release_tx.send(()).unwrap();
        entered
            .recv_timeout(BOUND)
            .expect("the waiting decision read");
        release_tx.send(()).unwrap();
        joined(decider);
        assert_eq!(work.decisions_started(), 1);
        assert!(work.idle());
        assert_eq!(
            calls(&seam).last(),
            Some(&SCHEDULE_METHOD),
            "the last call follows the newest state"
        );
        assert_eq!(calls(&seam).len(), 2, "the stalled decision, then one more");
    }
}
