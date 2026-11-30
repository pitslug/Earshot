//! T10.9c: the phone moves on from an unclaimed computer, against the in-process relay with a
//! fake helper, on the phone's hand clock (its `offload-times` readings). Every name holds
//! `offload`.

use crate::offload::{ASKING_CLAIM_WITHIN_MS, ASKING_LAST_STEP_OPEN_MS, CLAIM_WITHIN_MS};
use crate::sync::{Peer, Presence};

use super::*;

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

/// The phone's step with the relay's presence, as its sync thread runs it.
fn step_with_peers(a: &Device, host: &dyn OffloadHost) -> StepReport {
    let client = a.client();
    a.offload
        .step(&a.svc, &mut || client.peers().ok(), host)
        .unwrap()
}

fn waiting(a: &Device, m: EntityId) -> crate::summary_order::run::SummaryRun {
    match run_view(&a.svc.store(), m).unwrap() {
        RunView::Waiting(run) => run,
        other => panic!("waits: {other:?}"),
    }
}

fn open_requests(a: &Device, m: EntityId) -> Vec<SummaryRequest> {
    a.requests()
        .into_iter()
        .filter(|r| r.meeting_id == m && r.state.is_open())
        .collect()
}

/// The helper claims what it was asked (and is handed it to write, which it never does here).
fn helper_claims(b: &Device) {
    let r = b.step(&Helper::default());
    assert_eq!(r.claimed, 1, "{r:?}");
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
/// writer (an asleep computer is the normal case), not reading its old recording flag; the
/// desktop's [`decide`] moves on from it (its control). An online computer is decided as the
/// desktop decides, and a computer whose presence does not read is not asked.
#[test]
fn offload_asking_decides_to_ask_a_computer_that_looks_offline() {
    let desk = DeviceId::from_bytes([3; 16]);
    let peer = |presence: Option<Presence>, online: bool| Peer {
        device: desk,
        presence,
        age_s: if online { 1 } else { 3_600 },
        online,
    };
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
    use crate::offload::Unavailable::{NoWriter, NotOffering, Offline, Recording};
    for (peers, phone, desktop) in [
        // Offline, offering: the phone asks; the desktop moves on.
        (
            vec![peer(
                Some(presence(true, Some("local"), false, true)),
                false,
            )],
            ask.clone(),
            not(Offline),
        ),
        // Offline with an old recording flag: still asked.
        (
            vec![peer(
                Some(presence(true, Some("local"), true, false)),
                false,
            )],
            ask.clone(),
            not(Offline),
        ),
        // Offline and not offering, or with no writer: not asked.
        (
            vec![peer(Some(presence(false, None, false, true)), false)],
            not(NotOffering),
            not(Offline),
        ),
        (
            vec![peer(Some(presence(true, None, false, true)), false)],
            not(NoWriter),
            not(Offline),
        ),
        // Online: as the desktop decides.
        (
            vec![peer(
                Some(presence(true, Some("local"), false, false)),
                true,
            )],
            ask.clone(),
            ask.clone(),
        ),
        (
            vec![peer(Some(presence(true, Some("local"), true, false)), true)],
            not(Recording),
            not(Recording),
        ),
        // No presence that reads, or not listed at all: not asked.
        (
            vec![peer(None, false)],
            OffloadChoice::HereInstead {
                device: desk,
                name: None,
                why: Offline,
            },
            OffloadChoice::HereInstead {
                device: desk,
                name: None,
                why: Offline,
            },
        ),
        (
            vec![],
            OffloadChoice::HereInstead {
                device: desk,
                name: None,
                why: Offline,
            },
            OffloadChoice::HereInstead {
                device: desk,
                name: None,
                why: Offline,
            },
        ),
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

/// A computer step that is not the last leaves its request open for ten minutes (past the
/// desktop's 90 s), then withdraws it and asks the next computer; the run records the first as
/// `no reply`. The next computer claims its own request.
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

// ---- the last step ----

/// The run's last step (a computer) stays open past the ten minutes and up to the last moment of
/// seven days; then it is withdrawn and the run ends with no summary (no writer, `no reply`, not
/// stopped).
#[test]
fn offload_asking_the_last_computer_stays_open_seven_days_then_no_summary() {
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented planning", 94);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, inline);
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
    let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
        panic!("ended");
    };
    assert_eq!(ended.writer, None);
    assert_eq!(ended.stopped, None);
    assert_eq!(ended.outcome_of(0), Some(OutcomeWord::NoReply));
    assert!(open_requests(&a, m).is_empty());
    assert_eq!(a.live_summaries(m), 0);
}

/// A claim on day six of the last step is kept past the seven days.
#[test]
fn offload_asking_a_claim_on_day_six_of_the_last_step_is_kept() {
    const DAY: u64 = 24 * 60 * 60_000;
    let relay = relay();
    let (a, b) = pair(&relay);
    order_of(&a.svc, vec![OrderStep::Computer(b.id())]);
    let m = meeting(&a.svc, "Invented retro", 95);
    let (request, _) = asked(&a, m);
    let host = phone_host(&a, never);
    let (ca, cb) = (a.client(), b.client());
    // The request reaches the relay on day 0; the desk is asleep until day six.
    ca.tick().unwrap();
    a.clock.advance_ms(6 * DAY);
    assert_eq!(a.step(&host).withdrawn, 0);
    cb.tick().unwrap();
    helper_claims(&b);
    b.client().send_presence(false).unwrap();
    cb.tick().unwrap();
    ca.tick().unwrap();
    assert_eq!(a.request(request).state, RequestState::Claimed);
    a.clock.advance_ms(2 * DAY);
    let r = step_with_peers(&a, &host);
    assert_eq!(r.withdrawn, 0, "{r:?}");
    assert_eq!(a.request(request).state, RequestState::Claimed);
    assert_eq!(waiting(&a, m).waiting_on, Some(request));
}

// ---- Stop ----

/// The user's Stop withdraws at any point: inside the first ten minutes, after moving on to the
/// next computer, on day six of the last step, and once claimed. The run ends stopped, and no
/// later step of the phone continues it.
#[test]
fn offload_asking_stop_withdraws_at_any_point() {
    const DAY: u64 = 24 * 60 * 60_000;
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
        let RunView::Ended(ended) = run_view(&a.svc.store(), m).unwrap() else {
            panic!("{when:?}: ended");
        };
        assert_eq!(ended.stopped, Some(open[0].id), "{when:?}");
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
