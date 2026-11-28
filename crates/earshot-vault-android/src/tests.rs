//! Host tests of [`SafVaultFs`] against [`FakeDocs`]: each export guarantee SAF cannot give
//! (crate docs) is checked where a provider renames, refuses, changes a name or races.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use earshot_store::VaultFs;

use crate::fake::{Clash, FakeDocs, ROOT};
use crate::{ASIDE_SUFFIX, SafVaultFs};

const VAULT: &str = "vault";
const TEMP: &str = ".note.md.1-0.earshot-tmp";

/// A vault holding the folder `Meetings`, and that folder's id.
fn vault() -> (SafVaultFs<FakeDocs>, String) {
    let fs = SafVaultFs::new(VAULT, FakeDocs::new());
    let dir = fs.documents().put_dir(ROOT, "Meetings");
    (fs, dir)
}

fn at(rel: &str) -> PathBuf {
    Path::new(VAULT).join(rel)
}

fn time(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

fn names(fs: &SafVaultFs<FakeDocs>, dir: &str) -> Vec<String> {
    fs.documents().names(dir)
}

#[test]
fn saf_write_new_creates_the_file_and_stat_and_read_see_it() {
    let (fs, dir) = vault();
    fs.write_new(&at("Meetings/note.md"), b"hello").unwrap();
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"hello");
    let st = fs.stat(&at("Meetings/note.md")).unwrap();
    assert_eq!((st.len, st.is_dir), (5, false));
    assert!(st.modified.unwrap() > time(1_792_000_000_000));
    assert_eq!(fs.read(&at("Meetings/note.md")).unwrap(), b"hello");
    assert_eq!(fs.read_head(&at("Meetings/note.md"), 2).unwrap(), b"he");
    assert!(fs.stat(&at("Meetings")).unwrap().is_dir);
    assert!(fs.stat(Path::new(VAULT)).unwrap().is_dir);
    assert_eq!(
        fs.stat(&at("Meetings/other.md")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn saf_write_new_on_a_taken_name_creates_nothing() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "Note.md", b"theirs", 1);
    for name in ["Note.md", "note.md", "NOTE.MD"] {
        let e = fs
            .write_new(&at(&format!("Meetings/{name}")), b"ours")
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{name}");
    }
    assert_eq!(fs.documents().calls("create"), 0);
    assert_eq!(names(&fs, &dir), ["Note.md"]);
    assert_eq!(fs.documents().content(&dir, "Note.md").unwrap(), b"theirs");
}

#[test]
fn saf_write_new_raced_removes_its_own_copy_and_answers_already_exists() {
    let (fs, dir) = vault();
    fs.documents().race(1, &dir, TEMP, b"theirs");
    let e = fs
        .write_new(&at(&format!("Meetings/{TEMP}")), b"ours")
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(
        names(&fs, &dir),
        [TEMP],
        "the copy at `name (1)` is removed"
    );
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"theirs");
}

#[test]
fn saf_write_new_raced_with_a_delete_that_fails_is_not_already_exists() {
    // The export retries another temp name on AlreadyExists: never after leaving a file.
    let (fs, dir) = vault();
    fs.documents().race(1, &dir, TEMP, b"theirs");
    fs.documents().fail_delete.set(true);
    let e = fs
        .write_new(&at(&format!("Meetings/{TEMP}")), b"ours")
        .unwrap_err();
    assert_ne!(e.kind(), ErrorKind::AlreadyExists);
}

#[test]
fn saf_write_new_with_a_name_the_provider_changes_is_invalid_input_and_leaves_nothing() {
    let (fs, dir) = vault();
    fs.documents().refused_char.set(Some('?'));
    let e = fs.write_new(&at("Meetings/a?b.md"), b"ours").unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_write_new_that_cannot_write_removes_the_document() {
    let (fs, dir) = vault();
    fs.documents().fail_write.set(true);
    let e = fs.write_new(&at("Meetings/note.md"), b"ours").unwrap_err();
    assert_ne!(e.kind(), ErrorKind::AlreadyExists);
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_write_new_into_a_missing_folder_is_not_found() {
    let (fs, _) = vault();
    let e = fs.write_new(&at("Missing/note.md"), b"ours").unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert_eq!(fs.documents().calls("create"), 0);
}

#[test]
fn saf_probe_reads_the_providers_clock_and_leaves_nothing() {
    let (fs, dir) = vault();
    let before = fs.documents().now_ms();
    let t = fs
        .probe(&at("Meetings/.earshot-probe-1-0.earshot-tmp"))
        .unwrap();
    assert!(
        t > time(before),
        "the time the provider stamped the probe with"
    );
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_probe_on_a_taken_or_raced_name_creates_nothing() {
    let (fs, dir) = vault();
    let probe = ".earshot-probe-1-0.earshot-tmp";
    fs.documents().put_file(&dir, probe, b"", 1);
    let e = fs.probe(&at(&format!("Meetings/{probe}"))).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(fs.documents().calls("create"), 0);

    let other = ".earshot-probe-1-1.earshot-tmp";
    fs.documents().race(1, &dir, other, b"");
    let e = fs.probe(&at(&format!("Meetings/{other}"))).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(names(&fs, &dir), [probe, other]);
}

#[test]
fn saf_probe_without_provider_times_has_no_clock_and_leaves_nothing() {
    let (fs, dir) = vault();
    fs.documents().times.set(false);
    assert!(
        fs.probe(&at("Meetings/.earshot-probe-1-0.earshot-tmp"))
            .is_err()
    );
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_rename_noreplace_moves_the_temp_to_a_free_name() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap();
    assert_eq!(names(&fs, &dir), ["note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"new");
}

#[test]
fn saf_rename_noreplace_onto_a_taken_name_moves_nothing() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().put_file(&dir, "Note.md", b"theirs", 1);
    for target in ["Note.md", "note.md"] {
        let e = fs
            .rename_noreplace(
                &at(&format!("Meetings/{TEMP}")),
                &at(&format!("Meetings/{target}")),
            )
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{target}");
    }
    assert_eq!(fs.documents().calls("rename"), 0);
    assert_eq!(names(&fs, &dir), [TEMP, "Note.md"]);
}

#[test]
fn saf_rename_noreplace_raced_before_naming_puts_the_temp_back() {
    // The newcomer took the name before the provider picked one: the rename lands elsewhere
    // (or is refused) and the newcomer is left as it was.
    for clash in [Clash::Rename, Clash::Refuse] {
        let (fs, dir) = vault();
        fs.documents().clash.set(clash);
        fs.documents().put_file(&dir, TEMP, b"new", 1);
        fs.documents().race(1, &dir, "note.md", b"theirs");
        let e = fs
            .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
            .unwrap_err();
        assert_eq!(e.kind(), ErrorKind::AlreadyExists, "{clash:?}");
        assert_eq!(names(&fs, &dir), [TEMP, "note.md"], "{clash:?}");
        assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"theirs");
        assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"new");
    }
}

#[test]
fn saf_rename_noreplace_raced_after_naming_replaces_the_newcomer_in_the_accepted_window() {
    // `buildUniqueFile`, then the newcomer, then `File.renameTo`: the named window (crate
    // docs). The rename answers success and the newcomer is gone.
    let (fs, dir) = vault();
    fs.documents().race_after_naming.set(true);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().race(1, &dir, "note.md", b"theirs");
    fs.rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap();
    assert_eq!(names(&fs, &dir), ["note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"new");
}

#[test]
fn saf_create_raced_after_naming_creates_nothing() {
    // `buildUniqueFile`, then the newcomer, then `createNewFile`: refused, nothing made.
    let (fs, dir) = vault();
    fs.documents().race_after_naming.set(true);
    fs.documents().race(1, &dir, TEMP, b"theirs");
    let e = fs
        .write_new(&at(&format!("Meetings/{TEMP}")), b"ours")
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(names(&fs, &dir), [TEMP]);
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"theirs");
}

#[test]
fn saf_rename_noreplace_whose_temp_cannot_go_back_deletes_it() {
    // The temp is the export's own: it never stays visible as `note (1).md`.
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().race(1, &dir, "note.md", b"theirs");
    fs.documents().race(2, &dir, TEMP, b"another");
    let e = fs
        .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(names(&fs, &dir), [TEMP, "note.md"]);
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"another");
}

#[test]
fn saf_rename_noreplace_onto_a_name_the_provider_changes_is_invalid_input() {
    let (fs, dir) = vault();
    fs.documents().refused_char.set(Some('?'));
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    let e = fs
        .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/a?b.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert_eq!(names(&fs, &dir), [TEMP]);
}

#[test]
fn saf_rename_and_replace_across_folders_are_unsupported() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().put_file(ROOT, "note.md", b"old", 1);
    let from = at(&format!("Meetings/{TEMP}"));
    let e = fs.rename_noreplace(&from, &at("other.md")).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    let e = fs.replace(&from, &at("note.md")).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported);
    assert_eq!(fs.documents().calls("rename"), 0);
}

#[test]
fn saf_replace_swaps_the_whole_note_and_leaves_no_aside_copy() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap();
    assert_eq!(names(&fs, &dir), ["note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"new");
    // Never a mix: the note is only ever renamed, never written in place.
    assert_eq!(fs.documents().calls("write"), 0);
}

#[test]
fn saf_replace_raced_in_the_gap_keeps_every_copy_visible() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    // Appears after the old note went aside, before the temp takes its name.
    fs.documents().race(2, &dir, "note.md", b"theirs");
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(names(&fs, &dir), [TEMP, "note (1).md", "note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"theirs");
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"new");
    assert_eq!(fs.documents().content(&dir, "note (1).md").unwrap(), b"old");
}

#[test]
fn saf_replace_whose_old_note_cannot_come_back_keeps_it_under_a_name_no_sweep_removes() {
    let (fs, dir) = vault();
    fs.documents().clash.set(Clash::Refuse);
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().race(2, &dir, "note.md", b"theirs");
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    let all = names(&fs, &dir);
    let aside: Vec<&String> = all.iter().filter(|n| n.ends_with(ASIDE_SUFFIX)).collect();
    assert_eq!(aside.len(), 1, "{all:?}");
    assert!(aside[0].starts_with(".note.md."));
    assert!(!aside[0].ends_with(".earshot-tmp"), "never a temp name");
    assert_eq!(fs.documents().content(&dir, aside[0]).unwrap(), b"old");
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"theirs");
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"new");
}

#[test]
fn saf_replace_of_a_missing_note_moves_nothing() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert_eq!(names(&fs, &dir), [TEMP]);
}

#[test]
fn saf_list_offers_only_kept_names_with_the_providers_times() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"t", 1_792_000_005_000);
    fs.documents()
        .put_file(&dir, "note.md", b"n", 1_792_000_006_000);
    let keep = |n: &std::ffi::OsStr| n.to_string_lossy().ends_with(".earshot-tmp");
    let listed = fs.list(&at("Meetings"), &keep).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, TEMP);
    assert_eq!(listed[0].modified, Some(time(1_792_000_005_000)));

    fs.documents().times.set(false);
    let listed = fs.list(&at("Meetings"), &keep).unwrap();
    assert_eq!(listed[0].modified, None);
    assert!(fs.list(&at("Missing"), &keep).is_err());
}

#[test]
fn saf_create_dir_all_makes_missing_folders_and_keeps_existing_ones() {
    let (fs, dir) = vault();
    fs.create_dir_all(&at("Meetings/Work/Team")).unwrap();
    let work = fs.documents().dir_id(&dir, "Work").unwrap();
    assert!(fs.documents().dir_id(&work, "Team").is_some());
    let created = fs.documents().calls("create");
    fs.create_dir_all(&at("Meetings/Work/Team")).unwrap();
    fs.create_dir_all(Path::new(VAULT)).unwrap();
    assert_eq!(fs.documents().calls("create"), created);
}

#[test]
fn saf_create_dir_all_raced_uses_the_folder_that_appeared() {
    let (fs, dir) = vault();
    fs.documents().race_dir(1, &dir, "Work");
    fs.create_dir_all(&at("Meetings/Work")).unwrap();
    assert_eq!(names(&fs, &dir), ["Work"]);
    fs.write_new(&at("Meetings/Work/note.md"), b"ours").unwrap();
}

#[test]
fn saf_create_dir_all_through_a_file_fails() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "Work", b"a file", 1);
    assert!(fs.create_dir_all(&at("Meetings/Work/Team")).is_err());
    assert_eq!(names(&fs, &dir), ["Work"]);
}

#[test]
fn saf_paths_outside_the_vault_or_with_other_components_are_invalid_input() {
    let (fs, _) = vault();
    for p in [
        PathBuf::from("elsewhere/note.md"),
        at("Meetings/../note.md"),
        at("../note.md"),
    ] {
        let e = fs.stat(&p).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidInput, "{}", p.display());
    }
    assert_eq!(
        fs.write_new(Path::new(VAULT), b"x").unwrap_err().kind(),
        ErrorKind::InvalidInput,
        "the vault itself is not a file"
    );
}

#[test]
fn saf_a_name_two_documents_share_exists_but_cannot_be_read_and_counts_as_taken() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "dup.md", b"a", 1);
    fs.documents().put_file(&dir, "Dup.md", b"b", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    // Two in another case than asked, and no exact one: the name is shared.
    let st = fs.stat(&at("Meetings/DUP.md")).unwrap();
    assert!(!st.is_dir);
    assert!(st.modified.is_err(), "no usable time");
    assert!(fs.read(&at("Meetings/DUP.md")).is_err());
    assert!(fs.read_head(&at("Meetings/DUP.md"), 9).is_err());
    // An exact one wins over a case variant.
    assert_eq!(fs.read(&at("Meetings/Dup.md")).unwrap(), b"b");
    fs.documents().put_file(&dir, "dup.md", b"c", 1);
    assert!(fs.stat(&at("Meetings/dup.md")).unwrap().modified.is_err());
    assert!(fs.read(&at("Meetings/dup.md")).is_err());
    assert_eq!(
        fs.write_new(&at("Meetings/dup.md"), b"x")
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        fs.rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/dup.md"))
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
}

#[test]
fn saf_sync_dir_checks_the_folder_only() {
    let (fs, _) = vault();
    fs.sync_dir(&at("Meetings")).unwrap();
    fs.sync_dir(Path::new(VAULT)).unwrap();
    assert_eq!(
        fs.sync_dir(&at("Missing")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn saf_remove_deletes_a_file_but_never_a_folder() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"t", 1);
    fs.remove(&at(&format!("Meetings/{TEMP}"))).unwrap();
    assert!(names(&fs, &dir).is_empty());
    assert!(fs.remove(&at("Meetings")).is_err());
    assert!(fs.documents().dir_id(ROOT, "Meetings").is_some());
}

#[test]
fn saf_errors_never_carry_a_document_name() {
    let (fs, dir) = vault();
    let secret = "Quarterly secret plan.md";
    fs.documents().put_file(&dir, secret, b"x", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    let errors = [
        fs.write_new(&at(&format!("Meetings/{secret}")), b"x")
            .unwrap_err(),
        fs.stat(&at("Meetings/Missing secret.md")).unwrap_err(),
        fs.stat(&at("elsewhere/secret.md")).unwrap_err(),
        fs.rename_noreplace(
            &at(&format!("Meetings/{TEMP}")),
            &at(&format!("Meetings/{secret}")),
        )
        .unwrap_err(),
        fs.replace(&at(&format!("Meetings/{TEMP}")), &at("Missing secret.md"))
            .unwrap_err(),
    ];
    for e in errors {
        assert!(!e.to_string().contains("secret"), "{e}");
    }
}

#[test]
fn saf_provider_errors_keep_their_kind_and_lose_their_text() {
    // Every fake error names the document; none of that text may reach a result.
    let secret = "Quarterly secret plan.md";
    let check = |e: std::io::Error, kind: ErrorKind| {
        assert_eq!(e.kind(), kind, "{e}");
        assert!(!e.to_string().contains("secret"), "{e}");
        assert!(!e.to_string().contains("provider:"), "{e}");
    };
    let (fs, dir) = vault();
    fs.documents().fail_write.set(true);
    check(
        fs.write_new(&at(&format!("Meetings/{secret}")), b"x")
            .unwrap_err(),
        ErrorKind::Other,
    );
    fs.documents().fail_write.set(false);

    fs.documents().fail_change(1);
    check(
        fs.write_new(&at(&format!("Meetings/{secret}")), b"x")
            .unwrap_err(),
        ErrorKind::Other,
    );

    fs.documents().put_file(&dir, secret, b"x", 1);
    fs.documents().fail_delete.set(true);
    check(
        fs.remove(&at(&format!("Meetings/{secret}"))).unwrap_err(),
        ErrorKind::Other,
    );
    fs.documents().fail_delete.set(false);

    fs.documents().fail_children_after(1);
    check(
        fs.stat(&at(&format!("Meetings/{secret}"))).unwrap_err(),
        ErrorKind::Other,
    );
}

#[test]
fn saf_a_provider_error_on_create_with_the_name_free_passes_through() {
    let (fs, dir) = vault();
    fs.documents().fail_change(1);
    let e = fs.write_new(&at("Meetings/note.md"), b"x").unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Other);
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_a_provider_error_on_rename_with_the_name_free_passes_through() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().fail_change(1);
    let e = fs
        .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Other);
    assert_eq!(names(&fs, &dir), [TEMP]);
}

#[test]
fn saf_replace_whose_second_rename_fails_puts_the_old_note_back() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().fail_change(2);
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Other);
    assert_eq!(names(&fs, &dir), [TEMP, "note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"old");
    assert_eq!(fs.documents().content(&dir, TEMP).unwrap(), b"new");
}

#[test]
fn saf_replace_whose_aside_rename_lands_elsewhere_moves_the_note_back() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().land_elsewhere(1);
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Other);
    assert_eq!(names(&fs, &dir), [TEMP, "note.md"]);
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"old");
}

#[test]
fn saf_replace_whose_aside_delete_fails_still_succeeds_and_keeps_the_copy_hidden() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().fail_delete.set(true);
    fs.replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap();
    let all = names(&fs, &dir);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[0].starts_with(".note.md.") && all[0].ends_with(ASIDE_SUFFIX));
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"new");
}

#[test]
fn saf_rename_noreplace_whose_put_back_and_delete_both_fail_leaves_a_visible_copy() {
    // The named outcome (crate docs): the temp's content stays at `note (1).md`.
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().race(1, &dir, "note.md", b"theirs");
    fs.documents().fail_change(2);
    fs.documents().fail_delete.set(true);
    let e = fs
        .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    assert_eq!(names(&fs, &dir), ["note (1).md", "note.md"]);
    assert_eq!(fs.documents().content(&dir, "note (1).md").unwrap(), b"new");
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"theirs");
}

#[test]
fn saf_a_landing_elsewhere_with_an_unreadable_folder_counts_as_taken() {
    // root (walk), Meetings (taken), then the delete; the listing after it fails.
    let (fs, dir) = vault();
    fs.documents().land_elsewhere(1);
    fs.documents().fail_children_after(2);
    let e = fs.write_new(&at("Meetings/note.md"), b"x").unwrap_err();
    assert_eq!(e.kind(), ErrorKind::AlreadyExists);
    fs.documents().fail_children_after(usize::MAX);
    assert!(names(&fs, &dir).is_empty(), "the copy made was removed");
}

#[test]
fn saf_a_name_past_the_providers_limit_is_invalid_input_and_leaves_nothing() {
    let (fs, dir) = vault();
    let long = format!("{}.md", "a".repeat(300));
    let e = fs
        .write_new(&at(&format!("Meetings/{long}")), b"x")
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::InvalidInput);
    assert!(names(&fs, &dir).is_empty());
}

#[test]
fn saf_a_name_in_another_case_refers_to_the_one_document() {
    let (fs, dir) = vault();
    fs.documents()
        .put_file(&dir, "Note.md", b"theirs", 1_792_000_000_000);
    assert_eq!(fs.stat(&at("Meetings/note.md")).unwrap().len, 6);
    assert_eq!(fs.read(&at("Meetings/NOTE.md")).unwrap(), b"theirs");
    fs.create_dir_all(&at("meetings/Work")).unwrap();
    assert_eq!(
        names(&fs, ROOT),
        ["Meetings"],
        "the folder in another case is used"
    );
}

#[test]
fn saf_fake_lands_like_android() {
    // A created file's clash appends to the whole name, a rename's goes before the extension.
    let (fs, dir) = vault();
    let docs = fs.documents();
    docs.put_file(&dir, "note.md", b"", 1);
    use crate::Documents;
    assert_eq!(
        docs.create(&dir, "note.md", false).unwrap().name,
        "note.md (1)"
    );
    let id = docs.put_file(&dir, "x.md", b"", 1);
    assert_eq!(docs.rename(&id, "note.md").unwrap().name, "note (1).md");
    // A rename to its own name counts the name as taken.
    let me = docs.put_file(&dir, "self.md", b"", 1);
    assert_eq!(docs.rename(&me, "self.md").unwrap().name, "self (1).md");
    // Deleting what is gone succeeds.
    docs.delete(&dir, "doc-gone").unwrap();
    // Past 255 bytes: trimmed with an ellipsis in the middle.
    let long = docs.create(&dir, &"b".repeat(300), false).unwrap().name;
    assert_eq!(long.len(), 255);
    assert!(long.contains('\u{2026}'));
}

#[test]
fn saf_validate_vault_accepts_the_tree_through_the_seam() {
    let (fs, dir) = vault();
    earshot_store::validate_vault(&fs, Path::new(VAULT)).unwrap();
    earshot_store::validate_vault(&fs, &at("Meetings")).unwrap();
    assert!(earshot_store::validate_vault(&fs, &at("Missing")).is_err());
    assert!(names(&fs, &dir).is_empty(), "the probe is gone");
    // No times, no folder clock: the export refuses the vault rather than guess.
    fs.documents().times.set(false);
    assert!(earshot_store::validate_vault(&fs, Path::new(VAULT)).is_err());
}

#[test]
fn saf_stat_and_read_change_nothing() {
    // An aside copy with no note: only the export's `recover_note` puts it back.
    let (fs, dir) = vault();
    fs.documents()
        .put_file(&dir, &format!(".A.md.1-0{ASIDE_SUFFIX}"), b"old", 1);
    assert_eq!(
        fs.stat(&at("Meetings/A.md")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert!(fs.read(&at("Meetings/A.md")).is_err());
    for op in ["create", "rename", "delete", "write"] {
        assert_eq!(fs.documents().calls(op), 0, "{op}");
    }
}

#[test]
fn saf_recover_note_puts_the_newest_aside_back_and_deletes_the_rest() {
    let (fs, dir) = vault();
    let older = format!(".A.md.1-0{ASIDE_SUFFIX}");
    let newer = format!(".A.md.1-1{ASIDE_SUFFIX}");
    fs.documents()
        .put_file(&dir, &older, b"older", 1_792_000_000_000);
    fs.documents()
        .put_file(&dir, &newer, b"newer", 1_792_000_001_000);
    fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
    assert_eq!(names(&fs, &dir), ["A.md"]);
    assert_eq!(fs.documents().content(&dir, "A.md").unwrap(), b"newer");
}

#[test]
fn saf_recover_note_whose_aside_lands_elsewhere_keeps_every_copy() {
    let (fs, dir) = vault();
    let older = format!(".A.md.1-0{ASIDE_SUFFIX}");
    let newer = format!(".A.md.1-1{ASIDE_SUFFIX}");
    fs.documents()
        .put_file(&dir, &older, b"older", 1_792_000_000_000);
    fs.documents()
        .put_file(&dir, &newer, b"newer", 1_792_000_001_000);
    fs.documents().land_elsewhere(1);
    fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
    assert_eq!(fs.documents().calls("delete"), 0);
    assert_eq!(names(&fs, &dir).len(), 2);
}

#[test]
fn saf_recover_note_beside_a_note_deletes_every_aside_and_creates_nothing() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "A.md", b"new", 1);
    fs.documents()
        .put_file(&dir, &format!(".A.md.1-0{ASIDE_SUFFIX}"), b"old", 1);
    fs.documents().fail_delete.set(true);
    fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
    assert_eq!(
        names(&fs, &dir).len(),
        2,
        "a failed delete leaves it for next time"
    );
    assert_eq!(fs.documents().calls("create"), 0, "no probe, no clock");
    fs.documents().fail_delete.set(false);
    fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
    assert_eq!(names(&fs, &dir), ["A.md"]);
    assert_eq!(fs.documents().calls("create"), 0);
    assert_eq!(fs.documents().content(&dir, "A.md").unwrap(), b"new");
}

#[test]
fn saf_recover_note_takes_only_its_own_aside_copies() {
    let (fs, dir) = vault();
    let others = [
        format!(".A.md.B.md.1-0{ASIDE_SUFFIX}"),
        format!(".A.md.x-1{ASIDE_SUFFIX}"),
        format!(".A.md.1-{ASIDE_SUFFIX}"),
        ".A.md.1-0.earshot-tmp".to_owned(),
    ];
    for o in &others {
        fs.documents().put_file(&dir, o, b"not A's", 1);
    }
    fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
    let mut want: Vec<String> = others.to_vec();
    want.sort();
    assert_eq!(names(&fs, &dir), want);
    for op in ["rename", "delete"] {
        assert_eq!(fs.documents().calls(op), 0, "{op}");
    }
}

#[test]
fn saf_recover_note_in_a_missing_folder_is_nothing_to_recover() {
    let (fs, _) = vault();
    fs.recover_note(&at("Missing/A.md"), &|_| true).unwrap();
}

#[test]
fn saf_recover_note_on_a_temp_or_aside_path_moves_nothing() {
    // Names shaped like asides of a temp or of an aside: the guard alone keeps them still.
    let (fs, dir) = vault();
    let aside = format!(".A.md.1-0{ASIDE_SUFFIX}");
    let of_temp = format!(".{TEMP}.2-0{ASIDE_SUFFIX}");
    let of_aside = format!(".{aside}.3-0{ASIDE_SUFFIX}");
    fs.documents()
        .put_file(&dir, &of_temp, b"x", 1_792_000_000_000);
    fs.documents()
        .put_file(&dir, &of_aside, b"y", 1_792_000_000_000);
    fs.recover_note(&at(&format!("Meetings/{TEMP}")), &|_| true)
        .unwrap();
    fs.recover_note(&at(&format!("Meetings/{aside}")), &|_| true)
        .unwrap();
    for op in ["rename", "delete"] {
        assert_eq!(fs.documents().calls(op), 0, "{op}");
    }
}

/// The export's test: the file at `p` starts with "mine".
fn mine(fs: &SafVaultFs<FakeDocs>) -> impl Fn(&Path) -> bool + '_ {
    move |p| fs.read_head(p, 4).is_ok_and(|b| b == b"mine")
}

#[test]
fn saf_recover_note_beside_another_meetings_note_touches_nothing() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "A.md", b"theirs, new", 1);
    fs.documents()
        .put_file(&dir, &format!(".A.md.1-0{ASIDE_SUFFIX}"), b"theirs, old", 1);
    fs.documents()
        .put_file(&dir, &format!(".A.md.1-1{ASIDE_SUFFIX}"), b"mine, old", 1);
    fs.recover_note(&at("Meetings/A.md"), &mine(&fs)).unwrap();
    assert_eq!(names(&fs, &dir).len(), 3);
    for op in ["rename", "delete"] {
        assert_eq!(fs.documents().calls(op), 0, "{op}");
    }
}

#[test]
fn saf_recover_note_takes_only_this_meetings_aside_copies() {
    let (fs, dir) = vault();
    let theirs = format!(".A.md.1-0{ASIDE_SUFFIX}");
    let ours = format!(".A.md.1-1{ASIDE_SUFFIX}");
    fs.documents()
        .put_file(&dir, &theirs, b"theirs", 1_792_000_009_000);
    fs.documents()
        .put_file(&dir, &ours, b"mine, old", 1_792_000_001_000);
    // No note: this meeting's copy comes back although another meeting's is newer.
    fs.recover_note(&at("Meetings/A.md"), &mine(&fs)).unwrap();
    assert_eq!(fs.documents().content(&dir, "A.md").unwrap(), b"mine, old");
    assert_eq!(fs.documents().content(&dir, &theirs).unwrap(), b"theirs");
    // Beside this meeting's note: another meeting's copy is still not deleted.
    fs.recover_note(&at("Meetings/A.md"), &mine(&fs)).unwrap();
    assert_eq!(names(&fs, &dir), [theirs, "A.md".to_owned()]);
}

#[test]
fn saf_recover_note_with_times_missing_or_tied_restores_one_and_keeps_the_rest() {
    for (a, b) in [
        (None, None),
        (Some(5), Some(5)),
        (Some(0), None),
        (Some(7), None),
    ] {
        let (fs, dir) = vault();
        let first = format!(".A.md.1-0{ASIDE_SUFFIX}");
        let second = format!(".A.md.1-1{ASIDE_SUFFIX}");
        let at_ms =
            |t: Option<i64>| t.map_or(0, |t| if t == 0 { 0 } else { 1_792_000_000_000 + t });
        fs.documents().put_file(&dir, &first, b"first", at_ms(a));
        fs.documents().put_file(&dir, &second, b"second", at_ms(b));
        fs.recover_note(&at("Meetings/A.md"), &|_| true).unwrap();
        let all = names(&fs, &dir);
        assert!(all.contains(&"A.md".to_owned()), "{a:?} {b:?}: {all:?}");
        let kept = if a == Some(7) { 1 } else { 2 };
        assert_eq!(all.len(), kept, "{a:?} {b:?}: {all:?}");
        if a == Some(7) {
            assert_eq!(fs.documents().content(&dir, "A.md").unwrap(), b"first");
        }
    }
}

#[test]
fn saf_write_new_whose_create_leaves_a_document_is_never_already_exists() {
    // The export retries another name on AlreadyExists: never past a file it may have made.
    let (fs, dir) = vault();
    fs.documents().leave_on_create.set(true);
    let e = fs.write_new(&at("Meetings/note.md"), b"ours").unwrap_err();
    assert_ne!(e.kind(), ErrorKind::AlreadyExists);
    assert!(crate::is_left_behind(&e));
    assert_eq!(names(&fs, &dir), ["note.md"], "something was left");
    assert!(!e.to_string().contains("note"), "{e}");
}

#[test]
fn saf_rename_noreplace_whose_rename_leaves_a_document_is_never_already_exists() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().leave_on_rename.set(Some(1));
    let e = fs
        .rename_noreplace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_ne!(e.kind(), ErrorKind::AlreadyExists);
    assert!(crate::is_left_behind(&e));
    assert_eq!(names(&fs, &dir), ["note.md"], "it moved");
}

#[test]
fn saf_replace_whose_second_rename_leaves_keeps_the_old_note_aside_for_recovery() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "note.md", b"old", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    fs.documents().leave_on_rename.set(Some(2));
    let e = fs
        .replace(&at(&format!("Meetings/{TEMP}")), &at("Meetings/note.md"))
        .unwrap_err();
    assert_ne!(e.kind(), ErrorKind::AlreadyExists);
    assert!(crate::is_left_behind(&e));
    let all = names(&fs, &dir);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(
        all[0].ends_with(ASIDE_SUFFIX),
        "the old note is aside, not restored over"
    );
    assert_eq!(fs.documents().content(&dir, "note.md").unwrap(), b"new");
    // The next export's recovery finds this meeting's note in place and drops the copy.
    fs.recover_note(&at("Meetings/note.md"), &|_| true).unwrap();
    assert_eq!(names(&fs, &dir), ["note.md"]);
}
