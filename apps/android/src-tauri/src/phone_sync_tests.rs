//! T10.8d: the phone pairs with a computer through the real relay, in process. The computer's
//! side is set up with the runtime's own functions, as the desktop's Sync page does; the phone's
//! vault is the real `KeystoreVault` over a fake Keystore, so it really receives the key and the
//! token. Every name holds `sync`.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_keystore_android::{Calls, IV_LEN, KeystoreVault, Secrets, TAG_LEN};
use earshot_runtime::sync::{MemoryVault, SyncProblem, SyncVault};
use earshot_sync_server::{Config, LocalRelay, Relay};
use earshot_views::sync::{SyncView, problem_copy};
use zeroize::Zeroizing;

use super::*;
use crate::open_services;

const SECRET: &str = "an-invented-setup-secret-for-tests";

fn table() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../../fixtures/ui/sync_copy_cases.json")).unwrap()
}

/// A folder under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "earshot-android-sync-{tag}-{}-{n}",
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

/// A Keystore whose files are in memory and whose "cipher" is a frame around the plaintext:
/// enough for the vault's own rules, which are tested over a stricter fake in their crate.
#[derive(Default)]
struct MemoryKeystore(Mutex<std::collections::BTreeMap<String, Vec<u8>>>);

impl Calls for MemoryKeystore {
    fn wrap(&self, _aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok([&[7u8; IV_LEN][..], plain, &[9u8; TAG_LEN][..]].concat())
    }
    fn unwrap(&self, _aad: &[u8], _iv: &[u8], sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        let plain = sealed
            .len()
            .checked_sub(TAG_LEN)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(Zeroizing::new(sealed[..plain].to_vec()))
    }
    fn write(&self, name: &str, blob: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap().insert(name.into(), blob.to_vec());
        Ok(())
    }
    fn read(&self, name: &str, max: i32) -> io::Result<Option<Vec<u8>>> {
        let files = self.0.lock().unwrap();
        Ok(files
            .get(name)
            .map(|b| b[..b.len().min(usize::try_from(max).unwrap_or(0))].to_vec()))
    }
    fn delete(&self, name: &str) -> io::Result<bool> {
        Ok(self.0.lock().unwrap().remove(name).is_some())
    }
}

struct Env {
    relay: LocalRelay,
    _dir: TempDir,
}

fn relay() -> Env {
    let dir = TempDir::new("relay");
    let config = Config {
        setup_secret: SECRET.into(),
        data: dir.0.join("relay"),
        listen: "127.0.0.1:0".parse().unwrap(),
    };
    Env {
        relay: LocalRelay::start(Relay::open(&config).unwrap()).unwrap(),
        _dir: dir,
    }
}

/// A computer set up as the vault's first device, as the desktop's Sync page does it.
struct Computer {
    svc: Services,
    vault: Arc<MemoryVault>,
    _dir: TempDir,
}

impl Computer {
    fn set_up(url: &str) -> Self {
        let dir = TempDir::new("computer");
        let svc = open_services(&dir.0.join("data")).unwrap();
        let vault = Arc::new(MemoryVault::default());
        earshot_runtime::sync::set_up_first_device(&svc, &*vault, url, SECRET).unwrap();
        Self {
            svc,
            vault,
            _dir: dir,
        }
    }

    /// A pairing code shown on this computer.
    fn code(&self) -> String {
        earshot_runtime::sync::offer_pairing_code(
            &self.svc,
            Arc::clone(&self.vault) as Arc<dyn SyncVault>,
        )
        .unwrap()
        .code()
        .to_owned()
    }

    fn devices(&self) -> Vec<earshot_runtime::sync::SyncDevice> {
        earshot_runtime::sync::vault_devices(
            &self.svc,
            Arc::clone(&self.vault) as Arc<dyn SyncVault>,
        )
        .unwrap()
    }
}

/// The phone: its store and the real Keystore vault over [`MemoryKeystore`].
struct Phone {
    svc: Services,
    sync: PhoneSync,
    vault: Arc<KeystoreVault<MemoryKeystore>>,
    _dir: TempDir,
}

fn phone() -> Phone {
    let dir = TempDir::new("phone");
    let svc = open_services(&dir.0.join("data")).unwrap();
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    let sync = PhoneSync::new(Arc::clone(&vault) as Arc<dyn SyncVault>);
    Phone {
        svc,
        sync,
        vault,
        _dir: dir,
    }
}

/// The phone's join with a code typed as text (the command holds it in a [`TypedCode`]).
fn join(
    svc: &Services,
    sync: &PhoneSync,
    address: &str,
    code: String,
) -> Result<SyncView, PhoneError> {
    super::join(svc, sync, address, TypedCode::new(code))
}

fn assert_holds_no_secret(json: &str, secrets: &[&str]) {
    for s in secrets {
        assert!(!s.is_empty());
        assert!(!json.contains(s), "an answer carried a secret: {json}");
    }
}

#[test]
fn sync_phone_joins_a_computers_vault_and_keeps_the_key_in_the_keystore() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();

    let before = view(&phone.svc, &phone.sync).unwrap();
    assert!(
        !before.set_up && !before.on && !before.running,
        "{before:?}"
    );
    // The kinds' defaults before pairing: voiceprints off, Dictionary on.
    assert!(!before.voiceprints && before.dictionary);

    let code = computer.code();
    let joined = join(&phone.svc, &phone.sync, &url, code.clone()).unwrap();
    assert!(joined.set_up && joined.on, "{joined:?}");
    assert!(
        !joined.running,
        "nothing starts the sync thread yet (T10.8e)"
    );
    assert!(!phone.sync.running());
    assert_eq!(joined.address.as_deref(), Some(url.as_str()));
    assert!(
        !joined.voiceprints && joined.dictionary,
        "the desktop's defaults"
    );

    // The Keystore vault holds the computer's vault key and a token of its own.
    let theirs = computer.vault.load().unwrap().unwrap();
    let ours = phone.vault.load().unwrap().unwrap();
    assert_eq!(ours.key.as_bytes(), theirs.key.as_bytes());
    assert!(!ours.token.as_str().is_empty());
    assert_ne!(ours.token.as_str(), theirs.token.as_str());

    // Both see each other.
    let listed = devices(&phone.svc, &phone.sync).unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed.iter().filter(|d| d.this_device).count(), 1);
    assert_eq!(computer.devices().len(), 2);

    // No answer carries the code, the token or the key.
    let key_hex: String = ours
        .key
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let answers = [
        serde_json::to_string(&joined).unwrap(),
        serde_json::to_string(&listed).unwrap(),
        serde_json::to_string(&view(&phone.svc, &phone.sync).unwrap()).unwrap(),
    ];
    for json in &answers {
        assert_holds_no_secret(json, &[&code, ours.token.as_str(), &key_hex]);
    }
}

#[test]
fn sync_phone_join_refusals_are_fixed_copy() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    let table = table();

    // Addresses the rule refuses, in the phone's words; nothing is sent.
    let http = join(
        &phone.svc,
        &phone.sync,
        "http://sync.example.com",
        "x".into(),
    )
    .unwrap_err();
    assert_eq!(http.kind, INVALID_KIND);
    assert_eq!(
        Some(http.message.as_str()),
        table["phone"]["address_not_https"].as_str()
    );
    let bare = join(&phone.svc, &phone.sync, "sync.example.com", "x".into()).unwrap_err();
    assert_eq!(bare.message, "That is not a web address.");

    // A code that is not one, and one the relay does not hold.
    let bad = join(&phone.svc, &phone.sync, &url, "not a code".into()).unwrap_err();
    assert_eq!(bad.kind, SYNC_ERROR_KIND);
    assert_eq!(bad.message, problem_copy(SyncProblem::BadCode));
    let code = computer.code();
    join(&phone.svc, &phone.sync, &url, code.clone()).unwrap();
    let other = self::phone();
    let used = join(&other.svc, &other.sync, &url, code).unwrap_err();
    assert_eq!(used.message, problem_copy(SyncProblem::NoSlot));

    // A paired phone is refused before anything is sent: the code it was given still works on
    // another device.
    let fresh = computer.code();
    let again = join(&phone.svc, &phone.sync, &url, fresh.clone()).unwrap_err();
    assert_eq!(again.kind, ALREADY_PAIRED_KIND);
    assert_eq!(
        Some(ALREADY_PAIRED_COPY),
        table["phone"]["already_paired"].as_str()
    );
    assert_eq!(again.message, ALREADY_PAIRED_COPY);
    assert!(join(&other.svc, &other.sync, &url, fresh).is_ok());

    // No refusal names the code or the address.
    for e in [&http, &bare, &bad, &used, &again] {
        let json = serde_json::to_string(e).unwrap();
        assert!(
            !json.contains("sync.example.com") && !json.contains("127.0.0.1"),
            "{json}"
        );
    }
}

#[test]
fn sync_phone_removes_itself_and_forgets_the_key() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    assert_eq!(computer.devices().len(), 2);

    let removed = remove(&phone.svc, &phone.sync).unwrap();
    assert!(!removed.set_up && !removed.on, "{removed:?}");
    assert_eq!(removed.address, None);
    assert!(
        phone.vault.load().unwrap().is_none(),
        "the Keystore holds nothing"
    );
    assert!(!phone.sync.running());
    let left = computer.devices();
    assert_eq!(left.len(), 1, "the relay no longer lists the phone");
    assert!(left[0].this_device);
    // Not paired now: the device list says so.
    let e = devices(&phone.svc, &phone.sync).unwrap_err();
    assert_eq!(
        e.message,
        command_copy_in(SyncProblem::Vault, Wording::Phone)
    );
    // It can join again with a new code.
    assert!(join(&phone.svc, &phone.sync, &url, computer.code()).is_ok());
}

#[test]
fn sync_phone_kinds_switches_keep_the_desktops_defaults() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    let on = set_voiceprints(&phone.svc, &phone.sync, true).unwrap();
    assert!(on.voiceprints && on.dictionary);
    let off = set_dictionary(&phone.svc, &phone.sync, false).unwrap();
    assert!(off.voiceprints && !off.dictionary);
    let back = set_dictionary(&phone.svc, &phone.sync, true).unwrap();
    assert!(back.dictionary);
    let none = set_voiceprints(&phone.svc, &phone.sync, false).unwrap();
    assert!(!none.voiceprints);
    // The runtime's own switches: the store reads what the screen shows.
    let kinds = earshot_runtime::sync::sync_settings(&phone.svc.store())
        .unwrap()
        .kinds();
    assert!(!kinds.voiceprints && kinds.dictionary);
    assert!(!phone.sync.running());
    // A removal clears voiceprint sync: joining again asks for it afresh (biometric).
    set_voiceprints(&phone.svc, &phone.sync, true).unwrap();
    remove(&phone.svc, &phone.sync).unwrap();
    let rejoined = join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    assert!(!rejoined.voiceprints, "{rejoined:?}");
}

/// T10.8d review: a removal that fails (the relay out of reach) starts no sync thread on the
/// phone, which never ran one; the phone stays paired.
#[test]
fn sync_phone_a_failed_removal_starts_no_sync_thread() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone();
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    drop(env);
    let e = remove(&phone.svc, &phone.sync).unwrap_err();
    assert_eq!(
        e.message,
        command_copy_in(SyncProblem::Unreachable, Wording::Phone)
    );
    assert!(!phone.sync.running(), "nothing starts the sync thread");
    let still = view(&phone.svc, &phone.sync).unwrap();
    assert!(still.set_up && !still.running, "{still:?}");
}

/// T10.8d review: two joins at once never both pass the set-up check: one joins, the other is
/// refused as already paired, and the vault holds the one that joined.
#[test]
fn sync_phone_two_joins_at_once_pair_once() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = Arc::new(phone());
    let codes = [computer.code(), computer.code()];
    let start = Arc::new(std::sync::Barrier::new(2));
    let joins: Vec<_> = codes
        .into_iter()
        .map(|code| {
            let (phone, url, start) = (Arc::clone(&phone), url.clone(), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                join(&phone.svc, &phone.sync, &url, code).map(|v| v.set_up)
            })
        })
        .collect();
    let results: Vec<_> = joins.into_iter().map(|j| j.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r == &&Ok(true)).count(),
        1,
        "{results:?}"
    );
    let refused = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert_eq!(refused.kind, ALREADY_PAIRED_KIND);
    assert!(phone.vault.load().unwrap().is_some());
    assert_eq!(
        computer.devices().len(),
        2,
        "the relay registered the phone once"
    );
}

/// T10.8d review: the typed code is wiped on every path, here when the store did not open and
/// the join never ran.
#[test]
fn sync_phone_code_is_wiped_when_the_store_is_not_open() {
    let slot = crate::StoreSlot::default();
    slot.fill(Err(crate::data_folder_error(None)));
    let phone = phone();
    let before = WIPES.with(std::cell::Cell::get);
    let code = TypedCode::new("an-invented-code".into());
    let ran = std::cell::Cell::new(false);
    let e = crate::sync_step(&slot, Some(&phone.sync), Duration::ZERO, |s, sync| {
        ran.set(true);
        super::join(s, sync, "https://sync.example.com", code)
    })
    .unwrap_err();
    assert_eq!(e.kind, crate::DATA_FOLDER_KIND);
    assert!(!ran.get(), "the join did not run");
    assert_eq!(
        WIPES.with(std::cell::Cell::get),
        before + 1,
        "the code was wiped"
    );
    // And without the host (off the phone).
    let code = TypedCode::new("another-invented-code".into());
    let e = crate::sync_step(&slot, None, Duration::ZERO, |s, sync| {
        super::join(s, sync, "https://sync.example.com", code)
    })
    .unwrap_err();
    assert_eq!(e.message, SYNC_NOT_HERE_COPY);
    assert_eq!(WIPES.with(std::cell::Cell::get), before + 2);
}
