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
fn saf_rename_noreplace_raced_never_replaces_and_puts_the_temp_back() {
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
fn saf_two_documents_with_one_name_cannot_be_read_and_count_as_taken() {
    let (fs, dir) = vault();
    fs.documents().put_file(&dir, "dup.md", b"a", 1);
    fs.documents().put_file(&dir, "dup.md", b"b", 1);
    fs.documents().put_file(&dir, TEMP, b"new", 1);
    assert!(fs.stat(&at("Meetings/dup.md")).is_err());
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
