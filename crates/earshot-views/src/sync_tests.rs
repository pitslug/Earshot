//! The Sync page's copy against the shared table and its status view (T11.3a, T11.6c, T14.43;
//! moved from the desktop's Sync page tests with the copy in T10.8b, so a build without the
//! desktop checks it). Every name holds `sync`.

use std::sync::Arc;

use earshot_runtime::sync::{MemoryVault, SyncProblem, SyncVault};

use super::*;
use crate::testutil::{TempDir, services};

fn table() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../fixtures/ui/sync_copy_cases.json")).unwrap()
}

#[test]
fn sync_copy_matches_the_shared_table_for_every_problem() {
    let table = table();
    let problems = table["problems"].as_object().unwrap();
    assert_eq!(problems.len(), SyncProblem::ALL.len());
    for p in SyncProblem::ALL {
        assert_eq!(problems[p.word()].as_str(), Some(problem_copy(p)), "{p:?}");
        assert!(!problem_copy(p).contains("  "), "{p:?}");
    }
    // A button press that failed has its own copy: nothing retries it.
    let commands = table["command_problems"].as_object().unwrap();
    assert_eq!(commands.len(), SyncProblem::ALL.len());
    for p in SyncProblem::ALL {
        assert_eq!(commands[p.word()].as_str(), Some(command_copy(p)), "{p:?}");
        assert!(
            !command_copy(p).contains("will try again"),
            "a refused command must not promise a retry: {p:?}"
        );
    }
    let stops: Vec<&str> = table["stops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let expected: Vec<&str> = SyncProblem::ALL
        .into_iter()
        .filter(|p| p.stops())
        .map(SyncProblem::word)
        .collect();
    assert_eq!(
        stops, expected,
        "the table's stopping words are the runtime's"
    );
    assert_eq!(
        table["device_name_too_long"].as_str(),
        Some(DEVICE_NAME_TOO_LONG)
    );
}

/// T14.43: the note for rows the last sync could not seal is the table's, with the count, and
/// the page's view carries it only when there are some.
#[test]
fn sync_refused_note_is_the_tables_copy_with_the_count() {
    let table = table();
    let note = &table["refused_note"];
    assert_eq!(refused_note(0), None);
    assert_eq!(refused_note(1).as_deref(), note["one"].as_str());
    let many = note["many"].as_str().unwrap();
    assert!(many.starts_with("{count} items "), "{many}");
    assert_eq!(refused_note(2), Some(many.replace("{count}", "2")));
    assert_eq!(refused_note(1_204), Some(many.replace("{count}", "1204")));
    for text in [refused_note(1).unwrap(), refused_note(7).unwrap()] {
        assert!(!text.contains('{') && !text.contains("  "), "{text}");
    }

    let dir = TempDir::new("sync-refused-view");
    let svc = services(&dir);
    let vault = MemoryVault::default();
    let overview = |refused: u64| {
        let mut o = earshot_runtime::sync::sync_overview(&svc, &vault).unwrap();
        o.status.refused = refused;
        o
    };
    assert_eq!(view_of(overview(0), false).refused_note, None);
    assert_eq!(
        view_of(overview(3), false).refused_note,
        Some(many.replace("{count}", "3"))
    );
    let json = serde_json::to_string(&view_of(overview(1), false)).unwrap();
    assert!(json.contains("\"refused_note\":\"1 item "), "{json}");
}

/// T10.8b: the view of a host that was never set up says so, with whether its thread runs.
#[test]
fn sync_view_of_a_host_that_is_not_set_up() {
    let dir = TempDir::new("sync-view-host");
    let svc = services(&dir);
    let host = SyncHost::new(Arc::new(MemoryVault::default()) as Arc<dyn SyncVault>);
    let v = view(&svc, &host).unwrap();
    assert!(!v.set_up && !v.on && !v.running, "{v:?}");
    assert_eq!(v.address, None);
}

#[test]
fn sync_remove_other_copy_matches_the_shared_table() {
    let table = table();
    let copy = table["remove_other"].as_object().unwrap();
    assert_eq!(copy.len(), 5, "every key is read here: {copy:?}");
    assert_eq!(copy["not_another"].as_str(), Some(NOT_ANOTHER_DEVICE));
    for key in ["button", "title"] {
        assert!(copy[key].as_str().unwrap().contains("{device}"), "{key}");
    }
    assert_eq!(copy["confirm"].as_str(), Some("Remove"));
    // The owner's decision (T11.6c): the dialog says plainly that the key is not taken back
    // and that a lost computer should be wiped too.
    let explained = copy["explained"].as_str().unwrap();
    for words in [
        "does not take back the sync key",
        "also wipe it",
        "stay on your other",
    ] {
        assert!(explained.contains(words), "{words}");
    }
    for v in copy.values() {
        let s = v.as_str().unwrap();
        assert!(!s.contains('\u{2014}') && !s.contains("  "), "{s}");
    }
}

/// T10.8d: the phone's copy is the table's `phone` entries where the shared copy names this
/// computer, and the shared copy everywhere else; no phone copy names a computer as itself.
#[test]
fn sync_phone_copy_matches_the_tables_phone_entries() {
    let table = table();
    let phone = &table["phone"];
    // Shared copy the phone shows unchanged names no computer at all; the phone's own copy may
    // name the person's computers (where pairing starts) but never speaks as one.
    let mentions_computer = |s: &str| s.to_lowercase().contains("computer");
    let names_this_computer = |s: &str| {
        let s = s.to_lowercase();
        s.contains("this computer") || s.contains("other computers")
    };
    for (key, shared, phone_copy) in [
        (
            "problems",
            problem_copy as fn(SyncProblem) -> &'static str,
            (|p| problem_copy_in(p, Wording::Phone)) as fn(SyncProblem) -> &'static str,
        ),
        ("command_problems", command_copy, |p| {
            command_copy_in(p, Wording::Phone)
        }),
    ] {
        let words = phone[key].as_object().unwrap();
        for p in SyncProblem::ALL {
            match words.get(p.word()) {
                Some(w) => assert_eq!(w.as_str(), Some(phone_copy(p)), "{key} {p:?}"),
                None => {
                    assert_eq!(phone_copy(p), shared(p), "{key} {p:?}");
                    assert!(
                        !mentions_computer(shared(p)),
                        "{key} {p:?} needs phone words"
                    );
                }
            }
            assert!(!names_this_computer(phone_copy(p)), "{key} {p:?}");
        }
        // The desktop's copy is unchanged by the phone's.
        for p in SyncProblem::ALL {
            let desktop = if key == "problems" {
                problem_copy_in(p, Wording::Computer)
            } else {
                command_copy_in(p, Wording::Computer)
            };
            assert_eq!(desktop, shared(p));
        }
    }
    let note = &phone["refused_note"];
    assert_eq!(refused_note_in(0, Wording::Phone), None);
    assert_eq!(
        refused_note_in(1, Wording::Phone).as_deref(),
        note["one"].as_str()
    );
    assert_eq!(
        refused_note_in(4, Wording::Phone),
        Some(note["many"].as_str().unwrap().replace("{count}", "4"))
    );
    assert_eq!(refused_note_in(1, Wording::Computer), refused_note(1));
    // The guard catches the desktop's notes (they say "this computer" and "your other
    // computers"), and the phone's pass it.
    for desktop in [REFUSED_NOTE_ONE, REFUSED_NOTE_MANY] {
        assert!(mentions_computer(desktop) && names_this_computer(desktop));
    }
    for phone_note in [PHONE_REFUSED_NOTE_ONE, PHONE_REFUSED_NOTE_MANY] {
        assert!(!mentions_computer(phone_note), "{phone_note}");
    }
    use earshot_runtime::sync::AddressRefused;
    assert_eq!(
        Some(address_copy_in(AddressRefused::NotHttps, Wording::Phone)),
        phone["address_not_https"].as_str()
    );
    for r in [
        AddressRefused::Empty,
        AddressRefused::TooLong,
        AddressRefused::NotAnAddress,
        AddressRefused::Credentials,
        AddressRefused::NotTheRoot,
    ] {
        assert_eq!(address_copy_in(r, Wording::Phone), r.copy());
        assert!(!mentions_computer(r.copy()));
    }
    assert_eq!(
        address_copy_in(AddressRefused::NotHttps, Wording::Computer),
        AddressRefused::NotHttps.copy()
    );
    for v in phone["screen"].as_object().unwrap().values() {
        let s = v.as_str().unwrap();
        assert!(
            !names_this_computer(s) && !s.contains('\u{2014}') && !s.contains("  "),
            "{s}"
        );
    }
}

/// T10.8d review: the phone's view carries the phone's words for the problem and the refused
/// note, the desktop's view the desktop's.
#[test]
fn sync_phone_view_uses_the_phone_problem_copy_and_refused_note() {
    let dir = TempDir::new("sync-phone-view");
    let svc = services(&dir);
    let vault = MemoryVault::default();
    let overview = || {
        let mut o = earshot_runtime::sync::sync_overview(&svc, &vault).unwrap();
        o.status.problem = Some(SyncProblem::Vault);
        o.status.refused = 3;
        o
    };
    let phone = view_of_in(overview(), false, Wording::Phone);
    assert_eq!(
        phone.problem.as_deref(),
        Some(problem_copy_in(SyncProblem::Vault, Wording::Phone))
    );
    assert_ne!(
        phone.problem.as_deref(),
        Some(problem_copy(SyncProblem::Vault))
    );
    assert_eq!(phone.refused_note, refused_note_in(3, Wording::Phone));
    assert!(phone.stopped);
    let desktop = view_of(overview(), false);
    assert_eq!(
        desktop.problem.as_deref(),
        Some(problem_copy(SyncProblem::Vault))
    );
    assert_eq!(desktop.refused_note, refused_note(3));
}

/// T10.8q: the one length rule for a device's name, used by the desktop's and the phone's rename:
/// the trimmed name counts in characters, up to the runtime's limit, and an empty name (back to
/// the device's own name) is accepted.
#[test]
fn sync_device_name_refusal_is_the_runtimes_limit_on_the_trimmed_name() {
    let max = earshot_runtime::sync::MAX_DEVICE_NAME;
    for ok in [
        String::new(),
        "   ".to_owned(),
        "Invented phone".to_owned(),
        "\u{e9}".repeat(max),
        format!("  {}  ", "x".repeat(max)),
    ] {
        assert_eq!(device_name_refusal(&ok), None, "{ok:?}");
    }
    for long in [
        "x".repeat(max + 1),
        format!(" {} ", "\u{e9}".repeat(max + 1)),
    ] {
        assert_eq!(
            device_name_refusal(&long),
            Some(DEVICE_NAME_TOO_LONG),
            "{long:?}"
        );
    }
}

/// T10.8q: the name a phone gives itself is written once, `PHONE_NAME`: the table's `own_name`
/// (the UI mock's phone default) is it, and the rename form's hint names it as the name an empty
/// field goes back to.
#[test]
fn sync_phone_own_name_is_the_runtimes_phone_name() {
    let table = table();
    let phone = &table["phone"];
    let own = earshot_runtime::sync::PHONE_NAME;
    assert_eq!(phone["own_name"].as_str(), Some(own));
    let hint = phone["screen"]["name_explained"].as_str().unwrap();
    assert!(
        hint.ends_with(&format!("Leave it empty to use {own}.")),
        "{hint}"
    );
    assert_eq!(
        earshot_runtime::sync::own_name(true, Some("Invented desk".into())),
        own
    );
}

/// T10.8q re-review: a rename answers success with the stored name when the read after the write
/// fails; a read failing before the write refuses and stores nothing (the control); a long name is
/// refused before anything is read.
#[test]
fn sync_device_name_then_read_answers_success_when_the_read_after_fails() {
    let dir = TempDir::new("sync-rename");
    let svc = services(&dir);
    let host = SyncHost::new(Arc::new(MemoryVault::default()) as Arc<dyn SyncVault>);
    let reads = std::cell::Cell::new(0);
    let second_fails = || {
        reads.set(reads.get() + 1);
        if reads.get() == 1 {
            view(&svc, &host).map_err(|_| "first read failed")
        } else {
            Err("invented read failure")
        }
    };
    let refused = |r: RenameRefused| match r {
        RenameRefused::TooLong => "too long",
        RenameRefused::Sync(_) => "store",
    };
    let saved =
        set_device_name_then_read(&svc, " Invented pocket ", second_fails, refused).unwrap();
    assert_eq!(reads.get(), 2, "read before and after the write");
    assert_eq!(saved.device_name, "Invented pocket");
    let stored = || {
        earshot_runtime::sync::sync_settings(&svc.store())
            .unwrap()
            .device_name
    };
    assert_eq!(stored(), "Invented pocket");
    reads.set(0);
    let back = set_device_name_then_read(&svc, "", second_fails, refused).unwrap();
    assert_eq!(back.device_name, earshot_runtime::sync::computer_name());
    assert_eq!(stored(), earshot_runtime::sync::computer_name());
    // Control: the first read failing refuses before anything is stored.
    let e = set_device_name_then_read(
        &svc,
        "Invented other",
        || Err::<SyncView, _>("invented read failure"),
        refused,
    )
    .unwrap_err();
    assert_eq!(e, "invented read failure");
    assert_eq!(stored(), earshot_runtime::sync::computer_name());
    // A long name is refused before any read.
    reads.set(0);
    let long = "x".repeat(earshot_runtime::sync::MAX_DEVICE_NAME + 1);
    assert_eq!(
        set_device_name_then_read(&svc, &long, second_fails, refused).unwrap_err(),
        "too long"
    );
    assert_eq!(reads.get(), 0);
}
