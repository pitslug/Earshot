//! The vault folder's rules (T10.5bc) over a fake plugin and fake documents. Every name contains
//! `vault_folder`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use earshot_vault_android::{Doc, Documents};

use super::*;
use crate::open_services;

const TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3ANotes";
const OTHER: &str = "content://com.android.externalstorage.documents/tree/primary%3AOther";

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

/// The plugin: the grants it holds, what the picker answers, and every release asked of it.
#[derive(Default)]
struct FakeBridge {
    state: Mutex<BridgeState>,
}

#[derive(Default)]
struct BridgeState {
    ready: bool,
    grants: BTreeSet<String>,
    pick: Option<Result<String, PickRefusal>>,
    /// The picker answers with this URI but takes no grant for it.
    no_grant: bool,
    released: Vec<String>,
}

impl FakeBridge {
    fn ready() -> Self {
        let b = Self::default();
        b.state.lock().unwrap().ready = true;
        b
    }
    fn picks(&self, pick: Result<&str, PickRefusal>) {
        self.state.lock().unwrap().pick = Some(pick.map(str::to_owned));
    }
    fn grants(&self) -> Vec<String> {
        self.state.lock().unwrap().grants.iter().cloned().collect()
    }
    fn released(&self) -> Vec<String> {
        self.state.lock().unwrap().released.clone()
    }
}

impl VaultBridge for FakeBridge {
    fn ready(&self) -> bool {
        self.state.lock().unwrap().ready
    }
    fn choose(&self) -> Result<String, PickRefusal> {
        let mut s = self.state.lock().unwrap();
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
        let mut s = self.state.lock().unwrap();
        s.grants.remove(uri);
        s.released.push(uri.to_owned());
    }
    fn share(&self, _args: ShareArgs) -> Result<(), PickRefusal> {
        Ok(())
    }
}

/// The documents: each tree's root name, and which trees pass `validate_vault`.
#[derive(Default)]
struct FakeCheck {
    names: BTreeMap<String, String>,
    usable: BTreeSet<String>,
}

impl FakeCheck {
    fn with(trees: &[(&str, &str, bool)]) -> Self {
        let mut c = Self::default();
        for (uri, name, usable) in trees {
            c.names.insert((*uri).to_owned(), (*name).to_owned());
            if *usable {
                c.usable.insert((*uri).to_owned());
            }
        }
        c
    }
}

impl TreeCheck for FakeCheck {
    fn name(&self, uri: &str) -> Option<String> {
        self.names.get(uri).cloned()
    }
    fn usable(&self, uri: &str) -> bool {
        self.usable.contains(uri)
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
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    assert_eq!(bridge.grants(), [TREE]);
    assert_eq!(bridge.released(), Vec::<String>::new());
    // Kept across opening the store again.
    drop(svc);
    let svc = open_services(&dir.0).unwrap();
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
}

#[test]
fn vault_folder_closing_the_picker_changes_nothing() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    bridge.picks(Err(PickRefusal::Cancelled));
    assert_eq!(choose(&svc, &bridge, &check).unwrap(), None);
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    assert_eq!(bridge.grants(), [TREE]);
    assert_eq!(bridge.released(), Vec::<String>::new());
}

#[test]
fn vault_folder_a_picker_that_fails_is_fixed_copy() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    bridge.picks(Err(PickRefusal::Failed));
    let e = choose(&svc, &bridge, &FakeCheck::default()).unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("vault_picker", PICKER_FAILED_COPY, true)
    );
    assert_eq!(
        PickRefusal::from_code(Some(CANCELLED)),
        PickRefusal::Cancelled
    );
    assert_eq!(PickRefusal::from_code(Some(FAILED)), PickRefusal::Failed);
    assert_eq!(PickRefusal::from_code(None), PickRefusal::Failed);
}

#[test]
fn vault_folder_choosing_another_releases_the_previous_grant() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true), (OTHER, "Other", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    bridge.picks(Ok(OTHER));
    assert_eq!(
        choose(&svc, &bridge, &check).unwrap(),
        Some(shown("Other", true))
    );
    assert_eq!(bridge.grants(), [OTHER]);
    assert_eq!(bridge.released(), [TREE]);
    // Choosing the kept folder again releases nothing.
    bridge.picks(Ok(OTHER));
    choose(&svc, &bridge, &check).unwrap();
    assert_eq!(bridge.grants(), [OTHER]);
    assert_eq!(bridge.released(), [TREE]);
}

#[test]
fn vault_folder_refuses_what_is_not_a_tree_or_has_no_grant_or_name() {
    let not_a_tree = "content://com.android.externalstorage.documents/document/primary%3ANotes";
    for (uri, granted, name) in [
        (not_a_tree, true, Some("Notes")),
        (TREE, false, Some("Notes")),
        (TREE, true, None),
        (TREE, true, Some("  ")),
    ] {
        let dir = TempDir::new();
        let svc = open_services(&dir.0).unwrap();
        let bridge = FakeBridge::ready();
        let check = match name {
            Some(n) => FakeCheck::with(&[(uri, n, true)]),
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
            "{uri} {granted} {name:?}"
        );
        assert!(!e.message.contains("content://"));
        assert_eq!(read(&svc, &bridge, &kept).unwrap(), shown("Other", true));
        assert_eq!(bridge.grants(), [OTHER], "{uri} {granted} {name:?}");
        assert_eq!(bridge.released(), [uri], "the refused grant is released");
    }
}

#[test]
fn vault_folder_refusing_the_kept_folder_again_keeps_its_grant() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    // The same folder, now without a readable name: refused, and its grant is the kept
    // folder's own, so it stays.
    bridge.picks(Ok(TREE));
    assert!(choose(&svc, &bridge, &FakeCheck::default()).is_err());
    assert_eq!(bridge.grants(), [TREE]);
    assert_eq!(bridge.released(), Vec::<String>::new());
}

#[test]
fn vault_folder_clear_forgets_and_releases() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    assert_eq!(clear(&svc, &bridge, &check).unwrap(), NONE);
    assert_eq!(bridge.released(), Vec::<String>::new());
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &check).unwrap();
    assert_eq!(clear(&svc, &bridge, &check).unwrap(), NONE);
    assert_eq!(read(&svc, &bridge, &check).unwrap(), NONE);
    assert_eq!(bridge.grants(), Vec::<String>::new());
    assert_eq!(bridge.released(), [TREE]);
}

#[test]
fn vault_folder_is_unusable_without_its_grant_readiness_or_a_valid_vault() {
    let dir = TempDir::new();
    let svc = open_services(&dir.0).unwrap();
    let bridge = FakeBridge::ready();
    bridge.picks(Ok(TREE));
    choose(&svc, &bridge, &FakeCheck::with(&[(TREE, "Notes", true)])).unwrap();
    // The vault no longer validates (deleted, or the provider gives no times).
    let failing = FakeCheck::with(&[(TREE, "Notes", false)]);
    assert_eq!(
        read(&svc, &bridge, &failing).unwrap(),
        shown("Notes", false)
    );
    let check = FakeCheck::with(&[(TREE, "Notes", true)]);
    // The plugin's JNI is not ready.
    bridge.state.lock().unwrap().ready = false;
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", false));
    bridge.state.lock().unwrap().ready = true;
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", true));
    // The grant was lost (the person took it back in system settings): still named, so the
    // page can say so.
    bridge.state.lock().unwrap().grants.clear();
    assert_eq!(read(&svc, &bridge, &check).unwrap(), shown("Notes", false));
}

/// Documents whose tree cannot be read (the grant is gone).
struct Unreadable;

impl Documents for Unreadable {
    fn root(&self) -> io::Result<Doc> {
        Err(io::Error::other("gone"))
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

#[test]
fn vault_folder_an_unreadable_tree_is_not_usable() {
    assert!(!usable_through(Unreadable));
}

#[test]
fn vault_folder_views_and_args_never_show_the_tree_uri() {
    let grant = GrantArgs { uri: TREE.into() };
    assert!(!format!("{grant:?}").contains("content://"));
    let share = ShareArgs {
        title: "Invented title".into(),
        text: "invented note".into(),
    };
    let debug = format!("{share:?}");
    assert!(!debug.contains("Invented") && !debug.contains("invented"));
    let json = serde_json::to_string(&shown("Notes", true)).unwrap();
    assert_eq!(json, r#"{"name":"Notes","usable":true}"#);
}
