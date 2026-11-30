//! T10.9a: the phone asks a computer to write its summaries, through the real relay in process,
//! with a fake helper computer (`earshot_views_testkit::fake_helper`). The phone's side runs the
//! production pieces: its order's computer steps asked with `PhoneSync::computers_only` (what
//! its cleanup runs after the final pass), the bounded pass after a meeting, its sync thread with
//! the host `run()` sets, its detail and its Stop. Every name holds `sync`.

use std::sync::atomic::{AtomicUsize, Ordering};

use earshot_core::asr::CancelToken;
use earshot_core::identity::{DeviceId, EntityId};
use earshot_runtime::summary_order::run::{RunView, run_view};
use earshot_runtime::summary_order::{OrderStep, SummaryOrder, set_summary_order};
use earshot_views_testkit::fake_helper::FakeHelper;

use super::*;

/// The computer's id.
fn id_of(svc: &Services) -> DeviceId {
    svc.store().device()
}

/// The phone's order of summary writers: `steps`.
fn order_of(svc: &Services, steps: Vec<OrderStep>) {
    set_summary_order(&mut svc.store(), &SummaryOrder::new(steps).unwrap(), None).unwrap();
}

/// What the phone's cleanup runs after its final pass: the order's computer steps, asked.
fn ask(
    phone: &Phone,
    meeting: EntityId,
) -> Option<earshot_runtime::summary_order::run::RunOutcome> {
    earshot_runtime::offload::ask_computers(
        &phone.svc,
        meeting,
        &phone.sync.computers_only(),
        &CancelToken::new(),
    )
}

/// The phone's meeting page as `get_meeting` builds it, with the names the phone has heard.
fn detail(phone: &Phone, meeting: EntityId) -> earshot_views::detail::MeetingDetail {
    crate::meeting_detail(
        &phone.svc,
        meeting,
        phone.sync.names(),
        &crate::phone_damage::PhoneDamage::default().reports(&phone.svc),
    )
    .unwrap()
}

/// One bounded pass, as after a meeting's cleanup.
fn pass(phone: &Phone) {
    assert!(matches!(
        phone.sync.pass_after_cleanup(&phone.svc),
        PassOutcome::Done(Ok(()))
    ));
}

fn helper_of(computer: &Computer) -> FakeHelper {
    FakeHelper::new(
        &computer.svc,
        Arc::clone(&computer.vault) as Arc<dyn SyncVault>,
        "Invented desk",
        "Written on the desk",
    )
}

/// Asked, written on the computer, shown on the phone: while it waits the meeting page names the
/// computer (from the lookup's presence, no request of its own); once the summary syncs back the
/// page shows it and waits for nothing. The phone wrote nothing itself.
#[test]
fn sync_phone_asks_a_computer_and_shows_the_summary_it_wrote() {
    let (_env, computer, phone) = joined(quick());
    let helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 71);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    // Before anything was heard, the page could only say "your other computer"; the lookup
    // hears the name.
    assert!(phone.sync.names().is_empty());
    let run = ask(&phone, f.meeting).expect("a computer step");
    assert!(run.network.is_empty(), "the phone's writers sent nothing");
    assert_eq!(
        phone.sync.names().get(&desk).and_then(|n| n.name.clone()),
        Some("Invented desk".to_owned())
    );
    let waiting = detail(&phone, f.meeting);
    assert!(waiting.summary.is_none());
    let banner = waiting.waiting_for.expect("the meeting waits");
    assert!(banner.contains("Invented desk"), "{banner}");
    assert_eq!(waiting.waiting_device.as_deref(), Some("Invented desk"));
    // The control: the same page with no names heard says "your other computer".
    let unnamed = crate::meeting_detail(
        &phone.svc,
        f.meeting,
        std::collections::BTreeMap::new(),
        &crate::phone_damage::PhoneDamage::default().reports(&phone.svc),
    )
    .unwrap();
    assert!(!unnamed.waiting_for.unwrap().contains("Invented desk"));

    pass(&phone);
    helper.sync();
    assert_eq!(helper.step(), ["done"]);
    assert_eq!(helper.written(), 1);
    helper.sync();
    pass(&phone);
    let shown = detail(&phone, f.meeting);
    let summary = shown.summary.expect("the computer's summary is shown");
    assert_eq!(summary.title, "Written on the desk");
    assert_eq!(shown.waiting_for, None);
}

/// Stop on the phone withdraws its request (the phone's command, then the bounded pass sends
/// the withdrawal); the computer then claims and writes nothing.
#[test]
fn sync_phone_stop_withdraws_the_request_and_nothing_is_written() {
    let (_env, computer, phone) = joined(quick());
    let helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 72);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    let run = ask(&phone, f.meeting).unwrap();
    assert!(run.network.is_empty());
    let request = the_request(&phone);
    let stopped = stop_waiting(&phone.svc, &phone.sync, &f.meeting.to_string()).unwrap();
    assert_eq!(stopped, None, "it stopped");
    assert_eq!(detail(&phone, f.meeting).waiting_for, None);
    // The run note in the phone's own words (T10.9b): no Re-summarise on the phone.
    let note = detail(&phone, f.meeting)
        .summary_run
        .expect("the run note says it was stopped");
    assert!(
        note.starts_with("You stopped this summary and asked ")
            && note.contains(" to stop writing it.")
            && !note.contains("Re-summarise"),
        "{note}"
    );
    // Stop again: nothing waits, in the desktop's copy.
    let again = stop_waiting(&phone.svc, &phone.sync, &f.meeting.to_string()).unwrap();
    assert!(again.is_some());
    pass(&phone);
    helper.sync();
    assert!(helper.step().is_empty(), "nothing claimed");
    assert_eq!(helper.request(request).0, "withdrawn");
    assert_eq!(helper.written(), 0);
}

/// How many continuations the phone's host started; each runs inline on the sync thread.
static CONTINUED: AtomicUsize = AtomicUsize::new(0);

fn continue_inline(_name: &'static str, body: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    body();
    CONTINUED.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// The phone's sync thread with its offload host, as `run()` sets it up.
fn run_asking(phone: &Phone, spawn: earshot_runtime::offload::Spawn) -> &SyncLifecycle {
    let svc = phone.svc.clone();
    phone.sync.ask_computers(
        Arc::new(move || Some(svc.clone())),
        crate::phone_summaries::writers(phone.sync.computers_only(), online::no_keys(), None),
        spawn,
        CancelToken::new(),
    );
    run_screen(phone)
}

/// A meeting kept on the phone is asked as any other (today's rule): the computer, with no
/// local model, declines it; the phone's thread hands the run back to its host, which goes on
/// with the next step (none) and writes nothing.
#[test]
fn sync_phone_kept_local_meeting_is_declined_and_the_phone_writes_nothing() {
    let (_env, computer, phone) = joined(quick());
    let helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 73);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    {
        use earshot_core::model::MeetingRepo;
        let clock = Arc::clone(&phone.svc.clock);
        let mut db = phone.svc.store();
        let (store, hlc) = db.parts();
        let mut row = store.meeting(f.meeting).unwrap().unwrap();
        row.summary_kept_local = true;
        row.meta.touch(hlc, &*clock);
        store.put_meeting(row).unwrap();
    }
    let run = ask(&phone, f.meeting).unwrap();
    assert!(run.network.is_empty());
    let request = the_request(&phone);
    pass(&phone);
    helper.sync();
    assert_eq!(helper.step(), ["declined kept_local_no_model"]);
    helper.sync();
    assert_eq!(helper.written(), 0, "the transcript went to no writer");
    let before = CONTINUED.load(Ordering::SeqCst);
    let life = run_asking(&phone, continue_inline);
    assert!(life.settled(SETTLE));
    wait_for("the phone never went on with its run", || {
        CONTINUED.load(Ordering::SeqCst) > before
            && matches!(
                run_view(&phone.svc.store(), f.meeting),
                Ok(RunView::Ended(_))
            )
    });
    let Ok(RunView::Ended(ended)) = run_view(&phone.svc.store(), f.meeting) else {
        panic!("ended");
    };
    assert_eq!(ended.writer, None);
    assert_eq!(
        helper.request(request),
        ("declined".into(), "kept_local_no_model".into())
    );
    assert!(
        detail(&phone, f.meeting).summary.is_none(),
        "the phone wrote nothing"
    );
    phone.sync.close(CLOSE_WAIT);
}

fn never_continue(_: &'static str, _: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    panic!("the phone continued a run it never asked");
}

/// The phone is never a helper: a request a computer addresses to it is declined by the phone's
/// thread, `not_offered` while the phone offers nothing (its default) and `no_writer` from its
/// host when it says it offers; the phone writes nothing either way.
#[test]
fn sync_phone_declines_every_request_addressed_to_it() {
    for (offers, word, seed) in [(false, "not_offered", 74), (true, "no_writer", 75)] {
        let (_env, computer, phone) = joined(quick());
        let helper = helper_of(&computer);
        earshot_runtime::sync::set_offer_summaries(&phone.svc, offers).unwrap();
        let theirs = earshot_views_testkit::call_meeting(&computer.svc, seed);
        let request = helper.ask(theirs.meeting, id_of(&phone.svc));
        helper.sync();
        let life = run_asking(&phone, never_continue);
        assert!(life.settled(SETTLE));
        wait_for("the phone never answered the request", || {
            helper.sync();
            helper.request(request).0 == "declined"
        });
        assert_eq!(
            helper.request(request),
            ("declined".into(), word.into()),
            "offers {offers}"
        );
        phone.sync.close(CLOSE_WAIT);
        assert!(
            detail(&phone, theirs.meeting).summary.is_none(),
            "the phone wrote nothing"
        );
    }
}

/// An order with no computer step asks nothing: no request, no run note on the page.
#[test]
fn sync_phone_order_with_no_computer_step_asks_nothing() {
    let (_env, computer, phone) = joined(quick());
    let _helper = helper_of(&computer);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 76);
    assert!(ask(&phone, f.meeting).is_none(), "the default order");
    let page = detail(&phone, f.meeting);
    assert_eq!((page.waiting_for, page.summary_run), (None, None));
    assert!(matches!(
        run_view(&phone.svc.store(), f.meeting),
        Ok(RunView::None)
    ));
}

/// The Sync page's device list names the other devices on the meeting page too.
#[test]
fn sync_phone_device_list_names_the_computers() {
    let (_env, computer, phone) = joined(quick());
    let _helper = helper_of(&computer);
    devices(&phone.svc, &phone.sync).unwrap();
    assert_eq!(
        phone
            .sync
            .names()
            .get(&id_of(&computer.svc))
            .and_then(|n| n.name.clone()),
        Some("Invented desk".to_owned())
    );
    assert!(
        !phone.sync.names().contains_key(&id_of(&phone.svc)),
        "not itself"
    );
}

/// The one request the phone asked.
fn the_request(phone: &Phone) -> EntityId {
    use earshot_core::model::SummaryRequestRepo;
    let requests = phone.svc.store().summary_requests().unwrap();
    assert_eq!(requests.len(), 1, "one request");
    requests[0].id
}

/// Stop asks the running sync thread for a tick at once, so the withdrawal reaches the computer
/// without waiting for the next tick or the outbox poll (both ten minutes away here; in the app
/// the poll is two seconds of debounce).
#[test]
fn sync_phone_stop_sends_the_withdrawal_at_once() {
    let slow = SyncTiming {
        tick: Duration::from_secs(600),
        poll: Duration::from_secs(600),
        presence: Duration::from_secs(600),
    };
    let (_env, computer, phone) = joined(slow);
    let helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 77);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    ask(&phone, f.meeting).unwrap();
    let request = the_request(&phone);
    // The thread's first tick, at its start, sends the request.
    let life = run_asking(&phone, never_continue);
    assert!(life.settled(SETTLE));
    wait_for("the request never reached the computer", || {
        helper.sync();
        helper.request_seen(request)
    });
    assert_eq!(
        stop_waiting(&phone.svc, &phone.sync, &f.meeting.to_string()).unwrap(),
        None
    );
    wait_for("the withdrawal waited for the next tick", || {
        helper.sync();
        helper.request(request).0 == "withdrawn"
    });
    phone.sync.close(CLOSE_WAIT);
}

fn run_inline(_: &'static str, body: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    body();
    Ok(())
}

/// Start-up recovery of an ask a cleanup did not reach (the app's `start_ask_recovery`, the
/// production thread body run inline): the pending meeting is asked once through the phone's
/// asking writers, and a second start asks nothing.
#[test]
fn sync_phone_start_up_asks_a_pending_meeting_once() {
    let (_env, computer, phone) = joined(quick());
    let _helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 78);
    order_of(&phone.svc, vec![OrderStep::Computer(desk)]);
    earshot_runtime::offload::mark_ask_pending(&phone.svc, f.meeting).unwrap();
    let slot = Arc::new(crate::StoreSlot::default());
    slot.fill(Ok(phone.svc.clone()));
    assert!(crate::start_ask_recovery(
        &slot,
        crate::phone_summaries::writers(phone.sync.computers_only(), online::no_keys(), None),
        CancelToken::new(),
        run_inline
    ));
    let request = the_request(&phone);
    assert!(crate::start_ask_recovery(
        &slot,
        crate::phone_summaries::writers(phone.sync.computers_only(), online::no_keys(), None),
        CancelToken::new(),
        run_inline
    ));
    assert_eq!(the_request(&phone), request, "asked once");
    assert!(detail(&phone, f.meeting).waiting_for.is_some());
}

/// A relay, a computer set up on it and a phone joined to it whose clock is a hand clock (its
/// `offload-times` readings and stamps).
fn joined_on_hand_clock() -> (
    Env,
    Computer,
    Phone,
    Arc<earshot_core::identity::ManualClock>,
) {
    use earshot_core::identity::Clock;
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("phone");
    let data = earshot_store::DataDir::new(dir.0.join("data"));
    data.create().unwrap();
    let clock = Arc::new(earshot_core::identity::ManualClock::new(
        earshot_runtime::SystemClock.now_unix_ms(),
    ));
    let svc = Services::new(
        data.open_store().unwrap(),
        data,
        Arc::clone(&clock) as earshot_runtime::SharedClock,
    )
    .unwrap();
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    let sync = PhoneSync::with_timing(Arc::clone(&vault) as Arc<dyn SyncVault>, quick());
    let phone = Phone {
        svc,
        sync,
        vault,
        _dir: dir,
    };
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    (env, computer, phone, clock)
}

/// T10.9c on the phone's own host (as `run()` sets it) and its background pass, on the phone's
/// hand clock: a computer that does not claim is waited for past the desktop's 90 s and past ten
/// minutes while it is the order's last step, and after seven days the request is withdrawn and
/// the meeting page says there is no summary, in the existing note. The order's first step is a
/// computer the vault does not list (moved on at once, `offline`), so the desk is the last step
/// and the run note lists both. The phone wrote nothing.
#[test]
fn sync_phone_waits_for_its_last_computer_then_ends_with_no_summary() {
    use earshot_runtime::offload::{ASKING_CLAIM_WITHIN_MS, ASKING_LAST_STEP_OPEN_MS};
    let (_env, computer, phone, clock) = joined_on_hand_clock();
    let helper = helper_of(&computer);
    let desk = id_of(&computer.svc);
    let gone = DeviceId::from_bytes([9; 16]);
    let f = earshot_views_testkit::call_meeting(&phone.svc, 79);
    order_of(
        &phone.svc,
        vec![OrderStep::Computer(gone), OrderStep::Computer(desk)],
    );
    ask(&phone, f.meeting).unwrap();
    let request = the_request(&phone);
    let svc = phone.svc.clone();
    phone.sync.ask_computers(
        Arc::new(move || Some(svc.clone())),
        crate::phone_summaries::writers(phone.sync.computers_only(), online::no_keys(), None),
        continue_inline,
        CancelToken::new(),
    );
    let cleaning = crate::finish_meeting::Cleaning::default();
    clock.advance_ms(ASKING_CLAIM_WITHIN_MS + 1);
    let _ = phone.sync.pass_in_background(&phone.svc, &cleaning);
    helper.sync();
    assert_eq!(helper.request(request).0, "requested", "still open");
    assert!(detail(&phone, f.meeting).waiting_for.is_some());
    // Seven days after the request reached the relay: withdrawn, and the run ends with no
    // summary.
    // (The window started at the first pass, which the request reached the relay in.)
    clock.advance_ms(ASKING_LAST_STEP_OPEN_MS);
    let _ = phone.sync.pass_in_background(&phone.svc, &cleaning);
    let Ok(RunView::Ended(ended)) = run_view(&phone.svc.store(), f.meeting) else {
        panic!("ended");
    };
    assert_eq!((ended.writer, ended.stopped), (None, None));
    let page = detail(&phone, f.meeting);
    assert_eq!(page.waiting_for, None);
    assert!(page.summary.is_none(), "the phone wrote nothing");
    let note = page.summary_run.expect("the run note");
    assert!(note.starts_with("No summary."), "{note}");
}

// The one online service beside the computers (T10.10a), over these helpers.
#[path = "phone_online_tests.rs"]
mod online;

// The Summaries section's computers through the relay (T10.9b review).
#[path = "phone_summary_page_relay_tests.rs"]
mod page;
