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
    let names_this_computer = |s: &str| s.to_lowercase().contains("this computer");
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
                        !names_this_computer(shared(p)),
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
        assert!(!names_this_computer(r.copy()));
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
