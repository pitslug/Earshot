//! T10.9a: a device that writes no summary itself (the phone) asks its computers, against the
//! in-process relay with a fake helper (the second device, writing through a mock endpoint).
//! Every name holds `offload`.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use earshot_core::model::{MeetingRepo, RequestState, SummaryRequestRepo};
use earshot_core::summary::SummaryV1;
use earshot_llm_replay::mock::{MockResponse, MockServer};
use earshot_sync_server::{Config, LocalRelay, Relay as RelayServer};

use super::*;
use crate::meeting_queue::{MeetingQueue, SummaryHold};
use crate::offload::{
    HelperOutcome, HelperWriter, Offload, StepReport, WriterKind, waiting_for, write_for_request,
};
use crate::summary::{SummaryConfig, SummaryService};
use crate::summary_order::run::{OutcomeWord, RunState, RunView, StopAnswer, run_view};
use crate::summary_order::set_summary_order;
use crate::summary_step::SummaryResult;
use crate::sync::{
    Heard, MemoryVault, join_with_code, offer_pairing_code, set_offer_summaries,
    set_up_first_device,
};
use crate::testutil::{TempDir, meeting, services};

const SECRET: &str = "an-invented-setup-secret-for-asking-tests";

struct TestRelay {
    relay: LocalRelay,
    _dir: TempDir,
}

fn relay() -> TestRelay {
    let dir = TempDir::new("offload-asking-relay");
    let server = RelayServer::open(&Config {
        setup_secret: SECRET.into(),
        data: dir.0.join("relay"),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .unwrap();
    TestRelay {
        relay: LocalRelay::start(server).unwrap(),
        _dir: dir,
    }
}

/// A relay taken down and brought back on its address with its data.
struct Restartable {
    relay: Option<LocalRelay>,
    port: u16,
    dir: TempDir,
}

impl Restartable {
    fn of(relay: TestRelay) -> Self {
        let TestRelay { relay, _dir: dir } = relay;
        Self {
            port: relay.addr().port(),
            relay: Some(relay),
            dir,
        }
    }
    fn down(&mut self) {
        drop(self.relay.take());
    }
    /// A copy of the relay's data, taken while it is down.
    fn snapshot(&self) -> TempDir {
        let copy = TempDir::new("offload-asking-relay-copy");
        copy_tree(&self.dir.0.join("relay"), &copy.0.join("relay"));
        copy
    }
    /// The relay's data put back from `copy`, while it is down.
    fn restore(&self, copy: &TempDir) {
        let data = self.dir.0.join("relay");
        std::fs::remove_dir_all(&data).unwrap();
        copy_tree(&copy.0.join("relay"), &data);
    }
    fn up(&mut self) {
        let server = RelayServer::open(&Config {
            setup_secret: SECRET.into(),
            data: self.dir.0.join("relay"),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .unwrap();
        self.relay = Some(LocalRelay::start_on(server, self.port).unwrap());
    }
}

/// Copies the folder `from` to `to`, recursively.
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

struct Device {
    svc: Services,
    clock: Arc<earshot_core::identity::ManualClock>,
    vault: Arc<MemoryVault>,
    offload: Offload,
    _dir: TempDir,
}

impl Device {
    fn new(tag: &str) -> Self {
        let dir = TempDir::new(tag);
        let (svc, clock) = services(&dir);
        Self {
            svc,
            clock,
            vault: Arc::new(MemoryVault::default()),
            offload: Offload::new(),
            _dir: dir,
        }
    }
    fn id(&self) -> DeviceId {
        self.svc.store().device()
    }
    fn vault(&self) -> Arc<dyn SyncVault> {
        Arc::clone(&self.vault) as Arc<dyn SyncVault>
    }
    fn client(&self) -> SyncClient {
        SyncClient::new(self.svc.clone(), self.vault()).unwrap()
    }
    fn request(&self, id: EntityId) -> SummaryRequest {
        self.svc.store().summary_request(id).unwrap().unwrap()
    }
    fn requests(&self) -> Vec<SummaryRequest> {
        self.svc.store().summary_requests().unwrap()
    }
    fn live_summaries(&self, meeting: EntityId) -> usize {
        let db = self.svc.store();
        db.summaries(meeting)
            .unwrap()
            .iter()
            .filter(|s| !s.meta.deleted)
            .count()
    }
    fn step(&self, host: &dyn OffloadHost) -> StepReport {
        self.offload.step(&self.svc, &mut || None, host).unwrap()
    }
}

/// The phone (`a`, the vault's first device here) and a computer (`b`) that offers to write
/// summaries with its local model; both have sent their presence.
fn pair(relay: &TestRelay) -> (Device, Device) {
    let a = Device::new("offload-asking-phone");
    let b = Device::new("offload-asking-desk");
    set_up_first_device(&a.svc, &*a.vault, &relay.relay.url(), SECRET).unwrap();
    let offer = offer_pairing_code(&a.svc, a.vault()).unwrap();
    join_with_code(&b.svc, &*b.vault, &relay.relay.url(), offer.code()).unwrap();
    set_offer_summaries(&b.svc, true).unwrap();
    crate::sync::set_device_name(&b.svc, "Invented desk").unwrap();
    b.client().send_presence(false).unwrap();
    a.client().send_presence(false).unwrap();
    (a, b)
}

fn sync(a: &SyncClient, b: &SyncClient) {
    a.tick().unwrap();
    b.tick().unwrap();
    b.tick().unwrap();
    a.tick().unwrap();
}

fn order_of(svc: &Services, steps: Vec<OrderStep>) {
    set_summary_order(&mut svc.store(), &SummaryOrder::new(steps).unwrap(), None).unwrap();
}

fn reply(title: &str) -> MockResponse {
    let summary = SummaryV1 {
        title: title.into(),
        tldr: "The team agreed to ship on Friday.".into(),
        enhanced_notes: vec![],
        decisions: vec![],
        action_items: vec![],
        open_questions: vec![],
        topics: vec!["release".into()],
    };
    MockResponse::completion(&serde_json::to_string(&summary).unwrap(), "stop")
}

/// The helper's host: records what it is handed, continues nothing.
#[derive(Default)]
struct Helper {
    for_others: Mutex<Vec<SummaryRequest>>,
}

impl OffloadHost for Helper {
    fn continue_run(&self, _job: WriteHere) -> ContinueAnswer {
        ContinueAnswer::Settled
    }
    fn write_for(&self, request: SummaryRequest) {
        self.for_others.lock().unwrap().push(request);
    }
    fn writing(&self) -> Vec<EntityId> {
        Vec::new()
    }
    fn cancel_writing(&self, _request: EntityId) {}
}

/// The helper claims the phone's request and writes with `writer`.
fn helper_writes(
    b: &Device,
    writer: &dyn Fn(crate::keep_local::SummaryPrivacy) -> HelperWriter,
) -> HelperOutcome {
    let helper = Helper::default();
    let r = b.step(&helper);
    assert_eq!((r.claimed, r.handed), (1, 1), "{r:?}");
    let handed = helper.for_others.lock().unwrap().clone();
    write_for_request(
        &b.svc,
        &MeetingQueue::new(),
        &handed[0],
        writer,
        &CancelToken::new(),
    )
}

thread_local! {
    /// How many continuations the phone's host started on this test's thread (each runs inline,
    /// so its work is done when the step returns: a deterministic witness; per thread, so tests
    /// running at once never count each other's).
    static INLINE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn inline_runs() -> usize {
    INLINE_RUNS.with(std::cell::Cell::get)
}

fn inline(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    assert!(
        name == CONTINUE_THREAD || name == ASK_AGAIN_THREAD,
        "{name}"
    );
    INLINE_RUNS.with(|c| c.set(c.get() + 1));
    body();
    Ok(())
}

fn never(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    panic!("no continuation was expected");
}

fn phone_host(a: &Device, spawn: Spawn) -> AskingHost {
    let svc = a.svc.clone();
    AskingHost::new(
        Arc::new(move || Some(svc.clone())),
        ComputersOnly::new(a.vault(), None),
        spawn,
    )
}

// ---- the lookup's bound ----

/// The time a lookup's requests are given counts time awake only (as the bounded pass after a
/// meeting does); the wall-clock control counts a sleep and runs out.
#[test]
fn offload_asking_lookup_time_left_counts_time_awake() {
    let limit = Duration::from_secs(30);
    let hand = earshot_proc::HandClock::default();
    let left = time_left(limit, &hand.awake());
    assert_eq!(left(), limit);
    hand.advance(Duration::from_secs(10));
    assert_eq!(left(), Duration::from_secs(20));
    hand.sleep(Duration::from_secs(600));
    assert_eq!(left(), Duration::from_secs(20), "asleep does not count");
    hand.advance(Duration::from_secs(25));
    assert_eq!(left(), Duration::ZERO);
    // The control: a wall clock counts the sleep.
    let hand = earshot_proc::HandClock::default();
    let wall = time_left(limit, &hand.wall());
    hand.sleep(Duration::from_secs(600));
    assert_eq!(wall(), Duration::ZERO);
}

/// A computer step's lookup goes through the request limit: with no time left nothing is asked
/// and the computer reads unreachable; with time it is asked, and what its presence says reaches
/// the listener. The control is the unbounded lookup, which asks.
#[test]
fn offload_asking_lookup_is_bounded_by_its_limit() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let hand = earshot_proc::HandClock::default();
    let none = choose_device_within(
        &a.svc,
        a.vault(),
        b.id(),
        Duration::ZERO,
        &hand.awake(),
        None,
    );
    assert_eq!(
        none,
        OffloadChoice::HereInstead {
            device: b.id(),
            name: None,
            why: crate::offload::Unavailable::Unreachable
        }
    );
    assert!(matches!(
        crate::offload::choose_device_now(&a.svc, a.vault(), b.id()),
        OffloadChoice::Ask { .. }
    ));
    let heard: Arc<Mutex<Vec<Heard>>> = Arc::default();
    let told = Arc::clone(&heard);
    let listener: PresenceListener = Arc::new(move |h: &[Heard]| {
        told.lock().unwrap().extend_from_slice(h);
        Vec::new()
    });
    let asked = choose_device_within(
        &a.svc,
        a.vault(),
        b.id(),
        PEER_LOOKUP_LIMIT,
        &hand.awake(),
        Some(&listener),
    );
    assert_eq!(
        asked,
        OffloadChoice::Ask {
            device: b.id(),
            name: "Invented desk".into(),
            writer: WriterKind::Local
        }
    );
    let heard = heard.lock().unwrap();
    assert!(
        heard
            .iter()
            .any(|h| h.device == b.id() && h.name.as_deref() == Some("Invented desk")),
        "{heard:?}"
    );
}

// ---- no writer ----

/// The phone's writers build nothing for any writer step: no local model, endpoint or agent CLI
/// can run through this path.
#[test]
fn offload_asking_builds_no_writer() {
    let dir = TempDir::new("offload-asking-writers");
    let (svc, _) = services(&dir);
    let writers = ComputersOnly::new(Arc::new(MemoryVault::default()), None);
    for step in [
        WriterStep::Local,
        WriterStep::Endpoint,
        WriterStep::ClaudeCode,
        WriterStep::Codex,
    ] {
        assert!(
            matches!(
                writers.writer(&svc, step),
                Built::Skip(SkipReason::NotChosen)
            ),
            "{step:?}"
        );
    }
}

/// Names a writer is built by; the asking path names none (T10.10's online step is a path of its
/// own, with its own pins).
const WRITER_NAMES: &[&str] = &[
    "SettingsWriters",
    "summary_from_settings",
    "SummaryService",
    "Built::Service",
    "with_writers",
    "earshot_llm",
    "LlmClient",
    "HelperWriter",
    "local_summary",
    "PreparedSummary",
];

fn writer_names_in(text: &str) -> Vec<&'static str> {
    let code = crate::local::tests::without_test_items(text);
    WRITER_NAMES
        .iter()
        .copied()
        .filter(|n| code.contains(n))
        .collect()
}

/// The scan of this path's two files: neither names a writer. Controls: each name planted in
/// shipped code is found (after each kind of test-only item too), and the scan reads the right
/// files.
#[test]
fn offload_asking_path_names_no_settings_writer() {
    let files = [
        ("offload_asking.rs", include_str!("offload_asking.rs")),
        ("in_person_asking.rs", include_str!("in_person_asking.rs")),
    ];
    for (name, text) in files {
        assert!(
            writer_names_in(text).is_empty(),
            "{name}: {:?}",
            writer_names_in(text)
        );
    }
    assert!(files[0].1.contains("impl StepWriters for ComputersOnly"));
    assert!(files[1].1.contains("pub fn production_work_asking("));
    for planted in WRITER_NAMES {
        let line = format!("let w = {planted}::x();");
        assert_eq!(
            writer_names_in(&format!("fn f() {{\n    {line}\n}}\n")),
            [*planted]
        );
        for after in crate::local::tests::after_test_items(&line) {
            assert!(writer_names_in(&after).contains(planted), "{after}");
        }
    }
}

// ---- the order ----

/// An order with no computer step runs nothing: no request, no run record (so no run note), no
/// summary. A mixed order runs its computer steps only.
#[test]
fn offload_asking_an_order_with_no_computer_step_runs_nothing() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let m = meeting(&a.svc, "Invented standup", 61);
    let writers = ComputersOnly::new(a.vault(), None);
    // The default order (this device's local model) and an explicit one.
    for steps in [None, Some(vec![OrderStep::LOCAL])] {
        if let Some(steps) = steps {
            order_of(&a.svc, steps);
        }
        assert!(ask_computers(&a.svc, m, &writers, &CancelToken::new()).is_none());
        assert!(a.requests().is_empty());
        assert!(matches!(
            run_view(&a.svc.store(), m).unwrap(),
            RunView::None
        ));
        assert_eq!(a.live_summaries(m), 0);
    }
    // The control: with a computer step after the local model, only the computer is in the run.
    order_of(&a.svc, vec![OrderStep::LOCAL, OrderStep::Computer(b.id())]);
    let run = ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    assert!(
        matches!(run.summary, SummaryResult::Offloaded { device, .. } if device == b.id()),
        "{:?}",
        run.summary
    );
    let RunView::Waiting(record) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("waits");
    };
    assert_eq!(record.steps, vec![OrderStep::Computer(b.id())]);
    assert!(record.outcomes.is_empty(), "no writer step was recorded");
}

// ---- two devices against the relay ----

/// Asked, written on the computer, and shown on the phone: while it waits the phone's meeting
/// waits for the computer; once the summary syncs back the phone's step ends the run with the
/// computer as its writer, and the phone wrote nothing itself.
#[test]
fn offload_asking_the_phone_asks_and_the_computer_writes() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 62);
    let run = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    let SummaryResult::Offloaded {
        request,
        device,
        name,
        writer,
    } = run.summary
    else {
        panic!("{:?}", run.summary);
    };
    assert_eq!(
        (device, name.as_str(), writer),
        (b.id(), "Invented desk", Some(WriterKind::Local))
    );
    assert!(
        run.network.is_empty(),
        "the phone's own writers sent nothing"
    );
    let aid = a.id();
    assert_eq!(waiting_for(&a.svc.store(), aid, m).unwrap(), Some(b.id()));

    sync(&ca, &cb);
    let server = MockServer::start(vec![reply("Written on the desk")]).unwrap();
    let done = helper_writes(&b, &|_| {
        HelperWriter::Write(
            Box::new(
                SummaryService::new(
                    &SummaryConfig::new(server.endpoint().as_str(), "test-model"),
                    b.svc.clock.clone(),
                )
                .unwrap(),
            ),
            SummaryHold::OffThisComputer,
        )
    });
    assert!(matches!(done, HelperOutcome::Done { .. }), "{done:?}");
    sync(&cb, &ca);
    assert_eq!(a.request(request).state, RequestState::Done);
    assert_eq!(a.live_summaries(m), 1);

    let host = phone_host(&a, never);
    let r = a.step(&host);
    assert_eq!(r.written_here, 0, "{r:?}");
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.writer, Some(0), "the computer wrote it");
    assert_eq!(waiting_for(&a.svc.store(), aid, m).unwrap(), None);
}

/// Stop on the phone withdraws its request and ends the run; the computer then writes nothing
/// and the phone continues nothing.
#[test]
fn offload_asking_stop_withdraws_and_nothing_is_written() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented review", 63);
    let run = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    let SummaryResult::Offloaded { request, .. } = run.summary else {
        panic!("{:?}", run.summary);
    };
    assert_eq!(
        crate::summary_order::run::stop_waiting(&a.svc, m).unwrap(),
        StopAnswer::Stopped { device: b.id() }
    );
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
    sync(&ca, &cb);
    let helper = Helper::default();
    let r = b.step(&helper);
    assert_eq!((r.claimed, r.handed), (0, 0), "{r:?}");
    assert_eq!(b.request(request).state, RequestState::Withdrawn);
    let host = phone_host(&a, never);
    a.step(&host);
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert!(ended.stopped.is_some(), "{ended:?}");
    assert_eq!(a.live_summaries(m), 0);
    assert_eq!(b.live_summaries(m), 0);
}

/// A meeting kept on the phone is asked as any other (today's rule); a helper without a local
/// model declines, the phone's run goes on with its next step (none) and the phone writes
/// nothing.
#[test]
fn offload_asking_a_kept_local_meeting_is_declined_and_the_phone_writes_nothing() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented private", 64);
    {
        let mut db = a.svc.store();
        let clock = Arc::clone(&a.svc.clock);
        let (store, hlc) = db.parts();
        let mut row = store.meeting(m).unwrap().unwrap();
        row.summary_kept_local = true;
        row.meta.touch(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let run = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    let SummaryResult::Offloaded { request, .. } = run.summary else {
        panic!("{:?}", run.summary);
    };
    sync(&ca, &cb);
    let done = helper_writes(&b, &|privacy| {
        assert_eq!(privacy, crate::keep_local::SummaryPrivacy::KeptLocal);
        HelperWriter::Decline(reason::KEPT_LOCAL_NO_MODEL)
    });
    assert_eq!(done, HelperOutcome::Declined(reason::KEPT_LOCAL_NO_MODEL));
    sync(&cb, &ca);
    assert_eq!(a.request(request).state, RequestState::Declined);

    let before = inline_runs();
    let host = phone_host(&a, inline);
    let r = a.step(&host);
    assert_eq!(r.written_here, 1, "the run was continued: {r:?}");
    assert_eq!(inline_runs(), before + 1);
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.writer, None);
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::Declined));
    assert_eq!(a.live_summaries(m), 0, "the phone wrote nothing");
    assert_eq!(b.live_summaries(m), 0);
    assert_eq!(ended.state, RunState::Ended);
}

/// The phone is never a helper: a request addressed to it is declined, `not_offered` while it
/// offers nothing (the default) and `no_writer` from its host when it says it offers.
#[test]
fn offload_asking_a_request_addressed_to_the_phone_is_declined() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let host = phone_host(&a, never);
    for (offers, word, seed) in [
        (false, reason::NOT_OFFERED, 65),
        (true, reason::NO_WRITER, 66),
    ] {
        set_offer_summaries(&a.svc, offers).unwrap();
        let m = meeting(&b.svc, "Invented sync", seed);
        let request = crate::offload::ask(&b.svc, m, a.id()).unwrap().unwrap();
        sync(&cb, &ca);
        a.step(&host);
        sync(&ca, &cb);
        let r = b.request(request);
        assert_eq!(
            (r.state, r.reason.as_str()),
            (RequestState::Declined, word),
            "offers {offers}"
        );
        assert_eq!(a.live_summaries(m), 0);
        b.clock.advance_ms(1_000);
    }
}

/// The host refuses without waiting when the store is not open or the meeting is in use (handed
/// again at the next step), and settles a request asked before the order of writers.
#[test]
fn offload_asking_host_refuses_without_waiting_and_settles_a_legacy_request() {
    let dir = TempDir::new("offload-asking-host");
    let (svc, _) = services(&dir);
    let m = meeting(&svc, "Invented busy", 67);
    let job = |continuation| WriteHere {
        meeting: m,
        request: m,
        helper: svc.store().device(),
        why: crate::offload::HereReason::Withdrawn,
        continuation,
    };
    let order = Continuation::Order {
        word: OutcomeWord::NoReply,
    };
    let writers = ComputersOnly::new(Arc::new(MemoryVault::default()), None);
    let closed = AskingHost::new(Arc::new(|| None), writers.clone(), never);
    assert_eq!(closed.continue_run(job(order)), ContinueAnswer::Refused);
    let open = {
        let svc = svc.clone();
        AskingHost::new(Arc::new(move || Some(svc.clone())), writers, never)
    };
    assert_eq!(
        open.continue_run(job(Continuation::Legacy)),
        ContinueAnswer::Settled
    );
    let _held = svc.lease_meeting_alone(m, MeetingJob::Processing).unwrap();
    assert_eq!(open.continue_run(job(order)), ContinueAnswer::Refused);
    assert!(open.writing().is_empty());
}

/// Writers whose computer lookup is cancelled while it runs (a Stop or the app closing during a
/// lookup that can take a request's time).
struct CancelledDuringLookup {
    inner: ComputersOnly,
    cancel: CancelToken,
}

impl StepWriters for CancelledDuringLookup {
    fn writer(&self, services: &Services, step: WriterStep) -> Built {
        self.inner.writer(services, step)
    }
    fn computer(&self, services: &Services, device: DeviceId) -> OffloadChoice {
        let choice = self.inner.computer(services, device);
        self.cancel.cancel();
        choice
    }
}

/// A cancel heard during a computer step's lookup writes no request: the run ends cancelled with
/// the computer reachable (the lookup itself said ask). The control: the same run, not
/// cancelled, writes one.
#[test]
fn offload_asking_a_cancel_during_the_lookup_writes_no_request() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented standup", 68);
    let cancel = CancelToken::new();
    let writers = CancelledDuringLookup {
        inner: ComputersOnly::new(a.vault(), None),
        cancel: cancel.clone(),
    };
    let plan = RunPlan {
        writers: &writers,
        local_not_now: &|| false,
        order: None,
    };
    let order = SummaryOrder::new(vec![OrderStep::Computer(b.id())]).unwrap();
    let out = run_summary_order(&a.svc, m, RunStart::Order(order.clone()), &plan, &cancel);
    assert!(
        matches!(out.summary, SummaryResult::Cancelled),
        "{:?}",
        out.summary
    );
    assert!(a.requests().is_empty(), "no request after the cancel");
    let control = run_summary_order(
        &a.svc,
        m,
        RunStart::Order(order),
        &super::plan(&writers.inner),
        &CancelToken::new(),
    );
    assert!(
        matches!(control.summary, SummaryResult::Offloaded { .. }),
        "{:?}",
        control.summary
    );
    assert_eq!(a.requests().len(), 1);
}

/// A pending ask for a meeting that already has a run of the order asks nothing (the run is the
/// account; a second request would ask twice) and is forgotten; one for a meeting being worked on
/// here waits for a later start.
#[test]
fn offload_asking_pending_ask_of_a_meeting_with_a_run_asks_nothing() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 69);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    assert_eq!(a.requests().len(), 1);
    mark_ask_pending(&a.svc, m).unwrap();
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(
        done,
        PendingAsks {
            asked: 0,
            forgotten: 1,
            kept: 0
        }
    );
    assert_eq!(a.requests().len(), 1, "nothing asked twice");
    assert!(!ask_is_pending(&a.svc, m).unwrap());
    // A meeting being worked on here keeps its record.
    let other = meeting(&a.svc, "Invented review", 70);
    mark_ask_pending(&a.svc, other).unwrap();
    {
        let _lease = a
            .svc
            .lease_meeting_alone(other, MeetingJob::Processing)
            .unwrap();
        let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
        assert_eq!(done.kept, 1);
        assert!(ask_is_pending(&a.svc, other).unwrap());
    }
    assert_eq!(a.requests().len(), 1);
}

/// Meeting deletion sweeps a pending ask (a registry record); a record left for a meeting that
/// is gone is forgotten by start-up recovery without asking.
#[test]
fn offload_asking_pending_ask_of_a_deleted_meeting_is_swept() {
    let dir = TempDir::new("offload-asking-pending-deleted");
    let (svc, _) = services(&dir);
    let m = meeting(&svc, "Invented standup", 71);
    mark_ask_pending(&svc, m).unwrap();
    assert!(ask_is_pending(&svc, m).unwrap());
    svc.delete_meeting(m).unwrap();
    assert!(!ask_is_pending(&svc, m).unwrap(), "swept with the meeting");
    // A record written after the deletion (no meeting reads live) is forgotten.
    mark_ask_pending(&svc, m).unwrap();
    let writers = ComputersOnly::new(Arc::new(MemoryVault::default()), None);
    let done = ask_pending(&svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1);
    assert!(!ask_is_pending(&svc, m).unwrap());
}

/// Stores a current summary of `meeting` (as one written on another device and synced here).
fn store_a_summary(svc: &Services, meeting: EntityId) {
    use earshot_core::model::{Stamp, Summary};
    use rand_core::SeedableRng;
    let clock = Arc::clone(&svc.clock);
    let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(7);
    let mut db = svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    let body = SummaryV1 {
        title: "Written on the desk".into(),
        tldr: "The team agreed to ship on Friday.".into(),
        enhanced_notes: vec![],
        decisions: vec![],
        action_items: vec![],
        open_questions: vec![],
        topics: vec![],
    };
    let row = Summary::new(
        meeting,
        earshot_core::prompt::Template::General,
        None,
        body,
        &mut stamp,
    );
    store.put_summary(row).unwrap();
}

/// A pending ask for a meeting that has a summary by now (a desktop wrote it while the phone's
/// cleanup was stopped) asks nothing and is forgotten: the summary is never asked over. The
/// control: a meeting without one is asked.
#[test]
fn offload_asking_pending_ask_of_a_meeting_with_a_summary_asks_nothing() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let writers = ComputersOnly::new(a.vault(), None);
    let summarised = meeting(&a.svc, "Invented planning", 72);
    store_a_summary(&a.svc, summarised);
    mark_ask_pending(&a.svc, summarised).unwrap();
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1, "{done:?}");
    assert!(a.requests().is_empty(), "nothing asked over the summary");
    assert!(!ask_is_pending(&a.svc, summarised).unwrap());
    let plain = meeting(&a.svc, "Invented review", 73);
    mark_ask_pending(&a.svc, plain).unwrap();
    assert_eq!(
        ask_pending(&a.svc, &writers, &CancelToken::new())
            .unwrap()
            .asked,
        1
    );
    assert_eq!(a.requests().len(), 1);
}

/// Writers whose computer lookup dies (a panic standing in for the process ending inside the
/// lookup): the run's record is written, its request never is.
struct DyingLookup;

impl StepWriters for DyingLookup {
    fn writer(&self, _: &Services, _: WriterStep) -> Built {
        Built::Skip(SkipReason::NotChosen)
    }
    fn computer(&self, _: &Services, _: DeviceId) -> OffloadChoice {
        panic!("the process ended inside the lookup");
    }
}

/// A run interrupted after its record and before its request is asked again by start-up
/// recovery: its record reads running, which is no recorded end.
#[test]
fn offload_asking_a_run_that_died_before_its_request_is_asked_again() {
    use crate::summary_order::run::{RunRecord, RunState, read};
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented standup", 74);
    mark_ask_pending(&a.svc, m).unwrap();
    let order = SummaryOrder::new(vec![OrderStep::Computer(b.id())]).unwrap();
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_summary_order(
            &a.svc,
            m,
            RunStart::Order(order),
            &RunPlan {
                writers: &DyingLookup,
                local_not_now: &|| false,
                order: None,
            },
            &CancelToken::new(),
        )
    }));
    assert!(died.is_err());
    assert!(matches!(
        read(&a.svc.store(), m).unwrap(),
        RunRecord::Read(run) if run.state == RunState::Running
    ));
    assert!(a.requests().is_empty(), "the request was never written");
    let done = ask_pending(
        &a.svc,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(done.asked, 1, "{done:?}");
    assert_eq!(a.requests().len(), 1);
}

/// A run the user stopped (its request withdrawn, the run ended `stopped`) is never asked again
/// by start-up recovery.
#[test]
fn offload_asking_a_stopped_run_is_not_asked_again() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented review", 75);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    assert_eq!(
        crate::summary_order::run::stop_waiting(&a.svc, m).unwrap(),
        StopAnswer::Stopped { device: b.id() }
    );
    mark_ask_pending(&a.svc, m).unwrap();
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1, "{done:?}");
    let requests = a.requests();
    assert_eq!(requests.len(), 1, "no new request");
    assert_eq!(requests[0].state, RequestState::Withdrawn);
}

/// Start-up recovery racing a Finish's own ask: while one holds the meeting the other asks
/// nothing (refused, busy, its record kept), and once the first has asked, the second finds its
/// open request and asks nothing again. One request in all.
#[test]
fn offload_asking_two_askers_ask_once() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 76);
    let writers = ComputersOnly::new(a.vault(), None);
    mark_ask_pending(&a.svc, m).unwrap();
    {
        // The first asker holds the meeting while the second (recovery) decides.
        let _first = a
            .svc
            .lease_meeting_alone(m, MeetingJob::Processing)
            .unwrap();
        let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
        assert_eq!(done.kept, 1, "{done:?}");
        assert!(a.requests().is_empty());
        assert!(ask_is_pending(&a.svc, m).unwrap());
    }
    // The first asks; the second arrives after it.
    assert!(matches!(
        ask_computers(&a.svc, m, &writers, &CancelToken::new())
            .unwrap()
            .summary,
        SummaryResult::Offloaded { .. }
    ));
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1, "{done:?}");
    assert_eq!(a.requests().len(), 1, "asked once");
}

/// A summary that lands after the asker took the meeting and before its run starts (sync applies
/// with no lease: a desktop's re-summary arriving) is seen by the start itself: nothing is
/// asked over it. The witness stores the summary at exactly that point.
#[test]
fn offload_asking_a_summary_arriving_just_before_the_start_is_not_asked_over() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 77);
    let svc = a.svc.clone();
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let witness = Arc::clone(&fired);
    crate::summary_order::run::fault::before_once(move || {
        store_a_summary(&svc, m);
        witness.store(true, Ordering::SeqCst);
    });
    let run = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    );
    assert!(run.is_none(), "nothing asked: {:?}", run.map(|r| r.summary));
    assert!(
        fired.load(Ordering::SeqCst),
        "the summary landed just before the start"
    );
    assert!(
        a.svc.store().current_summary_id(m).unwrap().is_some(),
        "the meeting has the summary"
    );
    assert!(a.requests().is_empty(), "no request over the summary");
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::None
    ));
}

/// A death after the request was written and before the pending record was cleared: the
/// computer's decline syncs back, start-up recovery asks nothing new (the request is the run's,
/// and its hand-back owns what follows), and the phone's step then hands the run back.
#[test]
fn offload_asking_a_death_after_the_request_leaves_it_to_the_hand_back() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented review", 78);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    mark_ask_pending(&a.svc, m).unwrap();
    sync(&ca, &cb);
    assert_eq!(
        helper_writes(&b, &|_| HelperWriter::Decline(reason::FAILED)),
        HelperOutcome::Declined(reason::FAILED)
    );
    sync(&cb, &ca);
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1, "{done:?}");
    assert_eq!(a.requests().len(), 1, "nothing new asked");
    let before = inline_runs();
    a.step(&phone_host(&a, inline));
    assert_eq!(inline_runs(), before + 1, "handed back");
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::Declined));
    assert_eq!(a.requests().len(), 1);
}

/// A run that ended without a request for any reason but the user's Stop is asked again: one
/// cancelled during its lookup (the app closing mid-ask), and one whose computer could not be
/// asked. (The Stop side: `offload_asking_a_stopped_run_is_not_asked_again`.)
#[test]
fn offload_asking_a_run_ended_without_a_request_is_asked_again() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let writers = ComputersOnly::new(a.vault(), None);
    // Cancelled during the lookup.
    let m = meeting(&a.svc, "Invented standup", 79);
    let cancel = CancelToken::new();
    let dying = CancelledDuringLookup {
        inner: writers.clone(),
        cancel: cancel.clone(),
    };
    let order = SummaryOrder::new(vec![OrderStep::Computer(b.id())]).unwrap();
    let out = run_summary_order(
        &a.svc,
        m,
        RunStart::Order(order),
        &RunPlan {
            writers: &dying,
            local_not_now: &|| false,
            order: None,
        },
        &cancel,
    );
    assert!(matches!(out.summary, SummaryResult::Cancelled));
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::Ended(_)
    ));
    assert!(a.requests().is_empty());
    mark_ask_pending(&a.svc, m).unwrap();
    assert_eq!(
        ask_pending(&a.svc, &writers, &CancelToken::new())
            .unwrap()
            .asked,
        1
    );
    assert_eq!(a.requests().len(), 1, "asked again");
    // No computer could be asked (one the vault does not know): ended, no request; asked again.
    let ghost = DeviceId::from_bytes([9; 16]);
    order_of(&a.svc, vec![OrderStep::Computer(ghost)]);
    let other = meeting(&a.svc, "Invented sync", 80);
    assert!(ask_computers(&a.svc, other, &writers, &CancelToken::new()).is_some());
    assert_eq!(a.requests().len(), 1, "no request for the unknown computer");
    assert!(matches!(
        run_view(&a.svc.store(), other).unwrap(),
        RunView::Ended(_)
    ));
    let again = ask_computers(&a.svc, other, &writers, &CancelToken::new());
    assert!(again.is_some(), "asked again, not blocked by the ended run");
}

/// A run that ended with every request closed (its last step withdrawn unclaimed after seven
/// days, T10.9c, and no step left), not by the user's Stop, is asked again: a closed request is
/// no reason to stay unsummarised. (While it moves on it is not:
/// `offload_asking_recovery_asks_nothing_while_a_run_moves_on`.)
#[test]
fn offload_asking_a_run_ended_with_every_request_closed_asks_again() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented review", 81);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    // The request reaches the relay; its window starts at the step after (T10.9c).
    a.client().tick().unwrap();
    a.step(&phone_host(&a, never));
    a.clock.advance_ms(crate::offload::ASKING_LAST_STEP_OPEN_MS);
    let before = inline_runs();
    a.step(&phone_host(&a, inline));
    assert_eq!(inline_runs(), before + 1, "handed back");
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert!(ended.stopped.is_none(), "not by Stop");
    let requests = a.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].state, RequestState::Withdrawn);
    mark_ask_pending(&a.svc, m).unwrap();
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.asked, 1, "{done:?}");
    assert_eq!(a.requests().len(), 2, "asked again");
}

/// A continuation that never ran (its thread ended before writing anything, the process died):
/// after a restart the offload step hands the run back again, because the record still waits on
/// the request. Nothing else is needed for this case.
#[test]
fn offload_asking_a_continuation_that_never_ran_is_handed_back_after_a_restart() {
    fn lost(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        Ok(())
    }
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 82);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    sync(&ca, &cb);
    helper_writes(&b, &|_| HelperWriter::Decline(reason::FAILED));
    sync(&cb, &ca);
    // The hand-back's thread is lost with the process.
    let r = a.step(&phone_host(&a, lost));
    assert_eq!(r.written_here, 1);
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::Waiting(_)
    ));
    // A restart: a new process's offload step.
    let restarted = Offload::new();
    let before = inline_runs();
    restarted
        .step(&a.svc, &mut || None, &phone_host(&a, inline))
        .unwrap();
    assert_eq!(inline_runs(), before + 1, "handed back again");
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::Ended(_)
    ));
}

/// A continuation whose thread died after recording `continuing` and before anything else (its
/// next lookup): nothing hands it back (the request no longer has a run waiting on it), so
/// start-up recovery resumes it once from its own steps; a second start does nothing.
#[test]
fn offload_asking_a_dead_continuation_is_resumed_once_at_start_up() {
    use crate::summary_order::run::{RunRecord, RunState, read};
    let relay = relay();
    let (a, b) = pair(&relay);
    let (ca, cb) = (a.client(), b.client());
    let ghost = DeviceId::from_bytes([9; 16]);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(ghost)],
    );
    let m = meeting(&a.svc, "Invented standup", 83);
    let writers = ComputersOnly::new(a.vault(), None);
    ask_computers(&a.svc, m, &writers, &CancelToken::new()).unwrap();
    let request = a.requests()[0].id;
    sync(&ca, &cb);
    helper_writes(&b, &|_| HelperWriter::Decline(reason::FAILED));
    sync(&cb, &ca);
    // The continuation records `continuing`, then dies in its next lookup.
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_summary_order(
            &a.svc,
            m,
            RunStart::Continue {
                request,
                word: OutcomeWord::Declined,
            },
            &RunPlan {
                writers: &DyingLookup,
                local_not_now: &|| false,
                order: None,
            },
            &CancelToken::new(),
        )
    }));
    assert!(died.is_err());
    assert!(matches!(
        read(&a.svc.store(), m).unwrap(),
        RunRecord::Read(run) if run.state == RunState::Continuing
    ));
    // The offload step after a restart settles it: nothing else would resume it.
    let restarted = Offload::new();
    restarted
        .step(&a.svc, &mut || None, &phone_host(&a, never))
        .unwrap();
    assert!(matches!(
        read(&a.svc.store(), m).unwrap(),
        RunRecord::Read(run) if run.state == RunState::Continuing
    ));
    assert_eq!(
        resume_continuations(&a.svc, &writers, &CancelToken::new())
            .unwrap()
            .resumed,
        1
    );
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::Declined));
    assert!(ended.outcome_of(1).is_some(), "the next computer was tried");
    assert_eq!(
        resume_continuations(&a.svc, &writers, &CancelToken::new())
            .unwrap()
            .resumed,
        0,
        "once"
    );
    assert_eq!(a.requests().len(), 1);
}

/// A meeting whose run reads `continuing` with nothing running it: asked of `b`, declined, and the
/// continuation died in its next lookup (the order's second computer is one nobody knows).
fn dead_continuation(a: &Device, b: &Device, title: &str, seed: u64) -> EntityId {
    let (ca, cb) = (a.client(), b.client());
    let ghost = DeviceId::from_bytes([9; 16]);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(ghost)],
    );
    let m = meeting(&a.svc, title, seed);
    ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    let request = a
        .requests()
        .into_iter()
        .find(|r| r.meeting_id == m)
        .unwrap()
        .id;
    sync(&ca, &cb);
    helper_writes(b, &|_| HelperWriter::Decline(reason::FAILED));
    sync(&cb, &ca);
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_summary_order(
            &a.svc,
            m,
            RunStart::Continue {
                request,
                word: OutcomeWord::Declined,
            },
            &RunPlan {
                writers: &DyingLookup,
                local_not_now: &|| false,
                order: None,
            },
            &CancelToken::new(),
        )
    }));
    assert!(died.is_err());
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::Unfinished(_)
    ));
    m
}

/// The run record's stored bytes.
fn record_bytes(svc: &Services, meeting: EntityId) -> Option<Vec<u8>> {
    svc.store()
        .local_value(crate::summary_order::run::record_key(meeting).as_str())
        .unwrap()
}

/// A meeting held by another job here is left for a later start (kept), and a later call, with
/// the meeting free, resumes it.
#[test]
fn offload_asking_a_held_meeting_is_resumed_by_a_later_start() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let m = dead_continuation(&a, &b, "Invented planning", 84);
    let writers = ComputersOnly::new(a.vault(), None);
    {
        let _held = a
            .svc
            .lease_meeting_alone(m, MeetingJob::Processing)
            .unwrap();
        let done = resume_continuations(&a.svc, &writers, &CancelToken::new()).unwrap();
        assert_eq!(
            done,
            Resumed {
                resumed: 0,
                kept: 1,
                unreadable: 0
            }
        );
        assert!(matches!(
            run_view(&a.svc.store(), m).unwrap(),
            RunView::Unfinished(_)
        ));
    }
    let done = resume_continuations(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.resumed, 1, "{done:?}");
    assert!(matches!(
        run_view(&a.svc.store(), m).unwrap(),
        RunView::Ended(_)
    ));
}

/// `RunStart::Resume` goes on only with an order run that reads `continuing`: a waiting run, one
/// still running (it died before its request) and a named run reading `continuing` are settled
/// with nothing written (record bytes and requests unchanged).
#[test]
fn offload_asking_resume_ignores_waiting_running_and_named_runs() {
    use crate::summary_order::run::{RunOrigin, decode, encode};
    let relay = relay();
    let (a, b) = pair(&relay);
    let writers = ComputersOnly::new(a.vault(), None);
    let resume = |m: EntityId| {
        run_summary_order(
            &a.svc,
            m,
            RunStart::Resume,
            &super::plan(&writers),
            &CancelToken::new(),
        )
    };
    // Named, reading `continuing`: a dead continuation's record with its origin made named.
    let named = dead_continuation(&a, &b, "Invented sync", 87);
    let crate::summary_order::run::RunRecord::Read(mut run) =
        decode(record_bytes(&a.svc, named).as_deref())
    else {
        panic!("reads");
    };
    run.origin = RunOrigin::Named;
    crate::local::set(
        &mut a.svc.store(),
        &crate::summary_order::run::record_key(named),
        &encode(&run),
    )
    .unwrap();
    // Waiting.
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let waiting = meeting(&a.svc, "Invented review", 85);
    ask_computers(&a.svc, waiting, &writers, &CancelToken::new()).unwrap();
    // Running: died before its request.
    let running = meeting(&a.svc, "Invented standup", 86);
    let order = SummaryOrder::new(vec![OrderStep::Computer(b.id())]).unwrap();
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_summary_order(
            &a.svc,
            running,
            RunStart::Order(order),
            &RunPlan {
                writers: &DyingLookup,
                local_not_now: &|| false,
                order: None,
            },
            &CancelToken::new(),
        )
    }));
    assert!(died.is_err());
    let requests = a.requests().len();
    for m in [waiting, running, named] {
        let before = record_bytes(&a.svc, m);
        let out = resume(m);
        assert!(out.settled, "{m}");
        assert_eq!(record_bytes(&a.svc, m), before, "nothing written for {m}");
    }
    assert_eq!(a.requests().len(), requests, "nothing asked");
}

/// A meeting whose row does not read is counted and left; the next meeting is still resumed.
#[test]
fn offload_asking_an_unreadable_meeting_does_not_stop_the_others() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let damaged = dead_continuation(&a, &b, "Invented damaged", 88);
    let fine = dead_continuation(&a, &b, "Invented fine", 89);
    {
        let c = rusqlite::Connection::open(a.svc.data.db_path()).unwrap();
        let n = c
            .execute(
                "UPDATE meeting SET template = 'bogus' WHERE id = ?1",
                [damaged.as_uuid().as_bytes().to_vec()],
            )
            .unwrap();
        assert_eq!(n, 1);
    }
    let done = resume_continuations(
        &a.svc,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        done,
        Resumed {
            resumed: 1,
            kept: 0,
            unreadable: 1
        }
    );
    assert!(matches!(
        run_view(&a.svc.store(), fine).unwrap(),
        RunView::Ended(_)
    ));
}

// T10.9c: the phone moves on from an unclaimed computer, with these devices and relay.
#[path = "offload_asking_moves_on_tests.rs"]
mod moves_on;

// T10.10a: the phone's online service path, with these devices and relay.
#[path = "offload_online_tests.rs"]
mod online;
