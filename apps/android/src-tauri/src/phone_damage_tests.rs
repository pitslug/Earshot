//! T10.8e2b: damaged items on the phone, over a real relay (`LocalRelay`) and the phone's own
//! wiring (its store slot, its listener, its views). A child of the sync tests, for their relay
//! helpers. Damage is made by SQL from a second connection; every name is invented; each test
//! states its control. Names start `damaged_`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_core::identity::EntityId;
use earshot_views::damage::{DamageCountsView, RepairView};

use super::{Computer, Phone, SETTLE, joined, phone, quick, run_screen, wait_for};
use crate::phone_damage::{
    BUSY_COPY, DAMAGE_EVENT, PhoneDamageEvent, SYNC_OFF_COPY, banner, details, repair,
};
use crate::phone_sync::CLOSE_WAIT;
use crate::{OPEN_WAIT, StoreSlot};

/// The phone's store slot over its open store, as the app's open leaves it.
fn slot_of(phone: &Phone) -> Arc<StoreSlot> {
    let slot = Arc::new(StoreSlot::default());
    slot.fill(Ok(phone.svc.clone()));
    slot
}

/// Records every event the phone's scans tell its web view.
fn heard(slot: &StoreSlot) -> Arc<Mutex<Vec<PhoneDamageEvent>>> {
    let heard: Arc<Mutex<Vec<PhoneDamageEvent>>> = Arc::default();
    let told = Arc::clone(&heard);
    slot.damage.hear(Arc::new(move |e: PhoneDamageEvent| {
        told.lock().unwrap().push(e)
    }));
    heard
}

/// Damages `meeting`'s row in the phone's store so it no longer reads.
fn damage_meeting(phone: &Phone, meeting: EntityId) {
    let db = phone._dir.0.join("data").join("earshot.db");
    let c = rusqlite::Connection::open(db).unwrap();
    let changed = c
        .execute(
            "UPDATE meeting SET template = 'invented-word' WHERE id = ?1",
            rusqlite::params![meeting.as_uuid().as_bytes().to_vec()],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

/// Whether the phone's list (through its slot, reporting to its scans) shows `meeting`.
fn listed(slot: &StoreSlot, meeting: EntityId) -> bool {
    crate::list_from(slot, OPEN_WAIT)
        .unwrap()
        .meetings
        .iter()
        .any(|m| m.id == meeting.to_string())
}

fn one_meeting() -> DamageCountsView {
    DamageCountsView {
        meetings: 1,
        ..DamageCountsView::default()
    }
}

/// A row pulled from another device and damaged here is reported by the phone's own list,
/// scanned, shown by the banner and listed by Details; Repair from sync, through the relay, puts
/// the good copy back and ends with nothing left, the banner gone. The listener is set before
/// the first start, as the app sets it (each tick's damaged rows reach the scans through it as
/// well as the list's report, so either may start the scan that shows the banner). Controls:
/// before the damage nothing is scanned; and ticks alone, before Repair, never bring the row
/// back.
#[test]
fn damaged_phone_reports_a_pulled_row_and_repairs_it_through_the_relay() {
    let (_env, computer, phone) = joined(quick());
    let slot = slot_of(&phone);
    let events = heard(&slot);
    phone
        .sync
        .hear_damage(crate::damage_listener(Arc::clone(&slot)));
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 44).meeting;
    let host = computer.sync();
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the computer's meeting never reached the phone", || {
        listed(&slot, theirs)
    });
    Computer::stop(&host);
    let svc = &phone.svc;
    let sync = &phone.sync;
    // Control: nothing damaged yet, so the list reported nothing and no scan ran (the first
    // scan below is the report's own, never held back by the debounce).
    assert!(!banner(&slot.damage, svc).unwrap());
    assert_eq!(slot.damage.scans(svc).started_for_test(), 0);
    // The pulled row is damaged here: the list leaves it out and reports it, and the next tick's
    // damage reaches the listener; whichever comes first starts the scan.
    damage_meeting(&phone, theirs);
    assert!(!listed(&slot, theirs));
    wait_for("the report's scan never told the web view", || {
        events.lock().unwrap().iter().any(|e| e.shown)
    });
    assert!(banner(&slot.damage, svc).unwrap());
    let view = details(&slot.damage, svc, sync).unwrap();
    assert_eq!(view.counts, one_meeting());
    assert!(view.sync_repairs, "joined and on: Repair is offered");
    // Control: ticks alone never bring the row back.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!listed(&slot, theirs));
    // Repair: the relay's good copy replaces it, the closing scan finds nothing left.
    repair(&slot.damage, svc, sync).unwrap();
    wait_for("the Repair never ended with nothing left", || {
        details(&slot.damage, svc, sync).unwrap().repair
            == RepairView::Done {
                left: DamageCountsView::default(),
            }
    });
    assert!(listed(&slot, theirs), "the good copy is back");
    assert!(!banner(&slot.damage, svc).unwrap());
    assert!(
        events
            .lock()
            .unwrap()
            .last()
            .is_some_and(|e| !e.shown && matches!(e.repair, RepairView::Done { .. })),
        "the web view heard the end"
    );
    phone.sync.close(CLOSE_WAIT);
}

/// With the phone not joined, Details offers no Repair and Repair is refused in the phone's
/// words. Control: the scan still answers.
#[test]
fn damaged_phone_without_sync_offers_no_repair() {
    let phone = phone();
    let slot = slot_of(&phone);
    let view = details(&slot.damage, &phone.svc, &phone.sync).unwrap();
    assert!(!view.sync_repairs);
    assert_eq!(view.counts, DamageCountsView::default());
    let refused = repair(&slot.damage, &phone.svc, &phone.sync).unwrap_err();
    assert_eq!(
        (refused.kind.as_str(), refused.message.as_str()),
        ("invalid", SYNC_OFF_COPY)
    );
}

/// Runs SQL `sql` with `id` on the phone's store from a second connection.
fn damage_row(phone: &Phone, sql: &str, id: EntityId) {
    let db = phone._dir.0.join("data").join("earshot.db");
    let c = rusqlite::Connection::open(db).unwrap();
    let changed = c
        .execute(sql, rusqlite::params![id.as_uuid().as_bytes().to_vec()])
        .unwrap();
    assert!(changed > 0, "{sql}");
}

/// Whether reading with `read` alone made the phone's scans start a scan, over a store where
/// `damage` has (or, `false`, has not) damaged a row of an invented meeting.
fn read_scans(
    damaged: bool,
    damage: impl Fn(&Phone, &earshot_views_testkit::Fixture),
    read: impl Fn(&StoreSlot, &earshot_views_testkit::Fixture),
) -> bool {
    let phone = phone();
    let slot = slot_of(&phone);
    let fixture = earshot_views_testkit::call_meeting(&phone.svc, 45);
    if damaged {
        damage(&phone, &fixture);
    }
    read(&slot, &fixture);
    let scans = slot.damage.scans(&phone.svc);
    wait_for("the scan never finished", || {
        !scans.gate_for_test().running_for_test()
    });
    scans.started_for_test() > 0
}

/// The meeting list reports a damaged meeting row to the phone's scans. Control: over an
/// undamaged store nothing is scanned.
#[test]
fn damaged_phone_list_reports_to_the_phones_scans() {
    for damaged in [true, false] {
        let scanned = read_scans(
            damaged,
            |phone, f| damage_meeting(phone, f.meeting),
            |slot, _| {
                let _ = crate::list_from(slot, OPEN_WAIT);
            },
        );
        assert_eq!(scanned, damaged);
    }
}

/// A meeting page that cannot be read (a damaged speaker row) reports its meeting's damaged
/// parts to the phone's scans; only the page is read. Control: the same page over an undamaged
/// meeting reads and scans nothing.
#[test]
fn damaged_phone_detail_reports_to_the_phones_scans() {
    for damaged in [true, false] {
        let scanned = read_scans(
            damaged,
            |phone, f| {
                damage_row(
                    phone,
                    "UPDATE speaker SET role = 'bogus' WHERE meeting_id = ?1",
                    f.meeting,
                );
            },
            |slot, f| {
                let read = crate::detail_from(
                    slot,
                    &f.meeting.to_string(),
                    OPEN_WAIT,
                    std::collections::BTreeMap::new(),
                );
                assert_eq!(read.is_err(), damaged, "{read:?}");
            },
        );
        assert_eq!(scanned, damaged);
    }
}

/// The persons list (the Speakers tab's name fields) reports a damaged person row to the
/// phone's scans; only the list is read. Control: over an undamaged store nothing is scanned.
#[test]
fn damaged_phone_persons_report_to_the_phones_scans() {
    for damaged in [true, false] {
        let scanned = read_scans(
            damaged,
            |phone, f| {
                damage_row(
                    phone,
                    "UPDATE person SET display_name = CAST(X'FF00FE' AS TEXT) WHERE id = ?1",
                    f.priya_person,
                );
            },
            |slot, _| {
                crate::persons_from(slot, OPEN_WAIT).unwrap();
            },
        );
        assert_eq!(scanned, damaged);
    }
}

/// The phone's copy is the `phone` part of the shared table, which holds exactly the keys whose
/// desktop words name this computer or its Sync page, and none of them names a computer as this
/// device.
#[test]
fn damaged_phone_copy_is_the_tables() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/ui/damaged_copy_cases.json"
    ))
    .unwrap();
    let phone = table["phone"].as_object().unwrap();
    let mut keys: Vec<&str> = phone.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "banner",
            "kind_off_voice",
            "kind_off_words",
            "no_repair_sync_off",
            "nothing_damaged",
            "refusal",
            "repair_intro",
            "repair_stopped",
            "result_none",
        ]
    );
    assert_eq!(phone["no_repair_sync_off"].as_str(), Some(SYNC_OFF_COPY));
    assert_eq!(phone["refusal"].as_str(), Some(crate::DAMAGED_COPY));
    assert_eq!(table["busy"].as_str(), Some(BUSY_COPY));
    for (key, text) in phone {
        let text = text.as_str().unwrap();
        assert!(table[key].is_string(), "{key} replaces a desktop string");
        assert!(!text.contains("this computer"), "{key}");
        assert!(!text.contains("Sync page"), "{key}");
        assert!(!text.contains('\u{2014}'), "{key}: no em dash");
    }
}

/// The event is the desktop's `damage-event`, with its fields, so the shared UI hears it alike.
#[test]
fn damaged_phone_event_is_the_desktops_shape() {
    let bindings = include_str!("../../../../packages/ui/src/ipc/bindings.ts");
    assert!(bindings.contains(&format!("makeEvent<DamageEvent>(\"{DAMAGE_EVENT}\")")));
    let ty = bindings
        .split_once("export type DamageEvent = {")
        .and_then(|(_, rest)| rest.split_once('}'))
        .map(|(body, _)| body)
        .unwrap();
    let keys: Vec<&str> = ty
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('/') && !l.starts_with('*'))
        .filter_map(|l| l.split_once(':').map(|(k, _)| k))
        .collect();
    assert_eq!(keys, ["shown", "repair"], "{ty}");
    let json = serde_json::to_value(PhoneDamageEvent {
        shown: true,
        repair: RepairView::Idle,
    })
    .unwrap();
    let mut mine: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    mine.sort();
    assert_eq!(mine, ["repair", "shown"]);
}

/// The app hears a tick's damage on the host before the host's first start, and starts the
/// start-up scan once the store opens. Controls: the order swapped, or either call gone, is
/// refused.
#[test]
fn damaged_phone_listener_is_set_before_the_first_start() {
    fn squeezed(text: &str) -> String {
        text.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect()
    }
    // Since T10.8va the shared state (`phone_shared.rs`) makes the host and sets its listeners;
    // the screen's lifecycle and the start-up scan come after, in `attach_screen`, which `run()`
    // calls only once it has the state.
    fn wired(lib: &str, shared: &str) -> bool {
        let hear = shared.find("sync.hear_damage(crate::damage_listener(Arc::clone(&slot)));");
        let open = shared.find("crate::start_opening_with(&slot,open(),spawn);");
        let attach = shared.find("pub(crate)fnattach_screen(");
        let start = shared.find("sync.run_with_screen(");
        let scan = shared.find("crate::start_damage_scan(&shared.slot,spawn);");
        let take = lib.find("phone_shared::SHARED.get_or_init(");
        let screen = lib.find("phone_shared::attach_screen(");
        matches!(
            (hear, open, attach, start, scan),
            (Some(h), Some(o), Some(a), Some(s), Some(d)) if h < o && o < a && a < s && s < d
        ) && matches!((take, screen), (Some(t), Some(s)) if t < s)
            && shared.matches("hear_damage(").count() == 1
            && !lib.contains("hear_damage(")
    }
    let lib = squeezed(include_str!("lib.rs"));
    let shared = squeezed(include_str!("phone_shared.rs"));
    assert!(wired(&lib, &shared));
    let swapped = shared
        .replace(
            "sync.hear_damage(crate::damage_listener(Arc::clone(&slot)));",
            "",
        )
        .replace(
            "sync.run_with_screen(",
            "sync.run_with_screen(;sync.hear_damage(crate::damage_listener(Arc::clone(&slot)));",
        );
    assert!(!wired(&lib, &swapped));
    assert!(!wired(
        &lib,
        &shared.replace("crate::start_damage_scan(&shared.slot,spawn);", "")
    ));
    let late = lib.replace(
        "phone_shared::attach_screen(",
        "phone_shared::attach_screen_late(",
    );
    assert!(!wired(&late, &shared));
}

/// The listener over a store still opening makes no scans (it never waits for the open).
/// Control: once the store has opened, a tick with damaged rows makes them and starts a scan.
#[test]
fn damaged_phone_listener_before_the_store_opens_does_nothing() {
    let phone = phone();
    let slot = Arc::new(StoreSlot::default());
    let listen = crate::damage_listener(Arc::clone(&slot));
    let tick = earshot_runtime::sync::TickDamage {
        damaged: 3,
        repair_ended: false,
    };
    listen(&tick);
    assert!(slot.damage.made().is_none());
    slot.fill(Ok(phone.svc.clone()));
    listen(&tick);
    let scans = slot.damage.made().expect("made from the open store");
    assert_eq!(scans.started_for_test(), 1);
}

/// A Repair pressed while no sync thread runs (the screen lifecycle not started yet) stays armed,
/// never starts the thread itself, and Details says it reads; the next start (the screen in
/// front) reads everything again and ends it. Control: nothing runs before or after the press.
#[test]
fn damaged_phone_repair_armed_with_no_thread_ends_at_the_next_start() {
    let (_env, _computer, phone) = joined(quick());
    let slot = slot_of(&phone);
    phone
        .sync
        .hear_damage(crate::damage_listener(Arc::clone(&slot)));
    assert!(!phone.sync.running());
    repair(&slot.damage, &phone.svc, &phone.sync).unwrap();
    assert!(
        !phone.sync.running(),
        "Repair never starts the phone's thread"
    );
    assert_eq!(
        earshot_runtime::sync::repair_step(&phone.svc).unwrap(),
        Some(earshot_runtime::sync::RepairStep::Armed)
    );
    assert_eq!(
        details(&slot.damage, &phone.svc, &phone.sync)
            .unwrap()
            .repair,
        RepairView::Reading { percent: None }
    );
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the next start never ended the Repair", || {
        details(&slot.damage, &phone.svc, &phone.sync)
            .unwrap()
            .repair
            == RepairView::Done {
                left: DamageCountsView::default(),
            }
    });
    assert_eq!(
        earshot_runtime::sync::repair_step(&phone.svc).unwrap(),
        None
    );
    phone.sync.close(CLOSE_WAIT);
}

/// The start-up scan runs on the thread its `Spawn` starts once the store has opened. Control: a
/// spawn that cannot start a thread leaves no scans made and never panics (the next report or
/// banner read makes them then).
#[test]
fn damaged_phone_start_up_scan_runs_on_its_thread_and_a_refused_spawn_does_nothing() {
    let phone = phone();
    let slot = slot_of(&phone);
    crate::start_damage_scan(&slot, super::refuse);
    assert!(slot.damage.made().is_none(), "no thread: nothing made");
    crate::start_damage_scan(&slot, crate::spawn_named);
    wait_for("the start-up scan never ran", || {
        slot.damage
            .made()
            .is_some_and(|s| s.started_for_test() == 1 && !s.gate_for_test().running_for_test())
    });
}

/// A damage step runs with the store's scans and the store, and the sync it was given; with none
/// (a build without the vault), Details and Repair answer `not_on_phone`. Control: a store still
/// opening answers busy and runs nothing.
#[test]
fn damaged_phone_damage_step_and_sync_of() {
    let phone = phone();
    let slot = slot_of(&phone);
    let ran = crate::damage_step(&slot, None, OPEN_WAIT, |damage, services, sync| {
        assert!(sync.is_none());
        assert!(std::ptr::eq(damage, &slot.damage));
        banner(damage, services)
    });
    assert_eq!(ran, Ok(false));
    let refused = crate::sync_of(None).map(|_| ()).unwrap_err();
    assert_eq!(
        (refused.kind.as_str(), refused.message.as_str()),
        ("not_on_phone", crate::phone_sync::SYNC_NOT_HERE_COPY)
    );
    assert!(crate::sync_of(Some(&phone.sync)).is_ok());
    let opening = Arc::new(StoreSlot::default());
    let busy = crate::damage_step(&opening, None, Duration::ZERO, |_, _, _| -> Result<(), _> {
        panic!("ran on a store still opening")
    })
    .unwrap_err();
    assert_eq!(busy.kind, "busy");
}
