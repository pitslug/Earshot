//! The vault folder's rules (T10.5bc) over a fake plugin, fake documents and, for the store's
//! failures and the order of steps, a fake record. Every name contains `vault_folder`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use earshot_vault_android::{Doc, Documents};

use super::*;
use crate::open_services;

const TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3ANotes";
const OTHER: &str = "content://com.android.externalstorage.documents/tree/primary%3AOther";
/// A grant left behind by a crash between the picker and the store.
const LEAKED: &str = "content://com.android.externalstorage.documents/tree/primary%3ALeaked";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "earshot-android-vault-folder-{}-{n}",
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

/// Every step the fakes saw, in order (shared by the plugin and the record).
type Log = Arc<Mutex<Vec<String>>>;

/// The plugin: the grants it holds, what the picker answers, and every call that changes a grant.
#[derive(Default)]
struct FakeBridge {
    state: Mutex<BridgeState>,
    log: Log,
}

#[derive(Default)]
struct BridgeState {
    ready: bool,
    grants: BTreeSet<String>,
    pick: Option<Result<String, PickRefusal>>,
    /// The picker answers with this URI but takes no grant for it.
    no_grant: bool,
    picks: usize,
    /// A picker that waits: told when it opens, answers when the sender is used.
    gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl FakeBridge {
    fn ready() -> Self {
        let b = Self::default();
        b.state.lock().unwrap().ready = true;
        b
    }
    fn with_log(log: &Log) -> Self {
        let b = Self::ready();
        Self {
            log: Arc::clone(log),
            ..b
        }
    }
    fn picks(&self, pick: Result<&str, PickRefusal>) {
        self.state.lock().unwrap().pick = Some(pick.map(str::to_owned));
    }
    fn grants(&self) -> Vec<String> {
        self.state.lock().unwrap().grants.iter().cloned().collect()
    }
    fn hold(&self, uri: &str) {
        self.state.lock().unwrap().grants.insert(uri.to_owned());
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn note(&self, what: String) {
        self.log.lock().unwrap().push(what);
    }
}

impl VaultBridge for FakeBridge {
    fn ready(&self) -> bool {
        self.state.lock().unwrap().ready
    }
    fn choose(&self) -> Result<String, PickRefusal> {
        let gate = self.state.lock().unwrap().gate.take();
        if let Some((opened, answer)) = gate {
            opened.send(()).unwrap();
            answer.recv().unwrap();
        }
        let mut s = self.state.lock().unwrap();
        s.picks += 1;
        let pick = s.pick.take().expect("a pick was set");
        if let Ok(uri) = &pick
            && !s.no_grant
        {
            s.grants.insert(uri.clone());
        }
        pick
    }
    fn grant_held(&self, uri: &str) -> bool {
        self.state.lock().unwrap().grants.contains(uri)
    }
    fn release(&self, uri: &str) {
        self.state.lock().unwrap().grants.remove(uri);
        self.note(format!("release {uri}"));
    }
    fn release_others(&self, keep: Option<&str>) {
        self.state
            .lock()
            .unwrap()
            .grants
            .retain(|g| Some(g.as_str()) == keep);
        self.note(format!("release others {keep:?}"));
    }
    fn share(&self, _args: ShareArgs) -> Result<(), PickRefusal> {
        Ok(())
    }
    fn share_file(&self, _args: ShareFileArgs) -> Result<(), PickRefusal> {
        Ok(())
    }
}

/// The documents: each tree's root name when it reads as a folder, which trees pass
/// `validate_vault`, and every tree whose name was asked for.
#[derive(Default)]
struct FakeCheck {
    names: BTreeMap<String, String>,
    validates: BTreeSet<String>,
    asked: Mutex<Vec<String>>,
    validated: Mutex<Vec<String>>,
}

impl FakeCheck {
    fn with(trees: &[(&str, &str, bool)]) -> Self {
        let mut c = Self::default();
        for (uri, name, validates) in trees {
            c.names.insert((*uri).to_owned(), (*name).to_owned());
            if *validates {
                c.validates.insert((*uri).to_owned());
            }
        }
        c
    }
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
    fn validated(&self) -> Vec<String> {
        self.validated.lock().unwrap().clone()
    }
}

impl TreeCheck for FakeCheck {
    fn folder_name(&self, uri: &str) -> Option<String> {
        self.asked.lock().unwrap().push(uri.to_owned());
        self.names.get(uri).cloned()
    }
    fn validates(&self, uri: &str) -> bool {
        self.validated.lock().unwrap().push(uri.to_owned());
        self.validates.contains(uri)
    }
}

/// A record in memory that can fail each step, noting its writes in the shared log.
#[derive(Default)]
struct FakeRecords {
    kept: Mutex<Option<PhoneVault>>,
    kept_fails: bool,
    keep_fails: bool,
    forget_fails: bool,
    log: Log,
}

impl Records for FakeRecords {
    fn kept(&self) -> Result<Option<PhoneVault>, StoreFailed> {
        if self.kept_fails {
            return Err(StoreFailed);
        }
        Ok(self.kept.lock().unwrap().clone())
    }
    fn keep(&self, vault: &PhoneVault) -> Result<(), StoreFailed> {
        if self.keep_fails {
            return Err(StoreFailed);
        }
        self.log
            .lock()
            .unwrap()
            .push(format!("keep {}", vault.tree_uri()));
        *self.kept.lock().unwrap() = Some(vault.clone());
        Ok(())
    }
    fn forget(&self) -> Result<(), StoreFailed> {
        if self.forget_fails {
            return Err(StoreFailed);
        }
        self.log.lock().unwrap().push("forget".to_owned());
        *self.kept.lock().unwrap() = None;
        Ok(())
    }
}

fn shown(name: &str, usable: bool) -> PhoneVaultView {
    PhoneVaultView {
        name: Some(name.to_owned()),
        usable,
    }
}

const NONE: PhoneVaultView = PhoneVaultView {
    name: None,
    usable: false,
};

fn kept_as(name: &str, uri: &str) -> Mutex<Option<PhoneVault>> {
    Mutex::new(Some(PhoneVault::new(uri, name).unwrap()))
}

#[test]
fn vault_folder_none_until_chosen_then_kept_and_usable() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    assert_eq!(read(&svc, &bridge, &check).unwrap(), NONE);
    bridge.picks(Ok(TREE));
    assert_eq!(
        choose(&svc, &bridge, &check).unwrap(),
        Some(shown("Notes", true))
    );
    assert_eq!(check.validated(), [TREE], "validated once, when chosen");
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    assert_eq!(bridge.grants(), [TREE]);
    // Kept across opening the store again.
    drop(svc);
    let svc = open_services(&dir.0).unwrap();
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    assert_eq!(
        check.validated(),
        [TREE],
        "a read never validates (it would write)"
    );
}

#[test]
fn vault_folder_closing_the_picker_changes_nothing() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    let before = bridge.log();
    bridge.picks(Err(PickRefusal::Cancelled));
    assert_eq!(choose(&svc, &bridge, &check).unwrap(), None);
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    assert_eq!(bridge.grants(), [TREE]);
    assert_eq!(bridge.log(), before);
}

/// Each rejection code maps to copy that is true on the path that raises it: a picker that did
/// not open can be tried again; a folder whose grant could not be kept was chosen, so trying
/// again would loop, and another folder is the way out.
#[test]
fn vault_folder_each_rejection_code_maps_to_true_copy() {
    for (code, kind, copy, retryable) in [
        (Some(FAILED), "vault_picker", PICKER_FAILED_COPY, true),
        (None, "vault_picker", PICKER_FAILED_COPY, true),
        (Some(NOT_KEPT), "vault_folder", FOLDER_REFUSED_COPY, false),
    ] {
        let records = FakeRecords::default();
        let bridge = FakeBridge::ready();
        bridge.picks(Err(PickRefusal::from_code(code)));
        let e = choose(&records, &bridge, &FakeCheck::default()).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            (kind, copy, retryable),
            "{code:?}"
        );
        assert_eq!(*records.kept.lock().unwrap(), None);
    }
    assert_eq!(
        PickRefusal::from_code(Some(CANCELLED)),
        PickRefusal::Cancelled
    );
}

#[test]
fn vault_folder_choose_is_refused_at_once_when_the_plugin_is_not_ready() {
    let records = FakeRecords::default();
    let bridge = FakeBridge::default();
    bridge.picks(Ok(TREE));
    let e = choose(
        &records,
        &bridge,
        &FakeCheck::with(&[(TREE, "Notes", true)]),
    )
    .unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("vault_not_ready", NOT_READY_COPY, false)
    );
    assert_eq!(bridge.state.lock().unwrap().picks, 0, "no picker opened");
}

#[test]
fn vault_folder_choosing_another_releases_every_other_grant_after_the_store() {
    let log = Log::default();
    let records = FakeRecords {
        kept: kept_as("Notes", TREE),
        log: Arc::clone(&log),
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::with_log(&log);
    bridge.hold(TREE);
    bridge.hold(LEAKED);
    let check = FakeCheck::with(&[(OTHER, "Other", true)]);
    bridge.picks(Ok(OTHER));
    assert_eq!(
        choose(&records, &bridge, &check).unwrap(),
        Some(shown("Other", true))
    );
    assert_eq!(bridge.grants(), [OTHER]);
    assert_eq!(
        log.lock().unwrap().clone(),
        [
            format!("keep {OTHER}"),
            format!("release others {:?}", Some(OTHER))
        ],
        "the grants go only once the new folder is stored"
    );
}

#[test]
fn vault_folder_choosing_the_kept_folder_again_keeps_its_grant() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    assert_eq!(bridge.grants(), [TREE]);
    // Refused this time (it no longer reads): its grant is the kept folder's own, so it stays.
    bridge.picks(Ok(TREE));
    assert!(choose(&svc, &bridge, &FakeCheck::default()).is_err());
    assert_eq!(bridge.grants(), [TREE]);
    assert!(!bridge.log().contains(&format!("release {TREE}")));
}

#[test]
fn vault_folder_refuses_what_is_not_a_writable_tree_with_a_grant_and_a_name() {
    let not_a_tree = "content://com.android.externalstorage.documents/document/primary%3ANotes";
    // (uri, grant taken, root name, validates)
    for (uri, granted, name, validates) in [
        (not_a_tree, true, Some("Notes"), true),
        (TREE, false, Some("Notes"), true),
        (TREE, true, None, true),
        (TREE, true, Some("  "), true),
        (TREE, true, Some("No\u{200B}tes"), true),
        (TREE, true, Some("Notes"), false),
    ] {
        let case = format!("{uri} {granted} {name:?} {validates}");
        let dir = TempDir::new();
        let svc = open_services(&dir.0).unwrap();
        let bridge = FakeBridge::ready();
        let check = match name {
            Some(n) => FakeCheck::with(&[(uri, n, validates)]),
            None => FakeCheck::default(),
        };
        // A kept folder stays kept, with its grant, whatever the refused one was.
        let kept = FakeCheck::with(&[(OTHER, "Other", true)]);
        bridge.picks(Ok(OTHER));
        choose(&svc, &bridge, &kept).unwrap();
        bridge.state.lock().unwrap().no_grant = !granted;
        bridge.picks(Ok(uri));
        let e = choose(&svc, &bridge, &check).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            ("vault_folder", FOLDER_REFUSED_COPY, false),
            "{case}"
        );
        assert!(!e.message.contains("content://"));
        assert_eq!(read(&svc, &bridge, &kept).unwrap(), shown("Other", true));
        assert_eq!(bridge.grants(), [OTHER], "{case}");
        assert_eq!(
            bridge.log().last(),
            Some(&format!("release {uri}")),
            "the refused grant is released: {case}"
        );
    }
}

#[test]
fn vault_folder_a_uri_that_is_not_a_tree_is_never_looked_at() {
    let not_a_tree = "content://com.android.externalstorage.documents/document/primary%3ANotes";
    let records = FakeRecords::default();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(not_a_tree, "Notes", true)]);
    bridge.picks(Ok(not_a_tree));
    assert!(choose(&records, &bridge, &check).is_err());
    assert_eq!(check.asked(), Vec::<String>::new());
    assert_eq!(check.validated(), Vec::<String>::new());
}

#[test]
fn vault_folder_a_record_that_cannot_be_read_keeps_the_new_grant_and_stores_nothing() {
    let log = Log::default();
    let records = FakeRecords {
        kept_fails: true,
        log: Arc::clone(&log),
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::with_log(&log);
    bridge.picks(Ok(TREE));
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    let e = choose(&records, &bridge, &check).unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("internal", FOLDER_FAILED_COPY, true)
    );
    assert_eq!(
        bridge.grants(),
        [TREE],
        "released by the next choose or clear"
    );
    assert_eq!(log.lock().unwrap().clone(), Vec::<String>::new());
    assert_eq!(check.asked(), Vec::<String>::new());
    // A read says so too.
    let e = read(&records, &bridge, &check).unwrap_err();
    assert_eq!(e.message, FOLDER_FAILED_COPY);
}

#[test]
fn vault_folder_a_store_that_fails_to_keep_gives_the_new_grant_back() {
    let log = Log::default();
    let records = FakeRecords {
        kept: kept_as("Notes", TREE),
        keep_fails: true,
        log: Arc::clone(&log),
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::with_log(&log);
    bridge.hold(TREE);
    bridge.picks(Ok(OTHER));
    let e = choose(
        &records,
        &bridge,
        &FakeCheck::with(&[(OTHER, "Other", true)]),
    )
    .unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("internal", FOLDER_FAILED_COPY, true)
    );
    assert_eq!(bridge.grants(), [TREE], "the kept folder keeps its grant");
    assert_eq!(log.lock().unwrap().clone(), [format!("release {OTHER}")]);
    assert_eq!(
        records.kept.lock().unwrap().as_ref().map(PhoneVault::name),
        Some("Notes")
    );
}

#[test]
fn vault_folder_clear_forgets_then_releases_every_grant() {
    let log = Log::default();
    let records = FakeRecords {
        kept: kept_as("Notes", TREE),
        log: Arc::clone(&log),
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::with_log(&log);
    bridge.hold(TREE);
    bridge.hold(LEAKED);
    assert_eq!(
        clear(&records, &bridge, &FakeCheck::default()).unwrap(),
        NONE
    );
    assert_eq!(bridge.grants(), Vec::<String>::new());
    assert_eq!(
        log.lock().unwrap().clone(),
        ["forget".to_owned(), "release others None".to_owned()]
    );
    // A store that cannot forget releases nothing.
    let failing = FakeRecords {
        kept: kept_as("Notes", TREE),
        forget_fails: true,
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::ready();
    bridge.hold(TREE);
    let e = clear(&failing, &bridge, &FakeCheck::default()).unwrap_err();
    assert_eq!(e.message, FOLDER_FAILED_COPY);
    assert_eq!(bridge.grants(), [TREE]);
}

#[test]
fn vault_folder_clear_on_the_store_reads_none_afterwards() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    assert_eq!(clear(&svc, &bridge, &check).unwrap(), NONE);
    assert_eq!(read(&svc, &bridge, &check).unwrap(), NONE);
    assert_eq!(bridge.grants(), Vec::<String>::new());
}

#[test]
fn vault_folder_is_unusable_without_its_grant_readiness_or_a_readable_folder() {
    let records = FakeRecords {
        kept: kept_as("Notes", TREE),
        ..FakeRecords::default()
    };
    let bridge = FakeBridge::ready();
    bridge.hold(TREE);
    let check = FakeCheck::with(&[(TREE, "Notes", false)]);
    // A read never validates (that writes a probe), so a folder that would fail only that
    // still reads as usable; the export validates first.
    assert_eq!(
        read(&records, &bridge, &check).unwrap(),
        shown("Notes", true)
    );
    assert_eq!(check.validated(), Vec::<String>::new());
    // The root no longer reads as a folder (deleted).
    assert_eq!(
        read(&records, &bridge, &FakeCheck::default()).unwrap(),
        shown("Notes", false)
    );
    // The plugin's JNI is not ready.
    bridge.state.lock().unwrap().ready = false;
    assert_eq!(
        read(&records, &bridge, &check).unwrap(),
        shown("Notes", false)
    );
    bridge.state.lock().unwrap().ready = true;
    // The grant was taken back in system settings: still named, so the page can say so.
    bridge.state.lock().unwrap().grants.clear();
    assert_eq!(
        read(&records, &bridge, &check).unwrap(),
        shown("Notes", false)
    );
}

#[test]
fn vault_folder_one_change_at_a_time_and_a_second_picker_is_refused_busy() {
    let steps = Arc::new(VaultSteps::default());
    let (opened_tx, opened_rx) = mpsc::channel();
    let (answer_tx, answer_rx) = mpsc::channel();
    let bridge = Arc::new(FakeBridge::ready());
    bridge.state.lock().unwrap().gate = Some((opened_tx, answer_rx));
    bridge.picks(Ok(TREE));
    let records = Arc::new(FakeRecords::default());
    let first = {
        let (steps, bridge, records) = (
            Arc::clone(&steps),
            Arc::clone(&bridge),
            Arc::clone(&records),
        );
        std::thread::spawn(move || {
            let _step = steps.begin().unwrap();
            choose(
                &*records,
                &*bridge,
                &FakeCheck::with(&[(TREE, "Notes", true)]),
            )
        })
    };
    // The first picker is open: a second choose, and a clear, are refused before any picker.
    opened_rx.recv().unwrap();
    for _ in 0..2 {
        let e = steps.begin().unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            ("busy", STEP_BUSY_COPY, true)
        );
    }
    assert_eq!(bridge.state.lock().unwrap().picks, 0);
    answer_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap(), Some(shown("Notes", true)));
    // Free again once the first has ended.
    drop(steps.begin().unwrap());
}

#[test]
fn vault_folder_changes_run_under_the_step_lock_and_reads_do_not() {
    let code = crate::shipped_scan::shipped(include_str!("../lib.rs"));
    let bodies = crate::shipped_scan::items(&code, "async fn with_vault");
    assert_eq!(bodies.len(), 1, "with_vault once");
    let body = bodies[0];
    assert_eq!(step_arms(body), 1, "{body}");
    assert!(body.contains("Job::Read => None"), "{body}");
}

/// The change arm that takes the step lock, as `with_vault` writes it.
const STEP_ARM: &str = "Job::Change => Some(steps.begin()?)";

/// How many times `text` holds [`STEP_ARM`].
fn step_arms(text: &str) -> usize {
    text.matches(STEP_ARM).count()
}

/// The step-lock scan, through the shared item matcher on what it reads, sees the arm placed in
/// a shipped function after each kind of test-only item, once (T10.8k).
#[test]
fn vault_folder_step_scan_finds_shipped_code_after_test_items() {
    let line = format!("let step = match job {{ {STEP_ARM}, Job::Read => None }};");
    for planted in crate::source_scan::after_test_items(&line) {
        let code = crate::shipped_scan::shipped(&planted);
        let arms: usize = ["fn t(", "fn shipped("]
            .iter()
            .flat_map(|s| crate::shipped_scan::items(&code, s))
            .map(step_arms)
            .sum();
        assert_eq!(arms, 1, "{planted}");
    }
}

/// Documents whose root reads as given, or cannot be read.
struct Root(Option<Doc>);

impl Documents for Root {
    fn root(&self) -> io::Result<Doc> {
        self.0.clone().ok_or_else(|| io::Error::other("gone"))
    }
    fn children(&self, _dir: &str) -> io::Result<Vec<Doc>> {
        Err(io::Error::other("gone"))
    }
    fn create(&self, _dir: &str, _name: &str, _folder: bool) -> io::Result<Doc> {
        Err(io::Error::other("gone"))
    }
    fn rename(&self, _doc: &str, _name: &str) -> io::Result<Doc> {
        Err(io::Error::other("gone"))
    }
    fn delete(&self, _dir: &str, _doc: &str) -> io::Result<()> {
        Err(io::Error::other("gone"))
    }
    fn read(&self, _doc: &str, _max: Option<u64>) -> io::Result<Vec<u8>> {
        Err(io::Error::other("gone"))
    }
    fn write(&self, _doc: &str, _bytes: &[u8]) -> io::Result<()> {
        Err(io::Error::other("gone"))
    }
}

fn doc(name: &str, is_dir: bool) -> Doc {
    Doc {
        id: "root".into(),
        name: name.into(),
        is_dir,
        size: None,
        modified_ms: None,
    }
}

#[test]
fn vault_folder_a_root_reads_only_as_a_folder() {
    assert_eq!(
        folder_name_through(&Root(Some(doc("Notes", true)))),
        Some("Notes".to_owned())
    );
    assert_eq!(
        folder_name_through(&Root(Some(doc("Notes.md", false)))),
        None
    );
    assert_eq!(folder_name_through(&Root(None)), None);
    assert!(!validates_through(Root(None)));
}

#[test]
fn vault_folder_view_shape_is_the_shared_fixture() {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/ui/phone_vault_view_cases.json"
    ))
    .unwrap();
    let cases = table["cases"].as_array().unwrap();
    let views = [NONE, shown("Notes", true), shown("Notes", false)];
    assert_eq!(cases.len(), views.len());
    for (case, view) in cases.iter().zip(views) {
        assert_eq!(&serde_json::to_value(&view).unwrap(), case);
        assert_eq!(
            serde_json::from_value::<PhoneVaultView>(case.clone()).unwrap(),
            view
        );
    }
    // No other field is accepted.
    assert!(
        serde_json::from_str::<PhoneVaultView>(r#"{"name":null,"usable":false,"uri":"x"}"#)
            .is_err()
    );
}

#[test]
fn vault_folder_views_and_args_never_show_the_tree_uri() {
    let grant = GrantArgs { uri: TREE.into() };
    assert!(!format!("{grant:?}").contains("content://"));
    let keep = KeepArgs {
        keep: Some(TREE.into()),
    };
    assert!(!format!("{keep:?}").contains("content://"));
    let share = ShareArgs {
        title: "Invented title".into(),
        text: "invented note".into(),
    };
    let debug = format!("{share:?}");
    assert!(!debug.contains("Invented") && !debug.contains("invented"));
}
