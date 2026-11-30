//! T10.8d: the phone pairs with a computer through the real relay, in process. The computer's
//! side is set up with the runtime's own functions, as the desktop's Sync page does; the phone's
//! vault is the real `KeystoreVault` over a fake Keystore, so it really receives the key and the
//! token. Every name holds `sync`.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_keystore_android::{Calls, IV_LEN, KeystoreVault, Secrets, TAG_LEN};
use earshot_runtime::sync::{MemoryVault, SyncHost, SyncProblem, SyncTiming, SyncVault};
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
        "without the screen lifecycle nothing starts the sync thread"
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

// ---- T10.8e: sync while the screen is in front ----

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How long a test waits for the lifecycle's thread to act on what it heard (a failing case only).
const SETTLE: Duration = Duration::from_secs(30);

fn quick() -> SyncTiming {
    SyncTiming {
        tick: Duration::from_millis(100),
        poll: Duration::from_millis(10),
        presence: Duration::from_millis(50),
    }
}

fn phone_with(timing: SyncTiming) -> Phone {
    let dir = TempDir::new("phone");
    let svc = open_services(&dir.0.join("data")).unwrap();
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    let sync = PhoneSync::with_timing(Arc::clone(&vault) as Arc<dyn SyncVault>, timing);
    Phone {
        svc,
        sync,
        vault,
        _dir: dir,
    }
}

/// A relay, a computer set up on it and a phone joined with `timing`.
fn joined(timing: SyncTiming) -> (Env, Computer, Phone) {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone_with(timing);
    join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    (env, computer, phone)
}

/// Starts the phone's screen lifecycle over its open store, as `run()` does.
fn run_screen(phone: &Phone) -> &SyncLifecycle {
    let svc = phone.svc.clone();
    phone.sync.run_with_screen(
        Box::new(move || StoreReady::Open(svc.clone())),
        crate::spawn_named,
    );
    phone.sync.lifecycle().unwrap()
}

impl Computer {
    /// Whether this computer sees the phone online.
    fn sees_phone_online(&self) -> bool {
        self.devices()
            .into_iter()
            .find(|d| !d.this_device)
            .is_some_and(|d| d.online)
    }

    /// The computer's own sync thread, running.
    fn sync(&self) -> SyncHost {
        let host = SyncHost::with_timing(Arc::clone(&self.vault) as Arc<dyn SyncVault>, quick());
        host.start_if_on(&self.svc);
        host
    }

    /// Stops the computer's sync thread `host` and waits for it (the phone's own files never
    /// name the host's thread calls: network_scan).
    fn stop(host: &SyncHost) {
        host.stop_thread_and_wait();
    }

    fn lists(&self, meeting: earshot_core::identity::EntityId) -> bool {
        lists(&self.svc, meeting)
    }
}

fn lists(svc: &Services, meeting: earshot_core::identity::EntityId) -> bool {
    crate::meeting_list(
        svc,
        &crate::phone_damage::PhoneDamage::default().reports(svc),
    )
    .unwrap()
    .meetings
    .iter()
    .any(|m| m.id == meeting.to_string())
}

/// One step that ran: its screen, what `still_shown` said (starts only) and its thread's name.
type Call = (Screen, Option<bool>, Option<String>);

/// Screen steps that record what ran, on which thread, and whether two ever ran at once; each
/// waits while the gate is closed.
#[derive(Default)]
struct Recorded {
    calls: Mutex<Vec<Call>>,
    busy: std::sync::atomic::AtomicUsize,
    overlapped: std::sync::atomic::AtomicBool,
    closed: Mutex<bool>,
    opened: std::sync::Condvar,
}

impl Recorded {
    fn step(&self, screen: Screen, still: Option<&dyn Fn() -> bool>) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.busy.fetch_add(1, SeqCst) > 0 {
            self.overlapped.store(true, SeqCst);
        }
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            closed = self.opened.wait(closed).unwrap();
        }
        drop(closed);
        let name = std::thread::current().name().map(str::to_owned);
        self.calls
            .lock()
            .unwrap()
            .push((screen, still.map(|f| f()), name));
        self.busy.fetch_sub(1, SeqCst);
    }

    fn gate(&self, closed: bool) {
        *self.closed.lock().unwrap() = closed;
        self.opened.notify_all();
    }

    fn screens(&self) -> Vec<Screen> {
        self.calls.lock().unwrap().iter().map(|c| c.0).collect()
    }
}

impl ScreenSteps for Recorded {
    fn shown(&self, still_shown: &dyn Fn() -> bool) {
        self.step(Screen::Shown, Some(still_shown));
    }
    fn hidden(&self) {
        self.step(Screen::Hidden, None);
    }
}

#[test]
fn sync_screen_steps_run_one_at_a_time_on_the_lifecycles_thread_and_the_last_screen_holds() {
    let rec = Arc::new(Recorded::default());
    rec.gate(true);
    // The app opens on its screen: the first step is a start, held at the gate.
    let life = SyncLifecycle::new(Arc::clone(&rec) as Arc<dyn ScreenSteps>, crate::spawn_named);
    wait_for("the first step never began", || {
        rec.busy.load(std::sync::atomic::Ordering::SeqCst) == 1
    });
    // A quick hide and show while it runs: heard on this thread without waiting.
    let heard_at = std::time::Instant::now();
    for screen in [Screen::Hidden, Screen::Shown, Screen::Hidden, Screen::Shown] {
        life.set(screen);
    }
    assert!(heard_at.elapsed() < Duration::from_secs(1), "set waited");
    assert!(!life.settled(Duration::from_millis(50)), "the step is held");
    rec.gate(false);
    assert!(life.settled(SETTLE));
    // The latest screen is acted on once, after the step that ran; never two at once.
    assert_eq!(rec.screens(), [Screen::Shown, Screen::Shown]);
    assert!(!rec.overlapped.load(std::sync::atomic::Ordering::SeqCst));
    for (_, _, name) in rec.calls.lock().unwrap().iter() {
        assert_eq!(name.as_deref(), Some(LIFECYCLE_THREAD));
    }
    life.set(Screen::Hidden);
    assert!(life.settled(SETTLE));
    assert_eq!(rec.screens().last(), Some(&Screen::Hidden));
    assert_eq!(life.screen(), Screen::Hidden);

    // A start held while the screen leaves finds it gone, and the hide follows.
    let rec = Arc::new(Recorded::default());
    rec.gate(true);
    let life = SyncLifecycle::new(Arc::clone(&rec) as Arc<dyn ScreenSteps>, crate::spawn_named);
    wait_for("the first step never began", || {
        rec.busy.load(std::sync::atomic::Ordering::SeqCst) == 1
    });
    life.set(Screen::Hidden);
    rec.gate(false);
    assert!(life.settled(SETTLE));
    let calls = rec.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, Screen::Shown);
    assert_eq!(calls[0].1, Some(false), "the start saw the screen gone");
    assert_eq!(calls[1].0, Screen::Hidden);
}

/// Spawns refused so far by [`refuse_once`].
static REFUSALS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Refuses the first thread asked of it, then starts them (as the system out of threads once).
fn refuse_once(name: &'static str, body: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    if REFUSALS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
        return Err(io::ErrorKind::Other.into());
    }
    crate::spawn_named(name, body)
}

fn refuse(_: &'static str, _: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    Err(io::ErrorKind::Other.into())
}

/// T10.8e review: with no lifecycle thread, waiting for it never waits (the main thread's close
/// is bounded by nothing else), and the next screen event tries the thread again.
#[test]
fn sync_screen_lifecycle_without_a_thread_never_waits_and_tries_again() {
    let rec = Arc::new(Recorded::default());
    let life = SyncLifecycle::new(Arc::clone(&rec) as Arc<dyn ScreenSteps>, refuse_once);
    // Never waits: asked to wait a minute, it answers at once.
    let asked = std::time::Instant::now();
    assert!(
        !life.settled(Duration::from_secs(60)),
        "nothing runs the steps"
    );
    assert!(asked.elapsed() < Duration::from_secs(5), "settled waited");
    assert!(rec.screens().is_empty());
    // Tries again: the next event gets its thread, which acts on the latest screen.
    life.set(Screen::Hidden);
    assert!(life.settled(SETTLE), "the second try runs the steps");
    assert_eq!(rec.screens(), [Screen::Hidden]);
    // A close with no thread answers at once too.
    let never = SyncLifecycle::new(Arc::clone(&rec) as Arc<dyn ScreenSteps>, refuse);
    let asked = std::time::Instant::now();
    assert!(!never.close(Duration::from_secs(60)));
    assert!(asked.elapsed() < Duration::from_secs(5), "close waited");
}

/// T10.8e review: the host's start acts only while the screen is in front, checked again after
/// the store answers; it waits for a store still opening and gives up on one that failed; a hide
/// pauses.
#[test]
fn sync_host_steps_start_only_while_shown_and_wait_for_the_store() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let (_env, _computer, phone) = joined(quick());
    let svc = phone.svc.clone();
    let looks = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&looks);
    // The store opens on the third look.
    let steps = HostSteps {
        sync: Arc::clone(&phone.sync.host),
        services: Box::new(move || match seen.fetch_add(1, SeqCst) {
            0 | 1 => StoreReady::StillOpening,
            _ => StoreReady::Open(svc.clone()),
        }),
    };
    // The screen gone before the start: nothing is asked of the store and nothing starts.
    steps.shown(&|| false);
    assert_eq!(looks.load(SeqCst), 0);
    assert!(!phone.sync.running());
    // The screen left while the store opened: checked again once it answered, so nothing starts.
    let checks = std::cell::Cell::new(0);
    steps.shown(&|| {
        checks.set(checks.get() + 1);
        checks.get() < 4
    });
    assert_eq!(looks.load(SeqCst), 3, "asked again while it was opening");
    assert!(
        !phone.sync.running(),
        "the screen had gone when the store answered"
    );
    // In front throughout: it starts.
    steps.shown(&|| true);
    assert!(phone.sync.running());
    steps.hidden();
    assert!(!phone.sync.running());
    // A store that failed to open: looked at again while the screen stays (a later entry may
    // open it, T10.8va), nothing starts, and it stops once the screen has gone.
    let failed = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&failed);
    let steps = HostSteps {
        sync: Arc::clone(&phone.sync.host),
        services: Box::new(move || {
            counted.fetch_add(1, SeqCst);
            StoreReady::Failed
        }),
    };
    let checks = std::cell::Cell::new(0);
    steps.shown(&|| {
        checks.set(checks.get() + 1);
        checks.get() < 4
    });
    assert_eq!(failed.load(SeqCst), 3);
    assert!(!phone.sync.running());
}

/// The production store look: still opening is asked again, a failed open is not.
#[test]
fn sync_store_ready_tells_opening_from_failed() {
    let opening = crate::StoreSlot::default();
    assert!(matches!(
        crate::store_ready_within(&opening, Duration::ZERO),
        StoreReady::StillOpening
    ));
    let failed = crate::StoreSlot::default();
    failed.fill(Err(crate::data_folder_error(None)));
    assert!(matches!(
        crate::store_ready_within(&failed, Duration::ZERO),
        StoreReady::Failed
    ));
    let dir = TempDir::new("store-ready");
    let open = crate::StoreSlot::default();
    open.fill(Ok(open_services(&dir.0.join("data")).unwrap()));
    assert!(matches!(
        crate::store_ready_within(&open, Duration::ZERO),
        StoreReady::Open(_)
    ));
}

/// T10.8e review: the run events reach the lifecycle as reviewed: `onResume` shows, `onPause`
/// hides, the app's exit closes, and window focus is read nowhere. A whole-file read of lib.rs's
/// code lines (T10.8k moves the phone's scans onto the shared shipped-code reader).
#[test]
fn sync_screen_events_are_wired_to_the_lifecycle() {
    fn squeezed(text: &str) -> String {
        text.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect()
    }
    fn wired(code: &str) -> bool {
        code.contains("tauri::RunEvent::Exit=>exiting(app),")
            && code.contains(
                "event:tauri::WindowEvent::Resumed,..}=>screen(app,phone_sync::Screen::Shown),",
            )
            && code.contains(
                "event:tauri::WindowEvent::Suspended,..}=>screen(app,phone_sync::Screen::Hidden),",
            )
            && code.matches("screen(app,").count() == 2
            && code.contains("sync.close(phone_sync::CLOSE_WAIT);")
            && !code.contains("Focused")
    }
    let code = squeezed(include_str!("lib.rs"));
    assert!(wired(&code));
    // Controls: the screens swapped, and focus read again, are both refused.
    let swapped = code
        .replace("Screen::Shown)", "Screen::Swap)")
        .replace("Screen::Hidden)", "Screen::Shown)")
        .replace("Screen::Swap)", "Screen::Hidden)");
    assert!(!wired(&swapped));
    let focus = code.replace(
        "WindowEvent::Resumed,",
        "WindowEvent::Resumed|tauri::WindowEvent::Focused(true),",
    );
    assert!(!wired(&focus));
    // A comment naming the wiring is not code.
    assert!(!squeezed("// tauri::RunEvent::Exit => exiting(app),\n").contains("Exit"));
}

/// T10.8e review: a join with the screen in front answers once sync has started, so the section
/// says it runs at once.
#[test]
fn sync_phone_join_answers_once_sync_runs() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone_with(quick());
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    assert!(!phone.sync.running(), "not paired: nothing runs");
    let joined = join(&phone.svc, &phone.sync, &url, computer.code()).unwrap();
    assert!(joined.running, "{joined:?}");
    phone.sync.close(CLOSE_WAIT);
}
#[test]
fn sync_phone_runs_while_the_screen_is_in_front_and_says_gone_when_it_leaves() {
    let (_env, computer, phone) = joined(quick());
    assert!(!phone.sync.running(), "nothing runs before the lifecycle");
    let life = run_screen(&phone);
    // The app opened on its screen: sync starts and the computer sees the phone.
    assert!(life.settled(SETTLE));
    assert!(phone.sync.running());
    assert!(view(&phone.svc, &phone.sync).unwrap().running);
    wait_for("the computer never saw the phone online", || {
        computer.sees_phone_online()
    });
    // The screen leaves: gone said before the step ends, and the thread paused.
    phone.sync.screen(Screen::Hidden);
    assert!(life.settled(SETTLE));
    assert!(!phone.sync.running());
    assert!(!view(&phone.svc, &phone.sync).unwrap().running);
    assert!(!computer.sees_phone_online(), "the phone said gone");
    // A quick show, hide and show: one running thread, online again.
    for screen in [Screen::Shown, Screen::Hidden, Screen::Shown] {
        phone.sync.screen(screen);
    }
    assert!(life.settled(SETTLE));
    assert!(phone.sync.running());
    wait_for("the phone never came back online", || {
        computer.sees_phone_online()
    });
    // An onResume heard while it runs changes nothing.
    phone.sync.screen(Screen::Shown);
    assert!(life.settled(SETTLE));
    assert!(phone.sync.running());
    // Closing says gone, waited for.
    phone.sync.close(CLOSE_WAIT);
    assert!(!phone.sync.running());
    assert!(!computer.sees_phone_online());
}

/// A recording's foreground service keeps the process alive with the screen away: that is no
/// reason to sync. A meeting made meanwhile goes out only once the screen is back.
#[test]
fn sync_phone_with_the_screen_away_does_not_sync_while_the_process_lives() {
    let (_env, computer, phone) = joined(quick());
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    phone.sync.screen(Screen::Hidden);
    assert!(life.settled(SETTLE));
    let made = earshot_views_testkit::call_meeting(&phone.svc, 41);
    // What else may run meanwhile starts nothing: a switch's tick and the lifecycle acting on
    // the screen again (as after a join).
    set_dictionary(&phone.svc, &phone.sync, true).unwrap();
    life.again();
    assert!(life.settled(SETTLE));
    let host = computer.sync();
    wait_for("the computer never synced", || {
        earshot_views::sync::view_in(&computer.svc, &host, Wording::Computer)
            .unwrap()
            .last_success_unix_ms
            .is_some()
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(!phone.sync.running());
    assert!(!computer.lists(made.meeting), "nothing went out");
    // The screen is back: the meeting goes out.
    phone.sync.screen(Screen::Shown);
    wait_for("the phone's meeting never reached the computer", || {
        computer.lists(made.meeting)
    });
    host.stop_thread_and_wait();
}

/// T10.8 lane review: a failed removal never starts the sync thread itself; it asks the screen
/// lifecycle to act again, so every start runs on the lifecycle's thread (where a hide's gone and
/// pause run one after the other) and only with the screen in front. Here the lifecycle's steps
/// touch no host: the thread that ran before the removal is not started again, and the
/// lifecycle was asked once more.
#[test]
fn sync_phone_a_failed_removal_leaves_the_start_to_the_lifecycle() {
    let (env, _computer, phone) = joined(quick());
    let rec = Arc::new(Recorded::default());
    let steps = Arc::clone(&rec) as Arc<dyn ScreenSteps>;
    assert!(
        phone
            .sync
            .life
            .set(SyncLifecycle::new(steps, crate::spawn_named))
            .is_ok()
    );
    let life = phone.sync.lifecycle().unwrap();
    assert!(life.settled(SETTLE));
    phone.sync.host.start_if_on(&phone.svc);
    assert!(phone.sync.running());
    let before = rec.screens().len();
    drop(env);
    let e = remove(&phone.svc, &phone.sync).unwrap_err();
    assert_eq!(
        e.message,
        command_copy_in(SyncProblem::Unreachable, Wording::Phone)
    );
    assert!(!phone.sync.running(), "the removal started no thread");
    assert!(life.settled(SETTLE));
    assert_eq!(rec.screens().len(), before + 1, "the lifecycle acted again");
    assert!(view(&phone.svc, &phone.sync).unwrap().set_up);
}

/// The control of the test above with the real lifecycle: the screen in front, a failed removal
/// leaves sync running again (started by the lifecycle); with the screen away, nothing runs.
#[test]
fn sync_phone_a_failed_removal_syncs_again_only_with_the_screen_in_front() {
    for screen in [Screen::Shown, Screen::Hidden] {
        let (env, _computer, phone) = joined(quick());
        let life = run_screen(&phone);
        phone.sync.screen(screen);
        assert!(life.settled(SETTLE));
        drop(env);
        assert!(remove(&phone.svc, &phone.sync).is_err());
        assert!(life.settled(SETTLE));
        assert_eq!(phone.sync.running(), screen == Screen::Shown, "{screen:?}");
        phone.sync.close(CLOSE_WAIT);
    }
}

/// T10.8f review: a meeting pulled from another device has no recording on the phone, and its
/// detail says it was recorded elsewhere (`recorded_elsewhere`). The control: the phone's own
/// meeting, after the same sync, does not say so.
#[test]
fn sync_phone_pulls_a_meeting_recorded_on_another_device() {
    let (_env, computer, phone) = joined(quick());
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 42);
    let ours = earshot_views_testkit::call_meeting(&phone.svc, 41);
    let host = computer.sync();
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the computer's meeting never reached the phone", || {
        lists(&phone.svc, theirs.meeting)
    });
    let detail_of = |meeting| {
        crate::meeting_detail(
            &phone.svc,
            meeting,
            std::collections::BTreeMap::new(),
            &crate::phone_damage::PhoneDamage::default().reports(&phone.svc),
        )
        .unwrap()
    };
    let detail = detail_of(theirs.meeting);
    assert!(!detail.audio_kept, "the recording is on the computer");
    assert!(detail.recorded_elsewhere, "recorded on the computer");
    let own = detail_of(ours.meeting);
    assert!(!own.recorded_elsewhere, "the phone's own meeting");
    host.stop_thread_and_wait();
    phone.sync.close(CLOSE_WAIT);
}

#[test]
fn sync_shared_notes_sweep_removes_every_share_and_nothing_else() {
    let dir = TempDir::new("sweep");
    let notes = dir.0.join(crate::vault_folder::SHARED_NOTES_DIR);
    assert_eq!(sweep_shared_notes(&notes), 0, "no folder: nothing");
    for share in ["a", "b"] {
        std::fs::create_dir_all(notes.join(share)).unwrap();
        std::fs::write(notes.join(share).join("Note.md"), "invented").unwrap();
    }
    std::fs::write(notes.join("stray"), "invented").unwrap();
    std::fs::write(dir.0.join("beside.txt"), "kept").unwrap();
    assert_eq!(sweep_shared_notes(&notes), 3);
    assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 0);
    assert!(
        dir.0.join("beside.txt").exists(),
        "only the shared notes go"
    );
}

/// What a tick brought reaches the screen as ids, and a pulled meeting deletion sweeps the
/// shared notes (a meeting that arrives does not).
#[test]
fn sync_phone_hears_changes_and_a_pulled_deletion_sweeps_the_shared_notes() {
    let (_env, computer, phone) = joined(quick());
    let cache = TempDir::new("cache");
    let notes = cache.0.join(crate::vault_folder::SHARED_NOTES_DIR);
    for share in ["a", "b"] {
        std::fs::create_dir_all(notes.join(share)).unwrap();
        std::fs::write(notes.join(share).join("Note.md"), "invented").unwrap();
    }
    let heard: Arc<Mutex<Vec<SyncEvent>>> = Arc::default();
    let told = Arc::clone(&heard);
    let svc = phone.svc.clone();
    phone.sync.hear_changes(
        Arc::new(move |e: &SyncEvent| told.lock().unwrap().push(e.clone())),
        {
            let notes = notes.clone();
            Arc::new(move || Some(notes.clone()))
        },
        Arc::new(move || Some(svc.clone())),
    );
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 43);
    let host = computer.sync();
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    let id = theirs.meeting.to_string();
    let heard_meeting = || {
        heard
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.meetings.contains(&id))
    };
    wait_for("the phone never heard the meeting", heard_meeting);
    let json = serde_json::to_value(heard.lock().unwrap()[0].clone()).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["meetings", "people"]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        std::fs::read_dir(&notes).unwrap().count(),
        2,
        "a meeting that arrived sweeps nothing"
    );
    computer.svc.delete_meeting(theirs.meeting).unwrap();
    wait_for("the pulled deletion never swept the shared notes", || {
        std::fs::read_dir(&notes).unwrap().count() == 0
    });
    host.stop_thread_and_wait();
    phone.sync.close(CLOSE_WAIT);
}

/// The kind switches ask the running thread for a tick now (restored in T10.8e), so a change
/// goes out at once rather than at the next regular tick.
#[test]
fn sync_phone_kind_switches_tick_now() {
    let slow = SyncTiming {
        tick: Duration::from_secs(600),
        poll: Duration::from_secs(600),
        presence: Duration::from_secs(600),
    };
    let (_env, _computer, phone) = joined(slow);
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    let last = || view(&phone.svc, &phone.sync).unwrap().last_success_unix_ms;
    wait_for("the first tick never ran", || last().is_some());
    for switch in [true, false] {
        let before = last();
        std::thread::sleep(Duration::from_millis(20));
        if switch {
            set_voiceprints(&phone.svc, &phone.sync, true).unwrap();
        } else {
            set_dictionary(&phone.svc, &phone.sync, false).unwrap();
        }
        wait_for("the switch did not tick now", || last() > before);
    }
    phone.sync.close(CLOSE_WAIT);
}

/// The screen's event has the desktop's shape: the shared bindings' `SyncEvent` keys and name.
#[test]
fn sync_event_is_the_desktops_shape() {
    let bindings = include_str!("../../../../packages/ui/src/ipc/bindings.ts");
    assert!(bindings.contains(&format!("makeEvent<SyncEvent>(\"{SYNC_EVENT}\")")));
    let ty = bindings
        .split_once("export type SyncEvent = {")
        .and_then(|(_, rest)| rest.split_once('}'))
        .map(|(body, _)| body)
        .unwrap();
    // Field lines only (doc comments start with `/` or `*`).
    let keys: Vec<&str> = ty
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('/') && !l.starts_with('*'))
        .filter_map(|l| l.split_once(':').map(|(k, _)| k))
        .collect();
    assert_eq!(keys, ["meetings", "people"], "{ty}");
}

// ---- T10.8g: one bounded pass after a meeting ----

/// A computer set up on the relay and a phone joined through `address` (the relay itself when
/// `None`, else a proxy in front of it), nothing syncing.
fn joined_through(env: &Env, address: Option<&str>) -> (Computer, Phone) {
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let phone = phone_with(quick());
    join(
        &phone.svc,
        &phone.sync,
        address.unwrap_or(&url),
        computer.code(),
    )
    .unwrap();
    (computer, phone)
}

/// The computer's last sync that went through.
fn last_success(computer: &Computer) -> Option<u64> {
    earshot_runtime::sync::sync_status(&computer.svc.store())
        .unwrap()
        .last_success_unix_ms
}

/// The computer syncs once more on its own thread, then stops: what the relay holds has reached
/// it.
fn computer_pulls(computer: &Computer) {
    let before = last_success(computer);
    let host = computer.sync();
    wait_for("the computer never synced", || {
        last_success(computer).is_some_and(|t| Some(t) != before)
    });
    host.stop_thread_and_wait();
}

#[test]
fn sync_pass_after_cleanup_pushes_a_finished_meeting_within_the_window() {
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let made = earshot_views_testkit::call_meeting(&phone.svc, 51);
    let clock = earshot_proc::HandClock::default();
    let outcome = phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake());
    assert_eq!(outcome, PassOutcome::Done(Ok(())));
    assert!(!phone.sync.running(), "no standing sync after the pass");
    assert!(!phone.sync.passing());
    computer_pulls(&computer);
    assert!(
        computer.lists(made.meeting),
        "the meeting reached the computer"
    );
    assert_eq!(AFTER_MEETING_LIMIT, Duration::from_secs(60));
}

#[test]
fn sync_pass_after_cleanup_runs_nothing_with_sync_off_or_unpaired() {
    let clock = earshot_proc::HandClock::default();
    let lone = phone_with(quick());
    earshot_views_testkit::call_meeting(&lone.svc, 52);
    assert_eq!(
        lone.sync.pass_after_cleanup_on(&lone.svc, &clock.awake()),
        PassOutcome::Off
    );
    assert!(!lone.sync.passing());
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let made = earshot_views_testkit::call_meeting(&phone.svc, 53);
    earshot_runtime::sync::set_sync_on(&phone.svc, false).unwrap();
    assert_eq!(
        phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake()),
        PassOutcome::Off
    );
    assert!(!phone.sync.passing());
    computer_pulls(&computer);
    assert!(!computer.lists(made.meeting), "nothing went out");
}

/// Joins `pass`, failing the test if it has not ended within a bound (a failing case only).
fn join_within<T>(pass: std::thread::ScopedJoinHandle<'_, T>) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !pass.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the pass never returned"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    pass.join().unwrap()
}

/// The runtime's push page (`sync::engine::PUSH_PAGE`, crate-private): rows sent per request at
/// most.
const PUSH_PAGE: u64 = 200;

/// A relay that stops answering while the first of several push pages is on the wire: the pass
/// stops at the limit (time awake, not time asleep) and returns at once; once the relay answers,
/// that page arrives and nothing after it goes out (no second page, no pull), the cut tick records
/// no success and no problem, and the next time the screen is in front the rest goes.
#[test]
fn sync_pass_after_cleanup_past_the_limit_sends_only_the_page_already_on_the_wire() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (computer, phone) = joined_through(&env, Some(&proxy.url()));
    let made: Vec<_> = (0..60)
        .map(|i| earshot_views_testkit::call_meeting(&phone.svc, 100 + i).meeting)
        .collect();
    let before = view(&phone.svc, &phone.sync).unwrap();
    assert!(
        before.waiting > 2 * PUSH_PAGE,
        "more than two push pages wait: {}",
        before.waiting
    );
    proxy.shut(true);
    let earlier = proxy.starts().len();
    let clock = earshot_proc::HandClock::default();
    let awake = clock.awake();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| phone.sync.pass_after_cleanup_on(&phone.svc, &awake));
        wait_for("the pass never reached the relay", || proxy.waiting() > 0);
        assert_eq!(
            proxy.starts().get(earlier).map(String::as_str),
            Some("POST")
        );
        clock.sleep(Duration::from_secs(300));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!pass.is_finished(), "time asleep counted against the limit");
        clock.advance(AFTER_MEETING_LIMIT);
        join_within(pass)
    });
    assert_eq!(outcome, PassOutcome::LimitReached);
    assert!(
        phone.sync.passing(),
        "the pass returned without waiting for its request"
    );
    // The relay answers the request that was on the wire at the limit.
    proxy.shut(false);
    wait_for("the stopped pass never ended", || !phone.sync.passing());
    let after = view(&phone.svc, &phone.sync).unwrap();
    assert_eq!(after.last_success_unix_ms, before.last_success_unix_ms);
    assert_eq!(after.problem, None, "the cut tick sent nothing more");
    assert_eq!(
        after.waiting,
        before.waiting - PUSH_PAGE,
        "exactly the first page went out"
    );
    assert_eq!(
        proxy.starts().len(),
        earlier + 1,
        "no connection after the stop"
    );
    computer_pulls(&computer);
    assert!(computer.lists(made[0]), "the page on the wire arrived");
    assert!(
        !computer.lists(*made.last().unwrap()),
        "nothing after that page went out"
    );
    assert!(!phone.sync.running(), "no standing sync after the pass");
    // The next time the app is open.
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the next open never sent the rest", || {
        computer_pulls(&computer);
        computer.lists(*made.last().unwrap())
    });
    phone.sync.close(CLOSE_WAIT);
}

/// A pulled page that arrives after the stop is not applied: the cursor has not moved, so the
/// next open reads it again.
#[test]
fn sync_pass_after_cleanup_applies_no_page_that_arrives_after_the_stop() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (computer, phone) = joined_through(&env, Some(&proxy.url()));
    // The phone's own rows go out first, so the next pass's first request is its pull.
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 57);
    computer_pulls(&computer);
    proxy.shut(true);
    let earlier = proxy.starts().len();
    let awake = clock.awake();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| phone.sync.pass_after_cleanup_on(&phone.svc, &awake));
        wait_for("the pass never reached the relay", || proxy.waiting() > 0);
        assert_eq!(
            proxy.starts().get(earlier).map(String::as_str),
            Some("GET "),
            "the request on the wire is the pull"
        );
        clock.advance(AFTER_MEETING_LIMIT);
        join_within(pass)
    });
    assert_eq!(outcome, PassOutcome::LimitReached);
    proxy.shut(false);
    wait_for("the stopped pass never ended", || !phone.sync.passing());
    assert!(
        !lists(&phone.svc, theirs.meeting),
        "the page that came after the stop was not applied"
    );
    assert_eq!(view(&phone.svc, &phone.sync).unwrap().problem, None);
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the next open never read the page again", || {
        lists(&phone.svc, theirs.meeting)
    });
    phone.sync.close(CLOSE_WAIT);
}

/// The negative control (AGENTS M14): the same limit on a clock that counts time asleep stops at
/// a sleep, which the phone's awake clock does not.
#[test]
fn sync_pass_after_cleanup_limit_on_a_wall_clock_counts_a_sleep() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (_computer, phone) = joined_through(&env, Some(&proxy.url()));
    earshot_views_testkit::call_meeting(&phone.svc, 58);
    proxy.shut(true);
    let clock = earshot_proc::HandClock::default();
    let wall = clock.wall();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| phone.sync.pass_after_cleanup_on(&phone.svc, &wall));
        wait_for("the pass never reached the relay", || proxy.waiting() > 0);
        clock.sleep(AFTER_MEETING_LIMIT);
        join_within(pass)
    });
    assert_eq!(outcome, PassOutcome::LimitReached);
    proxy.drop_waiting();
    wait_for("the stopped pass never ended", || !phone.sync.passing());
}

/// T10.8g review: what a pass pulls reaches the change listener as a thread's tick does, so a
/// meeting deleted on another device sweeps the phone's shared notes.
#[test]
fn sync_pass_after_cleanup_tells_a_pulled_deletion_and_sweeps_the_shared_notes() {
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let cache = TempDir::new("pass-cache");
    let notes = cache.0.join(crate::vault_folder::SHARED_NOTES_DIR);
    std::fs::create_dir_all(notes.join("a")).unwrap();
    std::fs::write(notes.join("a").join("Note.md"), "invented").unwrap();
    let heard: Arc<Mutex<Vec<SyncEvent>>> = Arc::default();
    let told = Arc::clone(&heard);
    let svc = phone.svc.clone();
    phone.sync.hear_changes(
        Arc::new(move |e: &SyncEvent| told.lock().unwrap().push(e.clone())),
        {
            let notes = notes.clone();
            Arc::new(move || Some(notes.clone()))
        },
        Arc::new(move || Some(svc.clone())),
    );
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 56);
    computer_pulls(&computer);
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    let id = theirs.meeting.to_string();
    let heard_times = || {
        heard
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.meetings.contains(&id))
            .count()
    };
    assert_eq!(heard_times(), 1, "the pass told what it pulled");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        std::fs::read_dir(&notes).unwrap().count(),
        1,
        "a meeting that arrived sweeps nothing"
    );
    computer.svc.delete_meeting(theirs.meeting).unwrap();
    computer_pulls(&computer);
    assert_eq!(
        phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake()),
        PassOutcome::Done(Ok(()))
    );
    assert_eq!(heard_times(), 2, "the pass told the pulled deletion");
    wait_for("the pulled deletion never swept the shared notes", || {
        std::fs::read_dir(&notes).unwrap().count() == 0
    });
}

/// With the screen in front the running thread does the work: no second client ticks beside it.
#[test]
fn sync_pass_after_cleanup_never_runs_beside_the_running_thread() {
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    assert!(phone.sync.running());
    let made = earshot_views_testkit::call_meeting(&phone.svc, 55);
    let clock = earshot_proc::HandClock::default();
    assert_eq!(
        phone.sync.pass_after_cleanup_on(&phone.svc, &clock.awake()),
        PassOutcome::ThreadRunning
    );
    assert!(!phone.sync.passing());
    wait_for("the running thread never sent the meeting", || {
        computer_pulls(&computer);
        computer.lists(made.meeting)
    });
    phone.sync.close(CLOSE_WAIT);
}

/// `run()` gives the recording screen the pass after each cleanup, through the phone's host.
#[test]
fn sync_pass_after_cleanup_is_wired_to_the_recording_screens_cleanups() {
    fn squeezed(text: &str) -> String {
        text.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect()
    }
    let code = squeezed(include_str!("lib.rs"));
    assert!(code.contains("let_=after_sync.pass_after_cleanup(&services);"));
    assert!(code.contains(".with_after_cleanup(after),"));
    assert_eq!(code.matches(".pass_after_cleanup(").count(), 1);
    // The phone's one call of the host's pass (`PhoneSync::pass`) serves the pass after a meeting
    // (and the push before an online summary), which runs no offload step; since T10.8vc the
    // background run makes the one call of the pass with the offload step
    // (`PhoneSync::pass_offloading`). Each with its own limit.
    let phone_sync = squeezed(include_str!("phone_sync.rs"));
    assert!(phone_sync.contains("self.host.pass_within(services,limit,clock)"));
    assert_eq!(phone_sync.matches(".pass_within(").count(), 1);
    assert!(phone_sync.contains("self.host.pass_offloading_within(services,limit,clock)"));
    assert_eq!(phone_sync.matches(".pass_offloading_within(").count(), 1);
    assert!(phone_sync.contains("self.pass(services,AFTER_MEETING_LIMIT,clock)"));
    assert!(phone_sync.contains("self.pass_offloading(services,BACKGROUND_LIMIT,clock)"));
    assert_eq!(phone_sync.matches("self.pass_offloading(").count(), 1);
    assert!(!phone_sync.contains("self.pass(services,BACKGROUND_LIMIT,clock)"));
    // On the awake clock (AGENTS M14), never a clock that counts a sleep.
    assert!(
        phone_sync
            .contains("self.pass_after_cleanup_on(services,&earshot_proc::AwakeClock::system())")
    );
    assert!(phone_sync.contains(
        "self.pass_in_background_on(services,cleaning,&earshot_proc::AwakeClock::system())"
    ));
    assert_eq!(phone_sync.matches("AwakeClock::system()").count(), 2);
    // A Finish (T10.4m) runs with the app open, where the thread does the work: no pass.
    let finish = squeezed(include_str!("finish_meeting.rs"));
    assert!(!finish.contains("pass_after_cleanup"));
    assert!(!finish.contains("with_after_cleanup"));
}

// Damaged items on the phone (T10.8e2b), over these helpers.
#[path = "phone_damage_tests.rs"]
mod damage;

// Summaries asked of a computer (T10.9a), over these helpers.
#[path = "phone_summary_tests.rs"]
mod summaries;

// The process's shared state and the background pass (T10.8va), over these helpers.
#[path = "phone_shared_tests.rs"]
mod shared;

/// T10.8vb: whether the background work is enqueued follows the phone's state.
#[path = "phone_background_tests.rs"]
mod background;

impl Computer {
    /// The name the computer's device list gives the phone (from the phone's presence).
    fn phone_name(&self) -> Option<String> {
        self.devices()
            .into_iter()
            .find(|d| !d.this_device)
            .and_then(|d| d.name)
    }
}

/// T10.8q: the phone renames itself through the desktop's rule and the runtime's own setting;
/// the name is trimmed, shows in the phone's view and reaches the computer's device list with the
/// next presence (as a computer's rename does).
#[test]
fn sync_phone_renames_itself_and_the_computer_lists_the_new_name() {
    let (_env, computer, phone) = joined(quick());
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the computer never saw the phone", || {
        computer.phone_name().is_some()
    });
    let renamed = set_device_name(&phone.svc, &phone.sync, "  Invented pocket ").unwrap();
    assert_eq!(renamed.device_name, "Invented pocket");
    assert_eq!(
        earshot_runtime::sync::sync_settings(&phone.svc.store())
            .unwrap()
            .device_name,
        "Invented pocket"
    );
    wait_for("the computer never heard the new name", || {
        computer.phone_name().as_deref() == Some("Invented pocket")
    });
    // Empty goes back to the device's own name: on a phone `PHONE_NAME` ("Phone"), which the
    // computer hears. On the build host the same rule gives the host's name, so this checks the
    // rule (`own_name` for a phone gives `PHONE_NAME`).
    let back = set_device_name(&phone.svc, &phone.sync, "   ").unwrap();
    let own = earshot_runtime::sync::computer_name();
    assert_eq!(back.device_name, own);
    assert_eq!(
        earshot_runtime::sync::own_name(true, Some("Invented desk".into())),
        earshot_runtime::sync::PHONE_NAME
    );
    wait_for("the computer never heard the phone's own name", || {
        computer.phone_name().as_deref() == Some(own.as_str())
    });
    phone.sync.close(CLOSE_WAIT);
}

/// T10.8q review: a stored rename answers success even when the read after it fails, with the
/// stored name; a read failing before the write refuses and stores nothing (the control).
#[test]
fn sync_phone_rename_answers_success_when_the_read_after_it_fails() {
    let phone = phone();
    let reads = std::cell::Cell::new(0);
    let failing = || PhoneError::new(SYNC_ERROR_KIND, "invented read failure", false);
    let second_fails = || {
        reads.set(reads.get() + 1);
        if reads.get() == 1 {
            view(&phone.svc, &phone.sync)
        } else {
            Err(failing())
        }
    };
    let saved = set_device_name_reading(&phone.svc, " Invented pocket ", second_fails).unwrap();
    assert_eq!(reads.get(), 2, "read before and after the write");
    assert_eq!(saved.device_name, "Invented pocket");
    assert_eq!(
        view(&phone.svc, &phone.sync).unwrap().device_name,
        "Invented pocket"
    );
    // Control: the first read failing refuses before anything is stored.
    let e = set_device_name_reading(&phone.svc, "Invented other", || Err(failing())).unwrap_err();
    assert_eq!(e.message, "invented read failure");
    assert_eq!(
        view(&phone.svc, &phone.sync).unwrap().device_name,
        "Invented pocket"
    );
}

/// T10.8q review: the phone's rename refusals map to the phone's errors: a long name is the
/// shared copy with kind `invalid_setting`, a store or vault problem the phone's sync copy (the
/// read-after-write rule is tested once, in earshot-views).
#[test]
fn sync_phone_rename_errors_are_the_phones() {
    let long = rename_error(RenameRefused::TooLong);
    assert_eq!(
        (long.kind.as_str(), long.message.as_str()),
        (INVALID_KIND, earshot_views::sync::DEVICE_NAME_TOO_LONG)
    );
    let store = rename_error(RenameRefused::Sync(SyncProblem::Store));
    assert_eq!(store.kind, SYNC_ERROR_KIND);
    assert_eq!(
        store.message,
        command_copy_in(SyncProblem::Store, Wording::Phone)
    );
}

/// T10.8q review: the rename asks for no tick, because a tick sends no presence: with a long
/// presence interval the computer still lists the old name after a rename while ticks run (the
/// name waits for the next beat), so a nudge here could not be told apart by any test.
#[test]
fn sync_phone_rename_goes_out_with_the_next_presence_not_a_tick() {
    let timing = SyncTiming {
        tick: Duration::from_millis(50),
        poll: Duration::from_millis(10),
        presence: Duration::from_secs(600),
    };
    let (_env, computer, phone) = joined(timing);
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the computer never saw the phone", || {
        computer.phone_name().is_some()
    });
    let first = computer.phone_name();
    set_device_name(&phone.svc, &phone.sync, "Invented pocket").unwrap();
    let before = view(&phone.svc, &phone.sync).unwrap().last_success_unix_ms;
    wait_for("no tick ran after the rename", || {
        view(&phone.svc, &phone.sync).unwrap().last_success_unix_ms > before
    });
    assert_eq!(computer.phone_name(), first, "a tick carried the name");
    phone.sync.close(CLOSE_WAIT);
}

/// T10.8q: a name over the limit is refused with the desktop's copy and nothing is stored.
#[test]
fn sync_phone_rename_refuses_a_long_name_with_the_shared_copy() {
    let phone = phone();
    set_device_name(&phone.svc, &phone.sync, "Invented pocket").unwrap();
    let long = "x".repeat(earshot_runtime::sync::MAX_DEVICE_NAME + 1);
    let e = set_device_name(&phone.svc, &phone.sync, &long).unwrap_err();
    assert_eq!(e.kind, INVALID_KIND);
    assert_eq!(e.message, earshot_views::sync::DEVICE_NAME_TOO_LONG);
    assert_eq!(
        table()["device_name_too_long"].as_str(),
        Some(e.message.as_str())
    );
    assert_eq!(
        view(&phone.svc, &phone.sync).unwrap().device_name,
        "Invented pocket"
    );
}
