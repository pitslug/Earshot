//! The recording steps against a fake plugin: their order, the sessions they name, and the wait
//! for earlier stops.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use earshot_capture_android::{AndroidSource, Registry};
use earshot_core::capture::{AudioSource, DeviceTime};

use super::*;

/// Bounds a failing case only (a passing one never waits this long).
const GUARD: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Permissions,
    Clock,
    Start(StartArgs),
    Stop(StopArgs),
}

type Done = Box<dyn FnOnce() + Send>;

struct Inner {
    log: Mutex<Vec<Step>>,
    permissions: Mutex<Result<(), Refusal>>,
    start: Mutex<Result<(), Refusal>>,
    /// Stops' answers are held back until `release` (else answered at once).
    hold_stops: AtomicBool,
    held: Mutex<Vec<Done>>,
    /// Stops' answers are dropped unrun (a bridge that loses its task).
    drop_stops: AtomicBool,
    /// Told "permissions" when a start asks for them (the witness that the wait ended).
    watch: Mutex<Option<mpsc::Sender<&'static str>>>,
    /// Stops sent, and stops whose answer has been run (counted before it runs).
    stops_sent: AtomicUsize,
    stops_answered: AtomicUsize,
    /// For each permission request: whether every stop sent before it had been answered.
    permissions_saw_answered: Mutex<Vec<bool>>,
}

#[derive(Clone)]
struct Fake(Arc<Inner>);

impl Fake {
    fn new() -> Self {
        Self(Arc::new(Inner {
            log: Mutex::new(Vec::new()),
            permissions: Mutex::new(Ok(())),
            start: Mutex::new(Ok(())),
            hold_stops: AtomicBool::new(false),
            held: Mutex::new(Vec::new()),
            drop_stops: AtomicBool::new(false),
            watch: Mutex::new(None),
            stops_sent: AtomicUsize::new(0),
            stops_answered: AtomicUsize::new(0),
            permissions_saw_answered: Mutex::new(Vec::new()),
        }))
    }

    fn log(&self) -> Vec<Step> {
        self.0.log.lock().unwrap().clone()
    }

    fn push(&self, step: Step) {
        self.0.log.lock().unwrap().push(step);
    }

    fn release(&self) {
        let held: Vec<Done> = std::mem::take(&mut *self.0.held.lock().unwrap());
        for done in held {
            self.0.stops_answered.fetch_add(1, Ordering::SeqCst);
            done();
        }
    }
}

impl Bridge for Fake {
    fn ensure_permissions(&self) -> Result<(), Refusal> {
        self.push(Step::Permissions);
        let answered = self.0.stops_answered.load(Ordering::SeqCst)
            == self.0.stops_sent.load(Ordering::SeqCst);
        self.0
            .permissions_saw_answered
            .lock()
            .unwrap()
            .push(answered);
        if let Some(watch) = &*self.0.watch.lock().unwrap() {
            let _ = watch.send("permissions");
        }
        *self.0.permissions.lock().unwrap()
    }

    fn start(&self, args: StartArgs) -> Result<(), Refusal> {
        self.push(Step::Start(args));
        *self.0.start.lock().unwrap()
    }

    fn stop(&self, args: StopArgs, done: Done) {
        self.push(Step::Stop(args));
        self.0.stops_sent.fetch_add(1, Ordering::SeqCst);
        if self.0.drop_stops.load(Ordering::SeqCst) {
            drop(done);
        } else if self.0.hold_stops.load(Ordering::SeqCst) {
            self.0.held.lock().unwrap().push(done);
        } else {
            self.0.stops_answered.fetch_add(1, Ordering::SeqCst);
            done();
        }
    }
}

const ORIGIN: DeviceTime = DeviceTime::from_ticks(123_456_789);

fn recorder(fake: &Fake, registry: &Registry) -> Recorder<Fake> {
    let clock_log = fake.clone();
    Recorder::new(
        fake.clone(),
        registry.clone(),
        Arc::new(move || {
            clock_log.push(Step::Clock);
            Some(ORIGIN)
        }),
    )
}

fn started(fake: &Fake) -> Vec<i64> {
    fake.log()
        .into_iter()
        .filter_map(|s| match s {
            Step::Start(a) => Some(a.session),
            _ => None,
        })
        .collect()
}

fn stopped(fake: &Fake) -> Vec<i64> {
    fake.log()
        .into_iter()
        .filter_map(|s| match s {
            Step::Stop(a) => Some(a.session),
            _ => None,
        })
        .collect()
}

#[test]
fn recording_asks_permission_before_the_origin_and_starts_with_the_session() {
    let fake = Fake::new();
    let registry = Registry::new();
    let source = recorder(&fake, &registry).start().unwrap();
    let id = source.id().raw();
    assert_eq!(
        fake.log(),
        vec![
            Step::Permissions,
            Step::Clock,
            Step::Start(StartArgs {
                session: id,
                sample_rate: 48_000
            })
        ],
        "the origin is read only after the person answered the prompt"
    );
    assert_eq!(source.session().origin, ORIGIN);
    assert!(id > 0);
}

#[test]
fn recording_without_the_microphone_begins_nothing() {
    let fake = Fake::new();
    *fake.0.permissions.lock().unwrap() = Err(Refusal::PermissionDenied);
    let registry = Registry::new();
    let err = recorder(&fake, &registry).start().unwrap_err();
    assert_eq!(err, StartError::PermissionDenied);
    assert_eq!(fake.log(), vec![Step::Permissions], "no clock, no start");
    assert!(registry.begin(rate48(), ORIGIN).is_ok(), "no session left");
}

fn rate48() -> SampleRate {
    SampleRate::new(48_000).unwrap()
}

#[test]
fn recording_a_refused_start_ends_its_session_and_stops_only_that_session() {
    for (refusal, expected) in [
        (Refusal::PermissionDenied, StartError::PermissionDenied),
        (Refusal::NotAllowed, StartError::NotAllowed),
        (Refusal::Busy, StartError::Busy),
        (Refusal::Failed, StartError::Failed),
    ] {
        let fake = Fake::new();
        *fake.0.start.lock().unwrap() = Err(refusal);
        let registry = Registry::new();
        let err = recorder(&fake, &registry).start().unwrap_err();
        assert_eq!(err, expected);
        assert_eq!(
            stopped(&fake),
            started(&fake),
            "the stop names the refused session"
        );
        assert!(registry.begin(rate48(), ORIGIN).is_ok(), "no session left");
    }
}

#[test]
fn recording_each_stop_names_its_own_session() {
    let fake = Fake::new();
    let registry = Registry::new();
    let rec = recorder(&fake, &registry);
    let a: AndroidSource = rec.start().unwrap();
    // The registry holds one session: a second start while A runs is busy, and sends nothing.
    assert_eq!(rec.start().unwrap_err(), StartError::Busy);
    let mut a = a;
    a.stop();
    a.stop();
    drop(a);
    let b = rec.start().unwrap();
    drop(b);
    let starts = started(&fake);
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0], starts[1]);
    assert_eq!(stopped(&fake), starts, "one stop per session, naming it");
}

#[test]
fn recording_a_start_waits_for_the_previous_stop_to_reach_the_plugin() {
    let fake = Fake::new();
    fake.0.hold_stops.store(true, Ordering::SeqCst);
    let registry = Registry::new();
    let rec = Arc::new(recorder(&fake, &registry).with_stop_wait(GUARD));
    drop(rec.start().unwrap());
    let before = fake.log().len();
    let (tx, rx) = mpsc::channel();
    rec.watch_waits(tx.clone());
    *fake.0.watch.lock().unwrap() = Some(tx);
    // The witness: the start reports that it waits before it asks for permissions. Without the
    // wait the first word is "permissions", and the test fails at once (GUARD bounds only a
    // start that never arrives).
    let second = {
        let rec = Arc::clone(&rec);
        std::thread::spawn(move || rec.start().map(|s| s.id().raw()))
    };
    assert_eq!(
        rx.recv_timeout(GUARD),
        Ok("waiting"),
        "the start waits first"
    );
    assert_eq!(
        fake.log().len(),
        before,
        "nothing sent while the stop is pending"
    );
    fake.release();
    second.join().unwrap().unwrap();
    // The blocking itself: when the second start asked for permissions, the first start's stop
    // had been answered (without the wait it asks while the stop is still held).
    assert_eq!(
        *fake.0.permissions_saw_answered.lock().unwrap(),
        [true, true]
    );
}

#[test]
fn recording_the_wait_for_earlier_stops_is_bounded() {
    let fake = Fake::new();
    fake.0.hold_stops.store(true, Ordering::SeqCst);
    let registry = Registry::new();
    let rec = recorder(&fake, &registry).with_stop_wait(Duration::ZERO);
    drop(rec.start().unwrap());
    // The stop never answers, yet the next start goes on (the service refuses it loudly if
    // the old session still runs).
    assert!(rec.start().is_ok());
    assert_eq!(started(&fake).len(), 2);
}

#[test]
fn recording_refusal_codes_map_to_refusals() {
    assert_eq!(
        Refusal::from_code(Some(PERMISSION_DENIED)),
        Refusal::PermissionDenied
    );
    assert_eq!(Refusal::from_code(Some(NOT_ALLOWED)), Refusal::NotAllowed);
    assert_eq!(Refusal::from_code(Some(BUSY)), Refusal::Busy);
    assert_eq!(Refusal::from_code(Some(INVALID_ARGS)), Refusal::Failed);
    assert_eq!(Refusal::from_code(Some("other")), Refusal::Failed);
    assert_eq!(Refusal::from_code(None), Refusal::Failed);
}

#[test]
fn recording_args_serialise_with_the_kotlin_field_names() {
    let start = serde_json::to_value(StartArgs {
        session: 7,
        sample_rate: 48_000,
    })
    .unwrap();
    assert_eq!(
        start,
        serde_json::json!({"session": 7, "sampleRate": 48000})
    );
    let stop = serde_json::to_value(StopArgs { session: 7 }).unwrap();
    assert_eq!(stop, serde_json::json!({"session": 7}));
}

#[test]
fn recording_a_stop_that_never_answers_delays_one_start_and_is_counted() {
    let fake = Fake::new();
    fake.0.hold_stops.store(true, Ordering::SeqCst);
    let registry = Registry::new();
    let rec = recorder(&fake, &registry).with_stop_wait(Duration::ZERO);
    drop(rec.start().unwrap());
    assert_eq!(rec.stops_given_up(), 0);
    // The held answer never comes: the next start gives it up and goes on.
    drop(rec.start().unwrap());
    assert_eq!(rec.stops_given_up(), 1, "visible");
    // Each stop is given up once: the first is not counted again, only the second start's stop.
    assert!(rec.start().is_ok());
    assert_eq!(rec.stops_given_up(), 2);
    // An answer that comes late for a given-up stop changes nothing.
    fake.release();
    assert_eq!(rec.stops_given_up(), 2);
}

#[test]
fn recording_a_stop_task_dropped_unrun_still_counts_as_answered() {
    let fake = Fake::new();
    fake.0.drop_stops.store(true, Ordering::SeqCst);
    let registry = Registry::new();
    let rec = recorder(&fake, &registry).with_stop_wait(Duration::ZERO);
    drop(rec.start().unwrap());
    assert!(rec.start().is_ok());
    assert_eq!(
        rec.stops_given_up(),
        0,
        "the dropped task answered through its guard"
    );
}

#[test]
fn recording_a_confirmed_start_arms_the_first_audio_deadline() {
    // A refused start never arms (it has no source); a confirmed one does: with nothing sent,
    // a pump past the deadline on the source's own clock is the NoAudio failure. The rule and
    // its clock are tested in earshot-capture-android; here only that start arms it.
    let fake = Fake::new();
    let registry = Registry::new();
    let source = recorder(&fake, &registry).start().unwrap();
    let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let theirs = Arc::clone(&now);
    let mut source = source.with_clock(Arc::new(move || {
        Duration::from_nanos(theirs.load(Ordering::SeqCst))
    }));
    // The arming read the source's first clock; the hand clock now reads far later. What this
    // pins is that start armed at all: an unarmed source never fails, however late.
    let mut events = Vec::new();
    now.store(u64::MAX / 2, Ordering::SeqCst);
    let first = source.pump(&mut events);
    assert_eq!(
        first,
        Err(earshot_capture_android::CaptureError::NoAudio),
        "armed by the confirmed start"
    );
}

#[test]
fn recording_a_stop_sent_during_the_wait_is_given_up_when_the_wait_ends() {
    // The timed branch, on a hand clock (no real sleep): a stop pending at the start of the wait
    // keeps it waiting; a second stop is sent meanwhile; when the clock reaches the bound both
    // are still pending and are given up together. The clock counts its reads, so each step
    // waits until the waiter has read the clock again: a loop that read the real clock instead
    // would never read this one, and the test fails within the (real) bound.
    let base = std::time::Instant::now();
    let offset = Arc::new(AtomicU64::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let (theirs, counted) = (Arc::clone(&offset), Arc::clone(&reads));
    let stops = Arc::new(Stops::with_clock(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        base + Duration::from_nanos(theirs.load(Ordering::SeqCst))
    })));
    let (tx, rx) = mpsc::channel();
    stops.lock().watch = Some(tx);
    let bound = Duration::from_secs(1);
    let first = stops.sent();
    let waiter = {
        let stops = Arc::clone(&stops);
        std::thread::spawn(move || stops.wait(bound))
    };
    assert_eq!(rx.recv_timeout(GUARD), Ok("waiting"));
    let second = stops.sent();
    // Moves the clock to `at` and waits until the waiter has read it (or has ended).
    let step = |at: Duration| {
        offset.store(at.as_nanos() as u64, Ordering::SeqCst);
        let seen = reads.load(Ordering::SeqCst);
        let guard = std::time::Instant::now() + GUARD;
        while reads.load(Ordering::SeqCst) == seen && !waiter.is_finished() {
            assert!(std::time::Instant::now() < guard, "the waiter never looked");
            stops.changed.notify_all();
            std::thread::yield_now();
        }
        assert!(
            reads.load(Ordering::SeqCst) > seen,
            "the waiter read the injected clock"
        );
    };
    // Just short of the bound: the waiter has looked at the clock and keeps waiting.
    step(bound - Duration::from_millis(1));
    assert!(!waiter.is_finished(), "still waiting short of the bound");
    assert_eq!(
        stops.lock().given_up,
        0,
        "nothing given up before the bound"
    );
    // At the bound the waiter gives up both.
    step(bound);
    assert!(!waiter.join().unwrap(), "the wait ended with stops pending");
    let s = stops.lock();
    assert_eq!(s.given_up, 2, "both given up at the end of the wait");
    assert!(s.pending.is_empty());
    drop(s);
    drop((first, second));
}
#[test]
fn recording_a_late_answer_for_a_given_up_stop_leaves_a_newer_stop_pending() {
    let stops = Arc::new(Stops::default());
    let old = stops.sent();
    assert!(!stops.wait(Duration::ZERO), "given up at once");
    assert_eq!(stops.lock().given_up, 1);
    let newer = stops.sent();
    drop(old); // the given-up stop's answer comes late
    assert_eq!(
        stops.lock().pending.len(),
        1,
        "the newer stop is still pending"
    );
    drop(newer);
    assert!(stops.lock().pending.is_empty());
}
