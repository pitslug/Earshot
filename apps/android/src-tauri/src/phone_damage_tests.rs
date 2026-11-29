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
/// the first start, as the app sets it. Controls: before the damage nothing shows; and ticks
/// alone, before Repair, never bring the row back.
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
    // The pulled row is damaged here: the list leaves it out and reports it, a scan runs.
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

/// A meeting page that cannot be read reports its meeting's damaged parts to the phone's scans;
/// the persons list reports too. Control: over an undamaged store nothing is scanned.
#[test]
fn damaged_phone_views_report_to_the_phones_scans() {
    for damaged in [true, false] {
        let phone = phone();
        let slot = slot_of(&phone);
        let m = earshot_views_testkit::call_meeting(&phone.svc, 45).meeting;
        if damaged {
            damage_meeting(&phone, m);
        }
        let _ = crate::detail_from(&slot, &m.to_string(), OPEN_WAIT);
        let _ = crate::list_from(&slot, OPEN_WAIT);
        let scans = slot.damage.scans(&phone.svc);
        wait_for("the scan never finished", || {
            !scans.gate_for_test().running_for_test()
        });
        assert_eq!(scans.started_for_test() > 0, damaged);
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
    fn wired(code: &str) -> bool {
        let hear = code.find("sync.hear_damage(damage_listener(Arc::clone(&slot)));");
        let start = code.find("sync.run_with_screen(");
        let open = code.find("start_opening(&slot,root);start_damage_scan(&slot,spawn_named);");
        matches!((hear, start), (Some(h), Some(s)) if h < s)
            && code.matches("hear_damage(").count() == 1
            && open.is_some()
    }
    let code = squeezed(include_str!("lib.rs"));
    assert!(wired(&code));
    let swapped = code
        .replace("sync.hear_damage(damage_listener(Arc::clone(&slot)));", "")
        .replace(
            "sync.run_with_screen(",
            "sync.run_with_screen(;sync.hear_damage(damage_listener(Arc::clone(&slot)));",
        );
    assert!(!wired(&swapped));
    assert!(!wired(
        &code.replace("start_damage_scan(&slot,spawn_named);", "")
    ));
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
