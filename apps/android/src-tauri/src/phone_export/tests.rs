//! The phone's export (T10.5c) over the real store and export, a fake plugin, and a vault
//! backend that is a temp folder through `StdVaultFs` (the seam the phone's `SafVaultFs` fills).
//! Every name contains `phone_export`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use earshot_core::asr::{MeetingTime, Segment};
use earshot_core::capture::TrackId;
use earshot_core::diar::SpeakerRole;
use earshot_core::model::{
    ClockDomain, Meeting, MeetingRepo, SegmentRow, Speaker, Stamp, Track, TranscriptPass,
};
use earshot_core::prompt::Template;
use earshot_runtime::phone_vault::PhoneVault;
use earshot_runtime::{RuntimeError, os_seeded_rng};
use earshot_store::{StdVaultFs, StoreError};

use super::*;
use crate::open_services;
use crate::vault_folder::{PickRefusal, ShareFileArgs};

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
    /// What a failing file share answers.
    file_refusal: PickRefusal,
    shared: Mutex<Vec<ShareArgs>>,
    shared_files: Mutex<Vec<ShareFileArgs>>,
}

impl FakeBridge {
    fn new() -> Self {
        Self {
            ready: true,
            held: true,
            share_fails: false,
            file_refusal: PickRefusal::Failed,
            shared: Mutex::new(Vec::new()),
            shared_files: Mutex::new(Vec::new()),
        }
    }
    fn shared(&self) -> Vec<ShareArgs> {
        self.shared.lock().unwrap().clone()
    }
    fn shared_files(&self) -> Vec<ShareFileArgs> {
        self.shared_files.lock().unwrap().clone()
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
    fn share_file(&self, args: ShareFileArgs) -> Result<(), PickRefusal> {
        self.shared_files.lock().unwrap().push(args);
        if self.share_fails {
            Err(self.file_refusal)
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
    /// Every note write fails after the vault's first check passed (a folder cleared or a
    /// grant taken back mid-run).
    fails_writes: bool,
    runs: AtomicUsize,
}

impl TempTree {
    fn at(root: PathBuf) -> Self {
        Self {
            root,
            attaches: true,
            fails_writes: false,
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
        if self.fails_writes {
            return Some(export(&FailingWrites, &self.root));
        }
        Some(export(&StdVaultFs, &self.root))
    }
}

/// [`StdVaultFs`] whose note writes fail with an I/O error.
struct FailingWrites;

impl VaultFs for FailingWrites {
    fn stat(&self, p: &Path) -> std::io::Result<earshot_store::VaultStat> {
        StdVaultFs.stat(p)
    }
    fn read(&self, p: &Path) -> std::io::Result<Vec<u8>> {
        StdVaultFs.read(p)
    }
    fn read_head(&self, p: &Path, max: u64) -> std::io::Result<Vec<u8>> {
        StdVaultFs.read_head(p, max)
    }
    fn list(
        &self,
        dir: &Path,
        keep: &dyn Fn(&std::ffi::OsStr) -> bool,
    ) -> std::io::Result<Vec<earshot_store::VaultEntry>> {
        StdVaultFs.list(dir, keep)
    }
    fn create_dir_all(&self, dir: &Path) -> std::io::Result<()> {
        StdVaultFs.create_dir_all(dir)
    }
    fn write_new(&self, _p: &Path, _content: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("an invented provider failure"))
    }
    fn probe(&self, p: &Path) -> std::io::Result<std::time::SystemTime> {
        StdVaultFs.probe(p)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        StdVaultFs.rename_noreplace(from, to)
    }
    fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        StdVaultFs.replace(from, to)
    }
    fn remove(&self, p: &Path) -> std::io::Result<()> {
        StdVaultFs.remove(p)
    }
    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        StdVaultFs.sync_dir(dir)
    }
    fn recover_note(&self, p: &Path, ours: &dyn Fn(&Path) -> bool) -> std::io::Result<()> {
        StdVaultFs.recover_note(p, ours)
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
    assert!(
        bridge.shared_files().is_empty(),
        "a short note goes as text"
    );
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
fn phone_export_an_unknown_meeting_is_not_found_and_an_unreadable_record_fixed_copy() {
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
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            (
                earshot_views::MEETING_NOT_FOUND_KIND,
                earshot_views::MEETING_NOT_FOUND_COPY,
                false
            )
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

#[test]
fn phone_export_a_file_failure_during_the_run_is_the_vault_copy() {
    let w = world();
    let tree = TempTree {
        fails_writes: true,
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
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("vault_unusable", EXPORT_VAULT_COPY, false)
    );
    assert!(!e.message.contains("invented"));
    assert_eq!(tree.runs(), 1);
    assert!(!exported(&w));
    // Outside the vault run an I/O error is not the vault's.
    let other = export_error(RuntimeError::Store(StoreError::Io(std::io::Error::other(
        "an invented failure",
    ))));
    assert_eq!(other.message, EXPORT_FAILED_COPY);
}

/// The text of the one item that starts at `start` in the shipped code of `source` (T10.8k: test
/// items are not read), to its closing `}` at column 0.
fn item(source: &str, start: &str) -> String {
    let code = crate::shipped_scan::shipped(source);
    let found = crate::shipped_scan::items(&code, start);
    assert_eq!(found.len(), 1, "{start} once");
    found[0].to_owned()
}

#[test]
fn phone_export_command_runs_off_the_main_thread() {
    let body = item(include_str!("../lib.rs"), "async fn export_phone_meeting(");
    assert!(body.contains("off_main(&state, Job::Export,"), "{body}");
    assert!(body.contains("phone_export::export("), "{body}");
    assert_eq!(body.matches("phone_export::export(").count(), 1, "{body}");
}

#[test]
fn phone_export_tree_run_holds_one_attachment_around_the_export() {
    let body = item(
        include_str!("../vault_plugin.rs"),
        "impl TreeVault for SafTrees",
    );
    assert_eq!(attachments(&body), 1, "{body}");
    let attach = body.find("let _attached = earshot_vault_android::android::attach()");
    let run = body.find("export(&fs, Path::new(VAULT_ROOT))");
    assert!(
        matches!((attach, run), (Some(a), Some(r)) if a < r),
        "the attachment is taken before the export runs and lives to its end: {body}"
    );
    assert_eq!(body.matches("export(").count(), 1, "{body}");
}

/// How many attachments `text` takes.
fn attachments(text: &str) -> usize {
    text.matches("attach()").count()
}

/// Both item scans, through the shared item matcher on what they read, see an export and an
/// attachment placed in a shipped function after each kind of test-only item, once (T10.8k).
#[test]
fn phone_export_item_scans_find_shipped_code_after_test_items() {
    let line = "let _attached = earshot_vault_android::android::attach(); phone_export::export(x);";
    for planted in crate::source_scan::after_test_items(line) {
        let code = crate::shipped_scan::shipped(&planted);
        let bodies: Vec<&str> = ["fn t(", "fn shipped("]
            .iter()
            .flat_map(|s| crate::shipped_scan::items(&code, s))
            .collect();
        let exports: usize = bodies
            .iter()
            .map(|b| b.matches("phone_export::export(").count())
            .sum();
        let attached: usize = bodies.iter().map(|b| attachments(b)).sum();
        assert_eq!((exports, attached), (1, 1), "{planted}");
    }
}

// ---- T10.5: long notes as a file, and meetings recorded on the phone ----

/// A meeting stored as the phone records it (T10.4): untitled (the phone asks for no title and
/// writes no summary), one microphone track on the Android clock, in-room speakers, and `lines`
/// lines of the given pass (Live while its cleanup has not run, Final after it).
fn phone_meeting(services: &Services, pass: TranscriptPass, lines: usize) -> EntityId {
    let clock = std::sync::Arc::clone(&services.clock);
    let mut rng = os_seeded_rng();
    let mut db = services.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut *rng,
    };
    let mut m = Meeting::new(
        "",
        earshot_views_testkit::T0,
        600,
        Template::General,
        &mut stamp,
    );
    m.duration_ms = Some(60_000 + 4_000 * lines as u64);
    let mic = Track::new(
        m.id,
        TrackId::Mic,
        None,
        ClockDomain::AndroidMonotonic,
        &mut stamp,
    );
    let speakers = [
        Speaker::new(m.id, SpeakerRole::Room, "Speaker 1", None, &mut stamp),
        Speaker::new(m.id, SpeakerRole::Room, "Speaker 2", None, &mut stamp),
    ];
    store.put_meeting(m.clone()).unwrap();
    store.put_track(mic.clone()).unwrap();
    for s in &speakers {
        store.put_speaker(s.clone()).unwrap();
    }
    let text = "the pump skid arrives on monday and the crane is booked for the morning so \
                we can lift it before the concrete crew starts";
    for i in 0..lines {
        let start = 1_000 + 4_000 * i as u64;
        let mut s = Segment::from_words(
            EntityId::generate(stamp.clock, &mut *stamp.rng),
            mic.id,
            earshot_views_testkit::words(text, start, 150),
            MeetingTime::from_millis(start),
        );
        s.speaker_id = Some(speakers[i % 2].id);
        store
            .put_segment(SegmentRow::new(m.id, pass, s, stamp.hlc, stamp.clock))
            .unwrap();
    }
    m.id
}

fn phone_world(pass: TranscriptPass, lines: usize) -> World {
    let w = world();
    let meeting = phone_meeting(&w.services, pass, lines);
    World { meeting, ..w }
}

fn rendered_text(w: &World) -> (String, String) {
    let note =
        earshot_runtime::export::render_note(&w.services, w.meeting, &ExportOptions::default())
            .unwrap();
    (note.path.as_str().to_owned(), note.to_file())
}

#[test]
fn phone_export_share_route_is_text_up_to_the_limit_and_a_file_above_it() {
    assert_eq!(SHARE_TEXT_MAX_BYTES, 100 * 1024, "about 100 KB of UTF-8");
    assert_eq!(share_route(""), ShareRoute::Text);
    let at = "a".repeat(SHARE_TEXT_MAX_BYTES);
    assert_eq!(share_route(&at), ShareRoute::Text, "exactly the limit");
    assert_eq!(
        share_route(&format!("{at}a")),
        ShareRoute::File,
        "one byte over"
    );
    // Bytes of UTF-8, not characters: half as many two-byte characters reach the limit.
    let wide = "\u{e9}".repeat(SHARE_TEXT_MAX_BYTES / 2);
    assert_eq!(wide.len(), SHARE_TEXT_MAX_BYTES);
    assert_eq!(share_route(&wide), ShareRoute::Text);
    assert_eq!(share_route(&format!("{wide}\u{e9}")), ShareRoute::File);
    let short = "\u{e9}".repeat(SHARE_TEXT_MAX_BYTES / 2 - 1);
    assert_eq!(share_route(&format!("{short}\u{1F600}")), ShareRoute::File);
    assert_eq!(share_route(&format!("{short}ab")), ShareRoute::Text);
}

#[test]
fn phone_export_the_limit_is_well_under_androids_binder_buffer() {
    // An Intent's text travels as UTF-16 (two bytes for each byte of ASCII) in a transaction
    // buffer of about 1 MiB shared by the whole process: the largest text sent stays under a
    // fifth of it.
    const BINDER_BUFFER: usize = 1024 * 1024;
    const { assert!(SHARE_TEXT_MAX_BYTES * 2 <= BINDER_BUFFER / 5) };
}

#[test]
fn phone_export_share_file_name_is_one_plain_name() {
    assert_eq!(
        share_file_name("Meetings/2026-11-29 Weekly.md").as_deref(),
        Some("2026-11-29 Weekly.md")
    );
    assert_eq!(share_file_name("Top.md").as_deref(), Some("Top.md"));
    for bad in [
        "",
        "Meetings/",
        "Meetings/..",
        "Meetings/.",
        "a\\b.md",
        "Meetings/.hidden.md",
        "Meetings/a\u{0}.md",
    ] {
        assert_eq!(share_file_name(bad), None, "{bad:?}");
    }
}

#[test]
fn phone_export_a_long_note_without_a_folder_is_shared_as_a_file() {
    let w = phone_world(TranscriptPass::Final, 900);
    let (path, text) = rendered_text(&w);
    assert!(text.len() > SHARE_TEXT_MAX_BYTES, "{}", text.len());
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
    assert!(bridge.shared().is_empty(), "no long text in an Intent");
    let files = bridge.shared_files();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].text, text, "the whole note, unchanged");
    let name = path.rsplit('/').next().unwrap();
    assert_eq!(files[0].file_name, name);
    assert_eq!(format!("{}.md", files[0].title), name);
    assert_eq!(tree.runs(), 0, "no vault is touched");
    assert!(!exported(&w), "a share writes no export record");
}

#[test]
fn phone_export_a_long_note_with_a_folder_is_written_there_not_shared() {
    let w = phone_world(TranscriptPass::Final, 900);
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
    let written = std::fs::read_to_string(w.vault.join(&path)).unwrap();
    assert!(written.len() > SHARE_TEXT_MAX_BYTES);
    assert_eq!(written, rendered_text(&w).1);
    assert!(bridge.shared().is_empty() && bridge.shared_files().is_empty());
}

#[test]
fn phone_export_a_file_share_that_does_not_open_is_fixed_copy() {
    let w = phone_world(TranscriptPass::Final, 900);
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
    assert_eq!(
        bridge.shared_files().len(),
        1,
        "the file route was the one tried"
    );
    assert!(bridge.shared().is_empty());
}

#[test]
fn phone_export_a_long_note_that_cannot_be_written_is_told_apart_from_the_share_sheet() {
    let w = phone_world(TranscriptPass::Final, 900);
    let bridge = FakeBridge {
        share_fails: true,
        file_refusal: PickRefusal::NotWritten,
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
        ("share_not_written", SHARE_NOT_WRITTEN_COPY, false)
    );
    assert_eq!(
        SHARE_NOT_WRITTEN_COPY,
        "Earshot could not prepare the note for sharing. Check that the phone has free space."
    );
    // Every other refusal of a file share is the share sheet's copy.
    for other in [
        PickRefusal::Failed,
        PickRefusal::Cancelled,
        PickRefusal::NotKept,
    ] {
        let bridge = FakeBridge {
            share_fails: true,
            file_refusal: other,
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
        assert_eq!(e.message, SHARE_FAILED_COPY, "{other:?}");
    }
}

#[test]
fn phone_export_a_meeting_recorded_on_the_phone_exports_before_and_after_its_cleanup() {
    for (pass, word) in [
        (TranscriptPass::Live, "transcript: draft"),
        (TranscriptPass::Final, "transcript: final"),
    ] {
        let w = phone_world(pass, 3);
        let (path, text) = rendered_text(&w);
        let name = path.rsplit('/').next().unwrap();
        assert!(
            name.ends_with(".md") && name.len() > ".md".len(),
            "{name:?}"
        );
        assert_eq!(share_file_name(&path).as_deref(), Some(name));
        // To the vault folder: the desktop's note, recorded for the re-export question.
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
        let written =
            std::fs::read_to_string(w.vault.join(done.note_path.expect("written"))).unwrap();
        assert_eq!(written, text);
        assert!(written.contains(word), "{pass:?}");
        assert!(written.contains("Speaker 1") && written.contains("Speaker 2"));
        assert!(
            written.contains("pump skid"),
            "the transcript is in the note"
        );
        assert!(exported(&w));
        // To the share sheet: a short note, as text.
        let w = phone_world(pass, 3);
        let bridge = FakeBridge::new();
        export(
            &w.services,
            w.meeting,
            &FakeRecords::none(),
            &bridge,
            &TempTree::at(w.vault.clone()),
            &mut os_seeded_rng(),
        )
        .unwrap();
        assert_eq!(bridge.shared().len(), 1);
        assert_eq!(bridge.shared()[0].text, rendered_text(&w).1);
        assert!(bridge.shared_files().is_empty());
    }
}
