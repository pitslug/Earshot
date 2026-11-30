//! T10.9c: the phone moves on from an unclaimed computer, against the in-process relay with a
//! fake helper, on the phone's hand clock (its `offload-times` readings). Every name holds
//! `offload`.
//!
//! Where each window starts: when the phone's request left its outbox (the store's sent-at, kept
//! with the outbox row since T10.9d: it reached the relay), never at the ask. When it acts: only in a step after a tick
//! that ended with no problem and pulled to the end (in these tests either the production pass,
//! or `Offload::step` after the test's own ticks).

use std::time::Duration;

use crate::offload::{
    ASKING_CLAIM_WITHIN_MS, ASKING_LAST_STEP_OPEN_MS, ASKING_PRESENCE_MAX_AGE, CLAIM_WITHIN_MS,
    STALE_AFTER_S,
};
use crate::sync::{PassOutcome, Peer, Presence, SyncHost};

use super::*;

const DAY: u64 = 24 * 60 * 60_000;

/// Whether the phone's request still waits to be sent: it has no sent-at (the store's read,
/// which gives an open request out of the outbox a reading if it has none). Valid only for an
/// open request, and it writes that first reading as a side effect, so it never shows whether
/// the send itself recorded one: `earshot-store`'s `tests/outbox_sent_at.rs` pins that.
fn queued(a: &Device, request: EntityId) -> bool {
    let now = a.svc.clock.now_unix_ms();
    a.svc
        .store()
        .summary_request_sent_at(request, now)
        .unwrap()
        .is_none()
}

/// A third device, a laptop that offers to write summaries with its local model, joined to the
/// phone's vault; it has sent its presence.
fn third(relay: &TestRelay, a: &Device) -> Device {
    let c = Device::new("offload-asking-laptop");
    let offer = offer_pairing_code(&a.svc, a.vault()).unwrap();
    join_with_code(&c.svc, &*c.vault, &relay.relay.url(), offer.code()).unwrap();
    set_offer_summaries(&c.svc, true).unwrap();
    crate::sync::set_device_name(&c.svc, "Invented laptop").unwrap();
    c.client().send_presence(false).unwrap();
    c
}

/// The phone asks its order for `m`; the request it waits on.
fn asked(a: &Device, m: EntityId) -> (EntityId, DeviceId) {
    let run = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None),
        &CancelToken::new(),
    )
    .unwrap();
    let SummaryResult::Offloaded {
        request, device, ..
    } = run.summary
    else {
        panic!("{:?}", run.summary);
    };
    (request, device)
}

/// The phone's request reaches the relay (a tick) and its step records when: its window starts
/// now.
fn reach(a: &Device, host: &dyn OffloadHost) {
    a.client().tick().unwrap();
    assert_eq!(a.step(host).withdrawn, 0);
}

/// The phone's step with the relay's presence, as its sync thread runs it.
fn step_with_peers(a: &Device, host: &dyn OffloadHost) -> StepReport {
    let client = a.client();
    a.offload
        .step(&a.svc, &mut || client.peers().ok(), host)
        .unwrap()
}

/// The phone's step while the relay says `helper`'s presence is `age_s` old.
fn step_hearing(a: &Device, host: &dyn OffloadHost, helper: DeviceId, age_s: u64) -> StepReport {
    let peers = vec![Peer {
        device: helper,
        presence: Some(presence(true, Some("local"), false, false)),
        age_s,
        online: false,
    }];
    a.offload
        .step(&a.svc, &mut || Some(peers.clone()), host)
        .unwrap()
}

fn waiting(a: &Device, m: EntityId) -> crate::summary_order::run::SummaryRun {
    match run_view(&a.svc.store(), m).unwrap() {
        RunView::Waiting(run) => run,
        other => panic!("waits: {other:?}"),
    }
}

fn ended(a: &Device, m: EntityId) -> crate::summary_order::run::SummaryRun {
    match run_view(&a.svc.store(), m).unwrap() {
        RunView::Ended(run) => run,
        other => panic!("ended: {other:?}"),
    }
}

fn open_requests(a: &Device, m: EntityId) -> Vec<SummaryRequest> {
    a.requests()
        .into_iter()
        .filter(|r| r.meeting_id == m && r.state.is_open())
        .collect()
}

/// The helper claims what it was asked; the claimed request it was handed.
fn helper_claims(b: &Device) -> SummaryRequest {
    let helper = Helper::default();
    let r = b.step(&helper);
    assert_eq!(r.claimed, 1, "{r:?}");
    helper.for_others.lock().unwrap()[0].clone()
}

/// The phone's production sync host with its offload host, for passes.
fn phone_sync(a: &Device, spawn: Spawn) -> SyncHost {
    let host = SyncHost::new(a.vault());
    host.set_offload_host(Arc::new(phone_host(a, spawn)));
    host
}

/// One offloading pass, as the phone's background run makes it.
fn pass(a: &Device, host: &SyncHost) -> PassOutcome {
    host.pass_offloading_within(
        &a.svc,
        Duration::from_secs(120),
        &earshot_proc::HandClock::default().awake(),
    )
}

fn helper_service(svc: &Services, server: &MockServer) -> HelperWriter {
    HelperWriter::Write(
        Box::new(
            SummaryService::new(
                &SummaryConfig::new(server.endpoint().as_str(), "test-model"),
                svc.clock.clone(),
            )
            .unwrap(),
        ),
        SummaryHold::OffThisComputer,
    )
}

// ---- the lookup ----

fn presence(offers: bool, writer: Option<&str>, recording: bool, gone: bool) -> Presence {
    Presence {
        v: 1,
        name: "Invented desk".into(),
        app_version: "0.0.0".into(),
        kind: crate::sync::KIND_APP.into(),
        offers_summaries: offers,
        writer_kind: writer.map(str::to_owned),
        model_place: None,
        recording,
        gone,
        pad: String::new(),
    }
}

/// The phone asks a computer that looks offline when its last presence offers summaries with a
/// writer and is at most `ASKING_PRESENCE_MAX_AGE` old (an asleep computer is the normal case),
/// not reading its old recording flag; an older presence is not offering. The desktop's
/// [`decide`] moves on from every offline computer (its control). An online computer is decided
/// as the desktop decides, and a computer whose presence does not read is not asked.
#[test]
fn offload_asking_decides_to_ask_a_computer_that_looks_offline() {
    let desk = DeviceId::from_bytes([3; 16]);
    let max = ASKING_PRESENCE_MAX_AGE.as_secs();
    let peer = |presence: Option<Presence>, online: bool, age_s: u64| Peer {
        device: desk,
        presence,
        age_s,
        online,
    };
    let offering = |recording, gone| Some(presence(true, Some("local"), recording, gone));
    let ask = OffloadChoice::Ask {
        device: desk,
        name: "Invented desk".into(),
        writer: WriterKind::Local,
    };
    let not = |why| OffloadChoice::HereInstead {
        device: desk,
        name: Some("Invented desk".into()),
        why,
    };
    let unnamed = OffloadChoice::HereInstead {
        device: desk,
        name: None,
        why: crate::offload::Unavailable::Offline,
    };
    use crate::offload::Unavailable::{NoWriter, NotOffering, Offline, Recording};
    for (peers, phone, desktop) in [
        // Offline, offering: the phone asks; the desktop moves on.
        (
            vec![peer(offering(false, true), false, 3_600)],
            ask.clone(),
            not(Offline),
        ),
        // Offline with an old recording flag: still asked.
        (
            vec![peer(offering(true, false), false, 3_600)],
            ask.clone(),
            not(Offline),
        ),
        // The presence age bound, both sides.
        (
            vec![peer(offering(false, true), false, max)],
            ask.clone(),
            not(Offline),
        ),
        (
            vec![peer(offering(false, true), false, max + 1)],
            not(NotOffering),
            not(Offline),
        ),
        // Offline and not offering, or with no writer: not asked.
        (
            vec![peer(Some(presence(false, None, false, true)), false, 3_600)],
            not(NotOffering),
            not(Offline),
        ),
        (
            vec![peer(Some(presence(true, None, false, true)), false, 3_600)],
            not(NoWriter),
            not(Offline),
        ),
        // Online: as the desktop decides.
        (
            vec![peer(offering(false, false), true, 1)],
            ask.clone(),
            ask.clone(),
        ),
        (
            vec![peer(offering(true, false), true, 1)],
            not(Recording),
            not(Recording),
        ),
        // No presence that reads, or not listed at all: not asked.
        (
            vec![peer(None, false, 3_600)],
            unnamed.clone(),
            unnamed.clone(),
        ),
        (vec![], unnamed.clone(), unnamed.clone()),
    ] {
        assert_eq!(decide_asking(desk, &peers), phone, "{peers:?}");
        assert_eq!(
            decide(Some(desk), Some(&peers), false),
            desktop,
            "{peers:?}"
        );
    }
}

/// Through the relay: a computer that said it is going away (asleep) is asked by the phone, and
/// the desktop's lookup of the same computer moves on (the control).
#[test]
fn offload_asking_a_computer_gone_to_sleep_is_asked() {
    let relay = relay();
    let (a, b) = pair(&relay);
    b.client().send_presence(true).unwrap();
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented handover", 91);
    let (request, device) = asked(&a, m);
    assert_eq!(device, b.id());
    assert_eq!(a.request(request).state, RequestState::Requested);
    assert!(matches!(
        crate::offload::choose_device_now(&a.svc, a.vault(), b.id()),
        OffloadChoice::HereInstead {
            why: crate::offload::Unavailable::Offline,
            ..
        }
    ));
}

// ---- the ten minutes ----

/// A computer step that is not the last leaves its request open for ten minutes from when it
/// reached the relay (past the desktop's 90 s), then withdraws it and asks the next computer;
/// the run records the first as `no reply`. The next computer claims its own request.
#[test]
fn offload_asking_an_unclaimed_computer_is_left_after_ten_minutes_for_the_next() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented handover", 92);
    let (first, device) = asked(&a, m);
    assert_eq!(device, b.id());
    let host = phone_host(&a, inline);
    reach(&a, &host);
    // Past the desktop's 90 s, and up to the last moment of the ten minutes: still open.
    a.clock.advance_ms(CLAIM_WITHIN_MS + 1);
    assert_eq!(a.step(&host).withdrawn, 0);
    a.clock
        .advance_ms(ASKING_CLAIM_WITHIN_MS - CLAIM_WITHIN_MS - 2);
    assert_eq!(a.step(&host).withdrawn, 0);
    assert_eq!(a.request(first).state, RequestState::Requested);
    assert_eq!(waiting(&a, m).waiting_on, Some(first));
    // Ten minutes: withdrawn, and the run goes on to the laptop.
    a.clock.advance_ms(1);
    let before = inline_runs();
    let r = a.step(&host);
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    assert_eq!(inline_runs(), before + 1);
    assert_eq!(a.request(first).state, RequestState::Withdrawn);
    let open = open_requests(&a, m);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].target_device, c.id());
    let run = waiting(&a, m);
    assert_eq!(run.waiting_on, Some(open[0].id));
    assert_eq!(run.outcome_of(0), Some(OutcomeWord::NoReply));
    // The laptop hears of it and claims it; the desk never does.
    sync(&a.client(), &c.client());
    helper_claims(&c);
    sync(&a.client(), &b.client());
    assert_eq!(b.step(&Helper::default()).claimed, 0);
    assert_eq!(a.live_summaries(m), 0, "the phone wrote nothing");
}

/// A claim made inside the ten minutes is never timed out by them (nor by the last step's seven
/// days): with the helper's presence current the request stays claimed and the run waits.
#[test]
fn offload_asking_a_claim_inside_ten_minutes_is_never_timed_out() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented review", 93);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, never);
    reach(&a, &host);
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 60_000);
    assert_eq!(a.step(&host).withdrawn, 0);
    let (ca, cb) = (a.client(), b.client());
    sync(&ca, &cb);
    helper_claims(&b);
    b.client().send_presence(false).unwrap();
    sync(&cb, &ca);
    assert_eq!(a.request(request).state, RequestState::Claimed);
    for advance in [60_001, ASKING_LAST_STEP_OPEN_MS] {
        a.clock.advance_ms(advance);
        let r = step_with_peers(&a, &host);
        assert_eq!(r.withdrawn, 0, "{r:?}");
        assert_eq!(a.request(request).state, RequestState::Claimed);
        assert_eq!(waiting(&a, m).waiting_on, Some(request));
    }
}

/// A claimed earlier step whose helper goes quiet is withdrawn by the 5-minute stale-helper
/// rule (ruling 1), and the run moves on to the next computer; up to the bound it is kept.
#[test]
fn offload_asking_a_claimed_earlier_step_gone_quiet_is_withdrawn_at_five_minutes() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented review", 103);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, inline);
    reach(&a, &host);
    let (ca, cb) = (a.client(), b.client());
    sync(&ca, &cb);
    helper_claims(&b);
    sync(&cb, &ca);
    assert_eq!(
        step_hearing(&a, &host, b.id(), STALE_AFTER_S - 1).withdrawn,
        0
    );
    assert_eq!(a.request(request).state, RequestState::Claimed);
    let r = step_hearing(&a, &host, b.id(), STALE_AFTER_S);
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    let open = open_requests(&a, m);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].target_device, c.id(), "moved on to the laptop");
}

/// An earlier-step computer withdrawn as stale that wakes and writes anyway: the laptop asked
/// next writes too, and rule 7.2 leaves exactly one live summary everywhere.
#[test]
fn offload_asking_a_withdrawn_computer_that_writes_anyway_leaves_one_summary() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented review", 104);
    asked(&a, m);
    let host = phone_host(&a, inline);
    reach(&a, &host);
    let (ca, cb, cc) = (a.client(), b.client(), c.client());
    sync(&ca, &cb);
    let handed = helper_claims(&b);
    sync(&cb, &ca);
    assert_eq!(step_hearing(&a, &host, b.id(), STALE_AFTER_S).withdrawn, 1);
    // The desk wakes and writes before it hears of the withdrawal.
    let desk_server = MockServer::start(vec![reply("Written on the desk")]).unwrap();
    let done = write_for_request(
        &b.svc,
        &MeetingQueue::new(),
        &handed,
        &|_| helper_service(&b.svc, &desk_server),
        &CancelToken::new(),
    );
    assert!(matches!(done, HelperOutcome::Done { .. }), "{done:?}");
    assert_eq!(b.live_summaries(m), 1);
    // The laptop, asked next, writes too.
    sync(&ca, &cc);
    let laptop_handed = helper_claims(&c);
    let laptop_server = MockServer::start(vec![reply("Written on the laptop")]).unwrap();
    let done = write_for_request(
        &c.svc,
        &MeetingQueue::new(),
        &laptop_handed,
        &|_| helper_service(&c.svc, &laptop_server),
        &CancelToken::new(),
    );
    assert!(matches!(done, HelperOutcome::Done { .. }), "{done:?}");
    for _ in 0..2 {
        sync(&cb, &ca);
        sync(&cc, &ca);
        sync(&ca, &cb);
        sync(&ca, &cc);
    }
    for (name, dev) in [("phone", &a), ("desk", &b), ("laptop", &c)] {
        assert_eq!(dev.live_summaries(m), 1, "{name}: one summary");
    }
}

// ---- the last step ----

/// The run's last step (a computer) stays open past the ten minutes and up to the last moment of
/// seven days from when its request reached the relay; then it is withdrawn and the run ends
/// with no summary (no writer, `no reply`, not stopped).
#[test]
fn offload_asking_the_last_computer_stays_open_seven_days_then_no_summary() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 94);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, inline);
    reach(&a, &host);
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS + 1);
    assert_eq!(a.step(&host).withdrawn, 0, "past ten minutes: open");
    a.clock
        .advance_ms(ASKING_LAST_STEP_OPEN_MS - ASKING_CLAIM_WITHIN_MS - 2);
    assert_eq!(a.step(&host).withdrawn, 0, "the last moment: open");
    assert_eq!(a.request(request).state, RequestState::Requested);
    assert_eq!(waiting(&a, m).waiting_on, Some(request));
    a.clock.advance_ms(1);
    let before = inline_runs();
    let r = a.step(&host);
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    assert_eq!(inline_runs(), before + 1);
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
    let run = ended(&a, m);
    assert_eq!((run.writer, run.stopped), (None, None));
    assert_eq!(run.outcome_of(0), Some(OutcomeWord::NoReply));
    assert!(open_requests(&a, m).is_empty());
    assert_eq!(a.live_summaries(m), 0);
}

/// Ruling 1: a last step claimed on day six whose helper then goes quiet is held to day seven
/// from when the request reached the relay (not reset by the claim, whatever the presence
/// says), then withdrawn, and the run ends with no summary. (The earlier step's control is
/// `offload_asking_a_claimed_earlier_step_gone_quiet_is_withdrawn_at_five_minutes`.)
#[test]
fn offload_asking_a_claimed_last_step_gone_quiet_is_held_to_day_seven() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented retro", 95);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, inline);
    let (ca, cb) = (a.client(), b.client());
    reach(&a, &host);
    // The desk is asleep until day six, then claims.
    a.clock.advance_ms(6 * DAY);
    assert_eq!(a.step(&host).withdrawn, 0);
    cb.tick().unwrap();
    helper_claims(&b);
    cb.tick().unwrap();
    ca.tick().unwrap();
    assert_eq!(a.request(request).state, RequestState::Claimed);
    // Quiet for far longer than five minutes: held up to the last moment of day seven.
    a.clock.advance_ms(DAY - 1);
    assert_eq!(
        step_hearing(&a, &host, b.id(), 10 * STALE_AFTER_S).withdrawn,
        0
    );
    assert_eq!(a.request(request).state, RequestState::Claimed);
    a.clock.advance_ms(1);
    let r = step_hearing(&a, &host, b.id(), 10 * STALE_AFTER_S);
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    let run = ended(&a, m);
    assert_eq!((run.writer, run.stopped), (None, None));
    assert_eq!(run.outcome_of(0), Some(OutcomeWord::NoReply));
}

/// The review's first finding: a kept-local meeting's implicit local step is no step the phone
/// can run, so its computer is still the last step and gets the seven days, not ten minutes.
#[test]
fn offload_asking_a_kept_local_meetings_computer_is_the_last_step() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented private", 105);
    {
        let mut db = a.svc.store();
        let clock = Arc::clone(&a.svc.clock);
        let (store, hlc) = db.parts();
        let mut row = store.meeting(m).unwrap().unwrap();
        row.summary_kept_local = true;
        row.meta.touch(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let (request, _) = asked(&a, m);
    assert!(
        waiting(&a, m).steps.contains(&OrderStep::LOCAL),
        "the implicit local step"
    );
    let host = phone_host(&a, inline);
    reach(&a, &host);
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS + 1);
    assert_eq!(a.step(&host).withdrawn, 0, "held past ten minutes");
    a.clock
        .advance_ms(ASKING_LAST_STEP_OPEN_MS - ASKING_CLAIM_WITHIN_MS - 1);
    assert_eq!(a.step(&host).withdrawn, 1, "seven days");
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
}

// ---- offline ----

/// Ruling 2: the relay is down for longer than ten minutes, then back up; the computer still gets
/// its full ten minutes, counted from when the request reached the relay. Through the phone's
/// production pass (its tick, step and ask-again).
#[test]
fn offload_asking_time_offline_never_uses_up_a_window() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented handover", 106);
    let (first, _) = asked(&a, m);
    let host = phone_sync(&a, inline);
    let mut relay = Restartable::of(relay);
    relay.down();
    a.clock.advance_ms(2 * ASKING_CLAIM_WITHIN_MS);
    let _ = pass(&a, &host);
    assert!(queued(&a, first));
    assert_eq!(a.request(first).state, RequestState::Requested);
    relay.up();
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    assert!(!queued(&a, first));
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 1);
    let _ = pass(&a, &host);
    assert_eq!(
        a.request(first).state,
        RequestState::Requested,
        "full window"
    );
    a.clock.advance_ms(1);
    let _ = pass(&a, &host);
    assert_eq!(a.request(first).state, RequestState::Withdrawn);
    let open = open_requests(&a, m);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].target_device, c.id());
}

/// The review's second finding: a claim made while the phone was offline is seen and kept. The
/// phone's window ran out while it could not reach the relay, but a pass whose tick failed never
/// acts on a window; the next pass pulls the claim first.
#[test]
fn offload_asking_a_claim_made_while_the_phone_was_offline_is_kept() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented review", 107);
    let (request, _) = asked(&a, m);
    let host = phone_sync(&a, inline);
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    // The desk claims; then the phone loses the relay for longer than its window.
    let cb = b.client();
    cb.tick().unwrap();
    helper_claims(&b);
    b.client().send_presence(false).unwrap();
    cb.tick().unwrap();
    let mut relay = Restartable::of(relay);
    relay.down();
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS + 1);
    let _ = pass(&a, &host);
    assert_eq!(
        a.request(request).state,
        RequestState::Requested,
        "a failed tick acted on no window"
    );
    relay.up();
    b.client().send_presence(false).unwrap();
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    assert_eq!(
        a.request(request).state,
        RequestState::Claimed,
        "seen, kept"
    );
    assert_eq!(waiting(&a, m).waiting_on, Some(request));
}

/// Ruling 2: a relay that cannot be reached when the ask is made neither ends the run nor moves
/// it on: nothing is asked, the meeting's ask stays pending, and the next pass whose tick
/// reaches the relay asks again.
#[test]
fn offload_asking_an_unreachable_relay_at_ask_time_asks_again_at_the_next_pass() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented standup", 108);
    mark_ask_pending(&a.svc, m).unwrap();
    let hand = earshot_proc::HandClock::default();
    let offline = ComputersOnly::new(a.vault(), None).bounded_by(Duration::ZERO, hand.awake());
    let done = ask_pending(&a.svc, &offline, &CancelToken::new()).unwrap();
    assert_eq!(done.kept, 1, "{done:?}");
    assert!(ask_is_pending(&a.svc, m).unwrap());
    assert!(a.requests().is_empty(), "nothing asked");
    let run = ended(&a, m);
    assert!(run.outcomes.is_empty(), "no step moved on: {run:?}");
    // The next pass reaches the relay and asks the first computer.
    let host = phone_sync(&a, inline);
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    let open = open_requests(&a, m);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].target_device, b.id());
    assert!(!ask_is_pending(&a.svc, m).unwrap());
}

/// The desktop's rule is unchanged: writers that do not hold when offline (every writer but the
/// phone's) move on from an unreachable relay with `offline`; the phone's writers hold (the
/// control).
#[test]
fn offload_asking_only_the_phones_writers_hold_when_offline() {
    struct Unreachable;
    impl StepWriters for Unreachable {
        fn writer(&self, _: &Services, _: WriterStep) -> Built {
            Built::Skip(SkipReason::NotChosen)
        }
        fn computer(&self, _: &Services, device: DeviceId) -> OffloadChoice {
            OffloadChoice::HereInstead {
                device,
                name: None,
                why: crate::offload::Unavailable::Unreachable,
            }
        }
    }
    let dir = TempDir::new("offload-asking-offline-desktop");
    let (svc, _) = services(&dir);
    let desk = DeviceId::from_bytes([5; 16]);
    let order = SummaryOrder::new(vec![OrderStep::Computer(desk)]).unwrap();
    let run = |m, writers: &dyn StepWriters| {
        run_summary_order(
            &svc,
            m,
            RunStart::Order(order.clone()),
            &RunPlan {
                writers,
                local_not_now: &|| false,
                order: None,
            },
            &CancelToken::new(),
        )
    };
    let desktop = run(meeting(&svc, "Invented sync", 109), &Unreachable);
    assert!(!desktop.not_reached);
    assert_eq!(
        desktop.steps[0].result,
        crate::summary_order::run::StepResult::Moved(OutcomeWord::Offline)
    );
    let hand = earshot_proc::HandClock::default();
    let phone = ComputersOnly::new(Arc::new(MemoryVault::default()), None)
        .bounded_by(Duration::ZERO, hand.awake());
    // Sync is off on this store: the phone moves on too (nothing could ever reach the relay).
    let off = run(meeting(&svc, "Invented sync", 110), &phone);
    assert!(!off.not_reached);
    // With sync set up and the relay out of reach, the phone holds.
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented sync", 111);
    let held = ask_computers(
        &a.svc,
        m,
        &ComputersOnly::new(a.vault(), None).bounded_by(Duration::ZERO, hand.awake()),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(held.not_reached);
    assert_eq!(
        held.steps[0].result,
        crate::summary_order::run::StepResult::NotTried
    );
}

// ---- Stop ----

/// The user's Stop withdraws at any point: inside the first ten minutes, after moving on to the
/// next computer, on day six of the last step, and once claimed. The run ends stopped, and no
/// later step of the phone continues it.
#[test]
fn offload_asking_stop_withdraws_at_any_point() {
    #[derive(Debug, Clone, Copy)]
    enum When {
        FirstTenMinutes,
        AfterMovingOn,
        LastStepDaySix,
        Claimed,
    }
    for (seed, when) in [
        (96, When::FirstTenMinutes),
        (97, When::AfterMovingOn),
        (98, When::LastStepDaySix),
        (99, When::Claimed),
    ] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = third(&relay, &a);
        match when {
            When::FirstTenMinutes | When::AfterMovingOn => order_of(
                &a.svc,
                vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
            ),
            When::LastStepDaySix | When::Claimed => {
                order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
            }
        }
        let m = meeting(&a.svc, "Invented sync", seed);
        asked(&a, m);
        reach(&a, &phone_host(&a, never));
        let expected = match when {
            When::FirstTenMinutes => {
                a.clock.advance_ms(5 * 60_000);
                assert_eq!(a.step(&phone_host(&a, never)).withdrawn, 0);
                b.id()
            }
            When::AfterMovingOn => {
                a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS);
                assert_eq!(a.step(&phone_host(&a, inline)).withdrawn, 1);
                c.id()
            }
            When::LastStepDaySix => {
                a.clock.advance_ms(6 * DAY);
                assert_eq!(a.step(&phone_host(&a, never)).withdrawn, 0);
                b.id()
            }
            When::Claimed => {
                let (ca, cb) = (a.client(), b.client());
                sync(&ca, &cb);
                helper_claims(&b);
                sync(&cb, &ca);
                b.id()
            }
        };
        let open = open_requests(&a, m);
        assert_eq!(open.len(), 1, "{when:?}: {open:?}");
        assert_eq!(
            crate::summary_order::run::stop_waiting(&a.svc, m).unwrap(),
            StopAnswer::Stopped { device: expected },
            "{when:?}"
        );
        assert!(open_requests(&a, m).is_empty(), "{when:?}");
        assert_eq!(a.request(open[0].id).state, RequestState::Withdrawn);
        let requests = a.requests().len();
        // Past every window: the phone's step continues nothing and asks nothing more.
        a.clock.advance_ms(ASKING_LAST_STEP_OPEN_MS + 1);
        a.step(&phone_host(&a, never));
        let run = ended(&a, m);
        assert_eq!(run.stopped, Some(open[0].id), "{when:?}");
        assert_eq!(a.requests().len(), requests, "{when:?}");
        assert_eq!(a.live_summaries(m), 0, "{when:?}");
    }
}

// ---- the desktop ----

/// Only a device that writes no summary itself waits past the desktop's 90 s: on the same
/// request, the phone's host leaves it open, and a host that writes its own summaries (the
/// desktop's rule, [`OffloadHost::writes_no_summary_itself`] left at its default) withdraws it.
#[test]
fn offload_asking_only_a_device_that_writes_nothing_waits_past_ninety_seconds() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented standup", 100);
    let (request, _) = asked(&a, m);
    assert!(phone_host(&a, never).writes_no_summary_itself());
    assert!(!Helper::default().writes_no_summary_itself());
    reach(&a, &phone_host(&a, never));
    a.clock.advance_ms(CLAIM_WITHIN_MS);
    assert_eq!(a.step(&phone_host(&a, never)).withdrawn, 0);
    assert_eq!(a.request(request).state, RequestState::Requested);
    let r = a.step(&Helper::default());
    assert_eq!(r.withdrawn, 1, "the desktop's 90 s: {r:?}");
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
}

// ---- recovery ----

/// While a run moves on (its request withdrawn on time and handed back, the continuation not yet
/// run: the process died here), start-up recovery asks nothing: the record still waits, which
/// T10.9a's settled rule reads as asked. The next step hands it back again and the next computer
/// is asked, once.
#[test]
fn offload_asking_recovery_asks_nothing_while_a_run_moves_on() {
    fn lost(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        Ok(())
    }
    let relay = relay();
    let (a, b) = pair(&relay);
    let c = third(&relay, &a);
    order_of(
        &a.svc,
        vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
    );
    let m = meeting(&a.svc, "Invented handover", 101);
    let (first, _) = asked(&a, m);
    reach(&a, &phone_host(&a, never));
    a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS);
    let r = a.step(&phone_host(&a, lost));
    assert_eq!((r.withdrawn, r.written_here), (1, 1), "{r:?}");
    assert_eq!(a.request(first).state, RequestState::Withdrawn);
    assert_eq!(waiting(&a, m).waiting_on, Some(first), "mid-move");
    // Recovery: nothing asked.
    let writers = ComputersOnly::new(a.vault(), None);
    assert!(ask_computers(&a.svc, m, &writers, &CancelToken::new()).is_none());
    mark_ask_pending(&a.svc, m).unwrap();
    let done = ask_pending(&a.svc, &writers, &CancelToken::new()).unwrap();
    assert_eq!(done.forgotten, 1, "{done:?}");
    assert_eq!(a.requests().len(), 1, "nothing asked");
    // A restart's step hands it back again: the laptop is asked.
    let before = inline_runs();
    Offload::new()
        .step(&a.svc, &mut || None, &phone_host(&a, inline))
        .unwrap();
    assert_eq!(inline_runs(), before + 1);
    let open = open_requests(&a, m);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].target_device, c.id());
    assert_eq!(a.requests().len(), 2);
}

// ---- the review of the rulings ----

/// The phone's writers with every lookup out of time: the relay cannot be reached.
fn offline_writers(a: &Device, hand: &earshot_proc::HandClock) -> ComputersOnly {
    ComputersOnly::new(a.vault(), None).bounded_by(Duration::ZERO, hand.awake())
}

/// The blocking finding: a continuation whose thread died with the process, resumed at a start
/// with no network, ends where it could not reach anyone and keeps its ask pending (written with
/// that end); back online, the next pass asks once, and a later pass asks nothing more.
#[test]
fn offload_asking_a_dead_continuation_resumed_offline_is_asked_once_back_online() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let m = dead_continuation(&a, &b, "Invented standup", 114);
    assert!(!ask_is_pending(&a.svc, m).unwrap(), "no pending ask");
    let hand = earshot_proc::HandClock::default();
    let done =
        resume_continuations(&a.svc, &offline_writers(&a, &hand), &CancelToken::new()).unwrap();
    assert_eq!(done.resumed, 1, "{done:?}");
    let run = ended(&a, m);
    assert_eq!((run.writer, run.stopped), (None, None));
    assert!(ask_is_pending(&a.svc, m).unwrap(), "pending with its end");
    let before = a.requests().len();
    let host = phone_sync(&a, inline);
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    assert_eq!(a.requests().len(), before + 1, "asked once");
    assert_eq!(open_requests(&a, m)[0].target_device, b.id());
    assert!(!ask_is_pending(&a.svc, m).unwrap());
    assert!(matches!(pass(&a, &host), PassOutcome::Done(Ok(()))));
    assert_eq!(a.requests().len(), before + 1, "and only once");
}

/// The crash point between the two old writes: a fault after the run's end is written and
/// before its pending ask rolls both back, so the record is as it was (continuing, resumed by
/// the next start) and nothing is half done; without the fault both are written.
#[test]
fn offload_asking_a_fault_between_the_end_and_the_pending_ask_writes_neither() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let m = dead_continuation(&a, &b, "Invented planning", 115);
    let hand = earshot_proc::HandClock::default();
    crate::summary_order::run::fault::fail_not_reached();
    resume_continuations(&a.svc, &offline_writers(&a, &hand), &CancelToken::new()).unwrap();
    assert!(
        matches!(run_view(&a.svc.store(), m).unwrap(), RunView::Unfinished(_)),
        "still continuing"
    );
    assert!(!ask_is_pending(&a.svc, m).unwrap());
    // The next start resumes it; with no fault both are written.
    resume_continuations(&a.svc, &offline_writers(&a, &hand), &CancelToken::new()).unwrap();
    ended(&a, m);
    assert!(ask_is_pending(&a.svc, m).unwrap());
}

/// The third advisory: a vault reset queues the request again; its window starts again once it
/// is back at the relay, never from the old reading. The control: the same timeline without the
/// reset withdraws.
#[test]
fn offload_asking_a_request_queued_again_starts_its_window_again() {
    for reset in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = third(&relay, &a);
        order_of(
            &a.svc,
            vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
        );
        let m = meeting(&a.svc, "Invented handover", 116);
        let (request, _) = asked(&a, m);
        let host = phone_host(&a, inline);
        reach(&a, &host);
        a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 60_000);
        if reset {
            {
                let clock = Arc::clone(&a.svc.clock);
                let mut db = a.svc.store();
                let (store, hlc) = db.parts();
                store.queue_everything(hlc, &*clock).unwrap();
            }
            assert!(queued(&a, request));
            a.step(&host);
            reach(&a, &host);
        }
        a.clock.advance_ms(2 * 60_000);
        let r = a.step(&host);
        assert_eq!(r.withdrawn, usize::from(!reset), "reset {reset}: {r:?}");
    }
}

// ---- the second re-review ----

/// The first advisory: the check of the relay after an online step failed is given no more than
/// what is left of that step's time. With none left it asks nothing and finds nothing (not
/// offline); against a relay that takes connections and never answers it returns within the
/// step's bound, far inside the lookup's own 30 s. The control: with no bound of its own, the
/// relay down reads as unreachable.
#[test]
fn offload_asking_the_relay_check_is_bounded_by_the_steps_time() {
    let relay = relay();
    let (a, _b) = pair(&relay);
    let writers = ComputersOnly::new(a.vault(), None);
    let mut relay = Restartable::of(relay);
    relay.down();
    assert!(writers.relay_unreachable(&a.svc, None), "the control");
    assert!(!writers.relay_unreachable(&a.svc, Some(Duration::ZERO)));
    // A relay that accepts connections and never answers.
    let silent = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, relay.port)).unwrap();
    let begun = std::time::Instant::now();
    assert!(writers.relay_unreachable(&a.svc, Some(Duration::from_millis(300))));
    let took = begun.elapsed();
    // At least most of the step's bound: the request was really waiting on the silent relay
    // (a refusal would come back at once and prove nothing about the bound).
    assert!(
        took >= Duration::from_millis(250),
        "waited on the relay: {took:?}"
    );
    assert!(
        took < PEER_LOOKUP_LIMIT / 2,
        "bounded by the step: {took:?}"
    );
    drop(silent);
}

/// The second advisory: only an unreachable relay is offline. A phone the relay no longer knows
/// (removed on another device) is online with sync broken: the check says not offline, so an
/// endpoint that cannot be reached is a writer failure that moves on. The control: the relay
/// down reads as offline.
#[test]
fn offload_asking_only_an_unreachable_relay_counts_as_offline() {
    let relay = relay();
    let (a, b) = pair(&relay);
    let writers = ComputersOnly::new(a.vault(), None);
    crate::sync::remove_other_device(&b.svc, b.vault(), a.id()).unwrap();
    assert!(matches!(
        a.client().peers(),
        Err(crate::sync::SyncProblem::UnknownDevice)
    ));
    assert!(
        !writers.relay_unreachable(&a.svc, None),
        "removed: not offline"
    );
    let mut relay = Restartable::of(relay);
    relay.down();
    assert!(writers.relay_unreachable(&a.svc, None), "down: offline");
}

/// The third advisory: a vault reset whose rows are sent again before any offload step sees the
/// request queued (two ticks, no step between) still starts the request's window again, because
/// the reset forgets the readings itself. The control: the same timeline without the reset
/// withdraws.
#[test]
fn offload_asking_a_reset_sent_again_at_once_starts_the_window_again() {
    for reset in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = third(&relay, &a);
        order_of(
            &a.svc,
            vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
        );
        let mut relay = Restartable::of(relay);
        relay.down();
        let saved = relay.snapshot();
        relay.up();
        let m = meeting(&a.svc, "Invented handover", 119);
        let (request, _) = asked(&a, m);
        let host = phone_host(&a, inline);
        reach(&a, &host);
        a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 60_000);
        if reset {
            // The relay comes back from a copy taken before the request: this device's next
            // tick finds the vault reset and queues everything, and the tick after sends it.
            relay.down();
            relay.restore(&saved);
            relay.up();
            a.client().tick().unwrap();
            a.client().tick().unwrap();
            assert!(!queued(&a, request));
        }
        a.clock.advance_ms(2 * 60_000);
        let r = a.step(&host);
        assert_eq!(r.withdrawn, usize::from(!reset), "reset {reset}: {r:?}");
    }
}

// ---- T10.9d: the sent-at kept with the outbox row ----

/// The phone's host, with a vault reset run inside the step: on the `reset_on`th time the step
/// asks whether this device writes no summary itself (each Requested request asks once, in
/// creation order), a tick's reset queues every row again, as the sync thread's tick can while
/// a screen step runs.
struct ResetInside<'h> {
    inner: &'h AskingHost,
    svc: Services,
    asked: std::sync::atomic::AtomicUsize,
    reset_on: usize,
}

impl OffloadHost for ResetInside<'_> {
    fn continue_run(&self, job: WriteHere) -> ContinueAnswer {
        self.inner.continue_run(job)
    }
    fn write_for(&self, request: SummaryRequest) {
        self.inner.write_for(request);
    }
    fn writing(&self) -> Vec<EntityId> {
        self.inner.writing()
    }
    fn cancel_writing(&self, request: EntityId) {
        self.inner.cancel_writing(request);
    }
    fn writes_no_summary_itself(&self) -> bool {
        let n = 1 + self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n == self.reset_on {
            // The reset tick's own transaction (sync `judge_vault`'s `Reset` arm).
            self.svc
                .store()
                .transaction(|tx| tx.queue_every_row().map(|_| ()))
                .unwrap();
        }
        self.inner.writes_no_summary_itself()
    }
    fn could_run(&self, services: &Services, step: OrderStep) -> bool {
        self.inner.could_run(services, step)
    }
    fn after_step(&self, relay_answered: bool) {
        self.inner.after_step(relay_answered);
    }
}

/// The review's first edge (T10.9d): a screen step that has just found the first request at
/// the relay races a vault-reset tick (the reset lands while the same step looks at the second
/// request, before it writes its readings); the requests are sent again later, with no step
/// between. The first request's window runs from that second send, never from the first: the
/// reset forgot the sent-at in its own transaction and the step writes no reading the reset
/// could miss. The control: the same timeline without the reset withdraws it.
#[test]
fn offload_asking_a_step_racing_a_vault_reset_leaves_no_stale_sent_at() {
    for reset in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = third(&relay, &a);
        order_of(
            &a.svc,
            vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
        );
        let first_meeting = meeting(&a.svc, "Invented handover", 120);
        let second_meeting = meeting(&a.svc, "Invented budget", 121);
        let (first, _) = asked(&a, first_meeting);
        let _second = asked(&a, second_meeting);
        a.client().tick().unwrap();
        let phone = phone_host(&a, inline);
        let racing = ResetInside {
            inner: &phone,
            svc: a.svc.clone(),
            asked: std::sync::atomic::AtomicUsize::new(0),
            reset_on: if reset { 2 } else { 0 },
        };
        assert_eq!(a.step(&racing).withdrawn, 0);
        assert_eq!(
            racing.asked.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the step looked at both requests"
        );
        assert_eq!(queued(&a, first), reset, "reset {reset}");
        a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 60_000);
        a.client().tick().unwrap();
        assert!(!queued(&a, first));
        a.clock.advance_ms(2 * 60_000);
        a.step(&phone);
        assert_eq!(
            a.request(first).state,
            if reset {
                RequestState::Requested
            } else {
                RequestState::Withdrawn
            },
            "reset {reset}"
        );
    }
}

/// The review's second edge (T10.9d): a join queues every row again and the process ends before
/// anything else runs (the crash point between the old re-queue and its forgetting of the
/// readings). The re-queue alone forgets when the request was sent, in the same statement, so
/// once it is sent again its window runs from then. The control: no join withdraws.
#[test]
fn offload_asking_a_join_requeue_alone_forgets_the_sent_at() {
    for join in [false, true] {
        let relay = relay();
        let (a, b) = pair(&relay);
        let c = third(&relay, &a);
        order_of(
            &a.svc,
            vec![OrderStep::Computer(b.id()), OrderStep::Computer(c.id())],
        );
        let m = meeting(&a.svc, "Invented handover", 122);
        let (request, _) = asked(&a, m);
        let host = phone_host(&a, inline);
        reach(&a, &host);
        a.clock.advance_ms(ASKING_CLAIM_WITHIN_MS - 60_000);
        if join {
            // `sync::setup::keep`'s re-queue, and nothing after it (the crash).
            let clock = Arc::clone(&a.svc.clock);
            let mut db = a.svc.store();
            let (store, hlc) = db.parts();
            store.queue_everything(hlc, &*clock).unwrap();
        }
        // Sent again before any step sees it queued.
        a.client().tick().unwrap();
        assert!(!queued(&a, request));
        a.clock.advance_ms(2 * 60_000);
        let r = a.step(&host);
        assert_eq!(r.withdrawn, usize::from(!join), "join {join}: {r:?}");
    }
}

/// T10.8h2's limit on the phone: a request asked for a meeting recorded here that has no
/// duration stays in the outbox with its meeting, so it never reaches the relay; no claim
/// window passes, the helper never sees it, and the run keeps waiting until Stop ends it.
/// Control: a finished meeting asked in the same ticks has its last step withdrawn once seven
/// days have passed.
#[test]
fn offload_asking_a_request_held_with_its_meeting_waits_until_stop() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let held = meeting(&a.svc, "Invented stand-up", 96);
    {
        let clock = Arc::clone(&a.svc.clock);
        let mut db = a.svc.store();
        let (store, hlc) = db.parts();
        let mut row = store.meeting(held).unwrap().unwrap();
        row.duration_ms = None;
        row.meta.touch(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let finished = meeting(&a.svc, "Invented planning", 97);
    let (request, device) = asked(&a, held);
    let (control, _) = asked(&a, finished);
    let host = phone_host(&a, inline);
    reach(&a, &host);
    assert!(queued(&a, request), "held: it never left the outbox");
    assert!(
        !queued(&a, control),
        "the control's request reached the relay"
    );
    a.clock.advance_ms(2 * ASKING_LAST_STEP_OPEN_MS);
    a.client().tick().unwrap();
    let r = a.step(&host);
    assert_eq!(r.withdrawn, 1, "only the control's window passed: {r:?}");
    assert_eq!(a.request(control).state, RequestState::Withdrawn);
    assert_eq!(a.request(request).state, RequestState::Requested);
    assert_eq!(waiting(&a, held).waiting_on, Some(request));
    // The helper never sees it (the control's withdrawal reaches it first).
    a.client().tick().unwrap();
    b.client().tick().unwrap();
    let helper = Helper::default();
    let seen = b.step(&helper);
    assert_eq!((seen.claimed, seen.handed), (0, 0), "{seen:?}");
    assert!(b.svc.store().summary_request(request).unwrap().is_none());
    // Stop ends it.
    assert_eq!(
        crate::summary_order::run::stop_waiting(&a.svc, held).unwrap(),
        StopAnswer::Stopped { device }
    );
    assert_eq!(a.request(request).state, RequestState::Withdrawn);
    let run = ended(&a, held);
    assert_eq!(run.stopped, Some(request));
    assert!(open_requests(&a, held).is_empty());
}
