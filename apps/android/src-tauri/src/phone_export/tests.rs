//! The phone's export (T10.5c) over the real store and export, a fake plugin, and a vault
//! backend that is a temp folder through `StdVaultFs` (the seam the phone's `SafVaultFs` fills).
//! Every name contains `phone_export`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use earshot_runtime::phone_vault::PhoneVault;
use earshot_runtime::{RuntimeError, os_seeded_rng};
use earshot_store::{StdVaultFs, StoreError};

use super::*;
use crate::open_services;
use crate::vault_folder::PickRefusal;

const TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3ANotes";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "earshot-android-phone-export-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The plugin: ready or not, the grants it holds, and every share it was given.
struct FakeBridge {
    ready: bool,
    held: bool,
    share_fails: bool,
    shared: Mutex<Vec<ShareArgs>>,
}

impl FakeBridge {
    fn new() -> Self {
        Self {
            ready: true,
            held: true,
            share_fails: false,
            shared: Mutex::new(Vec::new()),
        }
    }
    fn shared(&self) -> Vec<ShareArgs> {
        self.shared.lock().unwrap().clone()
    }
}

impl VaultBridge for FakeBridge {
    fn ready(&self) -> bool {
        self.ready
    }
    fn choose(&self) -> Result<String, PickRefusal> {
        panic!("an export never opens the picker")
    }
    fn grant_held(&self, uri: &str) -> bool {
        assert_eq!(uri, TREE, "the kept folder's grant is asked about");
        self.held
    }
    fn release(&self, _uri: &str) {
        panic!("an export never releases a grant")
    }
    fn release_others(&self, _keep: Option<&str>) {
        panic!("an export never releases a grant")
    }
    fn share(&self, args: ShareArgs) -> Result<(), PickRefusal> {
        self.shared.lock().unwrap().push(args);
        if self.share_fails {
            Err(PickRefusal::Failed)
        } else {
            Ok(())
        }
    }
}

/// The kept folder, or a store that fails.
struct FakeRecords {
    kept: Option<PhoneVault>,
    fails: bool,
}

impl FakeRecords {
    fn none() -> Self {
        Self {
            kept: None,
            fails: false,
        }
    }
    fn chosen() -> Self {
        Self {
            kept: Some(PhoneVault::new(TREE, "Notes").unwrap()),
            fails: false,
        }
    }
}

impl Records for FakeRecords {
    fn kept(&self) -> Result<Option<PhoneVault>, StoreFailed> {
        if self.fails {
            return Err(StoreFailed);
        }
        Ok(self.kept.clone())
    }
    fn keep(&self, _vault: &PhoneVault) -> Result<(), StoreFailed> {
        panic!("an export never keeps a folder")
    }
    fn forget(&self) -> Result<(), StoreFailed> {
        panic!("an export never forgets the folder")
    }
}

/// The tree as a temp folder (`root`), counting runs; `attaches: false` stands for a thread
/// the Java VM would not attach.
struct TempTree {
    root: PathBuf,
    attaches: bool,
    runs: AtomicUsize,
}

impl TempTree {
    fn at(root: PathBuf) -> Self {
        Self {
            root,
            attaches: true,
            runs: AtomicUsize::new(0),
        }
    }
    fn runs(&self) -> usize {
        self.runs.load(Ordering::Relaxed)
    }
}

impl TreeVault for TempTree {
    fn run(
        &self,
        uri: &str,
        export: &mut dyn FnMut(&dyn VaultFs, &Path) -> Exported,
    ) -> Option<Exported> {
        assert_eq!(uri, TREE, "the kept folder is written to");
        if !self.attaches {
            return None;
        }
        self.runs.fetch_add(1, Ordering::Relaxed);
        Some(export(&StdVaultFs, &self.root))
    }
}

struct World {
    _dir: TempDir,
    services: Services,
    meeting: EntityId,
    vault: PathBuf,
}

fn world() -> World {
    let dir = TempDir::new();
    let services = open_services(&dir.0.join("app-data")).unwrap();
    let meeting = earshot_views_testkit::call_meeting(&services, 3).meeting;
    let vault = dir.0.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    World {
        _dir: dir,
        services,
        meeting,
        vault,
    }
}

fn exported(w: &World) -> bool {
    earshot_runtime::export::was_exported(&w.services.store(), w.meeting).unwrap()
}

#[test]
fn phone_export_with_a_folder_writes_the_note_in_one_run_and_records_it() {
    let w = world();
    let (bridge, tree) = (FakeBridge::new(), TempTree::at(w.vault.clone()));
    let done = export(
        &w.services,
        w.meeting,
        &FakeRecords::chosen(),
        &bridge,
        &tree,
        &mut os_seeded_rng(),
    )
    .unwrap();
    let path = done.note_path.expect("written to the vault folder");
    assert!(path.starts_with("Meetings/"), "{path}");
    assert_eq!(tree.runs(), 1, "one attached run");
    let note = w.vault.join(&path);
    let written = std::fs::read_to_string(&note).unwrap();
    let rendered =
        earshot_runtime::export::render_note(&w.services, w.meeting, &ExportOptions::default())
            .unwrap();
    assert_eq!(written, rendered.to_file(), "the desktop's note, unchanged");
    assert!(
        exported(&w),
        "the export record the re-export question reads"
    );
    assert!(bridge.shared().is_empty(), "nothing shared");
}

#[test]
fn phone_export_into_the_desktops_default_subfolder() {
    assert_eq!(PHONE_EXPORT_FOLDER, "Meetings");
    assert_eq!(PHONE_EXPORT_FOLDER, ExportOptions::default().folder);
}

#[test]
fn phone_export_without_a_folder_shares_the_rendered_note_and_records_nothing() {
    let w = world();
    let (bridge, tree) = (FakeBridge::new(), TempTree::at(w.vault.clone()));
    let done = export(
        &w.services,
        w.meeting,
        &FakeRecords::none(),
        &bridge,
        &tree,
        &mut os_seeded_rng(),
    )
    .unwrap();
    assert_eq!(done, PhoneExportDone { note_path: None });
    let note =
        earshot_runtime::export::render_note(&w.services, w.meeting, &ExportOptions::default())
            .unwrap();
    let shared = bridge.shared();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].text, note.to_file());
    let file_name = note.path.as_str().rsplit('/').next().unwrap();
    assert_eq!(format!("{}.md", shared[0].title), file_name);
    assert_eq!(tree.runs(), 0, "no vault is touched");
    assert!(!exported(&w), "a share writes no export record");
}

#[test]
fn phone_export_refuses_a_folder_it_cannot_reach_before_writing() {
    let w = world();
    let not_ready = FakeBridge {
        ready: false,
        ..FakeBridge::new()
    };
    let not_held = FakeBridge {
        held: false,
        ..FakeBridge::new()
    };
    for bridge in [not_ready, not_held] {
        let tree = TempTree::at(w.vault.clone());
        let e = export(
            &w.services,
            w.meeting,
            &FakeRecords::chosen(),
            &bridge,
            &tree,
            &mut os_seeded_rng(),
        )
        .unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            ("vault_unusable", EXPORT_VAULT_COPY)
        );
        assert_eq!(tree.runs(), 0);
        assert!(bridge.shared().is_empty(), "never shared instead");
    }
    // A thread that cannot attach writes nothing either.
    let tree = TempTree {
        attaches: false,
        ..TempTree::at(w.vault.clone())
    };
    let e = export(
        &w.services,
        w.meeting,
        &FakeRecords::chosen(),
        &FakeBridge::new(),
        &tree,
        &mut os_seeded_rng(),
    )
    .unwrap_err();
    assert_eq!(e.message, EXPORT_VAULT_COPY);
    assert!(!exported(&w));
}

#[test]
fn phone_export_a_vault_that_cannot_be_written_is_fixed_copy_without_a_path() {
    let w = world();
    let gone = w.vault.join("not-there");
    let tree = TempTree::at(gone);
    let e = export(
        &w.services,
        w.meeting,
        &FakeRecords::chosen(),
        &FakeBridge::new(),
        &tree,
        &mut os_seeded_rng(),
    )
    .unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("vault_unusable", EXPORT_VAULT_COPY, false)
    );
    assert_eq!(tree.runs(), 1);
    assert!(!exported(&w));
}

#[test]
fn phone_export_a_share_sheet_that_does_not_open_is_fixed_copy() {
    let w = world();
    let bridge = FakeBridge {
        share_fails: true,
        ..FakeBridge::new()
    };
    let e = export(
        &w.services,
        w.meeting,
        &FakeRecords::none(),
        &bridge,
        &TempTree::at(w.vault.clone()),
        &mut os_seeded_rng(),
    )
    .unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("share_failed", SHARE_FAILED_COPY, true)
    );
}

#[test]
fn phone_export_an_unknown_meeting_or_unreadable_record_is_fixed_copy() {
    let w = world();
    let unknown = EntityId::from_bytes([9; 16]);
    for records in [FakeRecords::none(), FakeRecords::chosen()] {
        let e = export(
            &w.services,
            unknown,
            &records,
            &FakeBridge::new(),
            &TempTree::at(w.vault.clone()),
            &mut os_seeded_rng(),
        )
        .unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            ("internal", EXPORT_FAILED_COPY)
        );
    }
    let failing = FakeRecords {
        fails: true,
        ..FakeRecords::none()
    };
    let bridge = FakeBridge::new();
    let e = export(
        &w.services,
        w.meeting,
        &failing,
        &bridge,
        &TempTree::at(w.vault.clone()),
        &mut os_seeded_rng(),
    )
    .unwrap_err();
    assert_eq!(e.message, EXPORT_FAILED_COPY);
    assert!(
        bridge.shared().is_empty(),
        "an unreadable record is never a share"
    );
}

#[test]
fn phone_export_errors_are_chosen_by_kind() {
    let busy = export_error(RuntimeError::MeetingBusy(EntityId::from_bytes([1; 16])));
    assert_eq!(
        (busy.kind.as_str(), busy.message.as_str(), busy.retryable),
        ("meeting_busy", crate::MEETING_BUSY_COPY, true)
    );
    for retryable in [
        StoreError::ConcurrentEdit(PathBuf::from("/vault/Meetings/an invented note.md")),
        StoreError::Busy("an invented reason".into()),
    ] {
        let e = export_error(RuntimeError::Store(retryable));
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            ("busy", EXPORT_TRY_AGAIN_COPY, true)
        );
    }
    let other = export_error(RuntimeError::Internal("an invented reason"));
    assert_eq!(other.message, EXPORT_FAILED_COPY);
    assert!(!other.message.contains("invented"));
}

#[test]
fn phone_export_share_title_is_the_notes_file_name() {
    assert_eq!(
        share_title("Meetings/2026-11-29 Weekly.md"),
        "2026-11-29 Weekly"
    );
    assert_eq!(share_title("Top.md"), "Top");
    assert_eq!(share_title("Meetings/No suffix"), "No suffix");
}

#[test]
fn phone_export_done_shape_is_the_shared_fixture() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/ui/phone_export_done_cases.json"
    ))
    .unwrap();
    let cases = table["cases"].as_array().unwrap();
    let views = [
        PhoneExportDone { note_path: None },
        PhoneExportDone {
            note_path: Some("Meetings/2026-11-29 Weekly.md".into()),
        },
    ];
    assert_eq!(cases.len(), views.len());
    for (case, view) in cases.iter().zip(views) {
        assert_eq!(&serde_json::to_value(&view).unwrap(), case);
        assert_eq!(
            serde_json::from_value::<PhoneExportDone>(case.clone()).unwrap(),
            view
        );
    }
    assert!(serde_json::from_str::<PhoneExportDone>(r#"{"note_path":null,"x":1}"#).is_err());
}
