//! T10.8va: the process's shared state and the background sync pass, over the real relay in
//! process (the pairing tests' helpers, `phone_sync_tests.rs`). Every name holds `sync`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::finish_meeting::{Cleaning, Phase};
use crate::phone_shared::{Shared, SharedCell, app_data_dir_of, attach_screen, background_pass};

/// How long a background run waits for the store in these tests (a failing case only).
const STORE_WAIT: Duration = Duration::from_secs(30);

/// A phone's sync host over the real Keystore vault and a fake Keystore, quick timings.
fn phone_host() -> Arc<PhoneSync> {
    let vault = Arc::new(KeystoreVault::new(Secrets::new(MemoryKeystore::default())));
    Arc::new(PhoneSync::with_timing(vault as Arc<dyn SyncVault>, quick()))
}

/// What makes the shared state, as `phone_shared::production` does (the production opener with
/// recovery first, over `data`), counting the opens in `opens` and the makes in `makes`.
fn maker(
    data: PathBuf,
    sync: Option<Arc<PhoneSync>>,
    notes: Option<PathBuf>,
    opens: &Arc<AtomicUsize>,
    makes: &Arc<AtomicUsize>,
) -> impl FnOnce() -> Shared {
    let opens = Arc::clone(opens);
    let makes = Arc::clone(makes);
    move || {
        makes.fetch_add(1, Ordering::SeqCst);
        let inner = crate::opener(Ok(data), crate::RECOVER);
        Shared::new(
            Box::new(move || {
                opens.fetch_add(1, Ordering::SeqCst);
                inner()
            }),
            sync,
            notes,
            crate::spawn_named,
        )
    }
}

/// A maker that must never run: the state was made already.
fn never() -> Shared {
    panic!("the shared state was made twice")
}

fn same(a: &Shared, b: &Shared) -> bool {
    Arc::ptr_eq(&a.slot, &b.slot)
        && Arc::ptr_eq(&a.cleaning, &b.cleaning)
        && match (&a.sync, &b.sync) {
            (Some(x), Some(y)) => Arc::ptr_eq(x, y),
            _ => false,
        }
}

/// The events the web view would hear.
type Heard = Arc<Mutex<Vec<SyncEvent>>>;

fn emit_into(heard: &Heard) -> crate::phone_shared::Emit {
    let heard = Arc::clone(heard);
    Arc::new(move |e: &SyncEvent| heard.lock().unwrap().push(e.clone()))
}

/// The screen's setup came first: a background run later in the process takes the same store,
/// host and claims (nothing is made or opened twice) and leaves the work to the screen's running
/// thread, so no second client ticks beside it.
#[test]
fn sync_shared_state_made_by_the_screen_is_the_background_runs() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-screen");
    let (opens, makes) = (Arc::default(), Arc::default());
    let cell = SharedCell::new();
    let sync = phone_host();
    let screen = cell.get_or_init(maker(
        dir.0.join("data"),
        Some(Arc::clone(&sync)),
        None,
        &opens,
        &makes,
    ));
    let heard: Heard = Arc::default();
    attach_screen(screen, emit_into(&heard), crate::spawn_named);
    let svc = screen.slot.services(STORE_WAIT).unwrap();
    join(&svc, &sync, &url, computer.code()).unwrap();
    assert!(sync.lifecycle().unwrap().settled(SETTLE));
    wait_for("the screen's thread never ran", || sync.running());
    let background = cell.get_or_init(never);
    assert!(same(screen, background));
    assert!(Arc::ptr_eq(background.sync.as_ref().unwrap(), &sync));
    assert_eq!(
        background_pass(background, STORE_WAIT),
        Background::Done,
        "the screen's thread does the work"
    );
    assert!(!sync.passing(), "no second client ticked beside the thread");
    assert_eq!(makes.load(Ordering::SeqCst), 1);
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    sync.close(CLOSE_WAIT);
}

/// A background run came first (WorkManager started the process): it opens the store and passes
/// on its own; a screen opened later in the same process takes the same state, runs its
/// lifecycle on the same host and hears ticks through the listener it gives then.
#[test]
fn sync_shared_state_made_by_a_background_run_is_the_screens() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-background");
    let (opens, makes) = (Arc::default(), Arc::default());
    let cell = SharedCell::new();
    let sync = phone_host();
    let background = cell.get_or_init(maker(
        dir.0.join("data"),
        Some(Arc::clone(&sync)),
        None,
        &opens,
        &makes,
    ));
    let svc = background.slot.services(STORE_WAIT).unwrap();
    join(&svc, &sync, &url, computer.code()).unwrap();
    let made = earshot_views_testkit::call_meeting(&svc, 201);
    assert_eq!(background_pass(background, STORE_WAIT), Background::Done);
    assert!(!sync.running(), "a background run starts no thread");
    computer_pulls(&computer);
    assert!(computer.lists(made.meeting), "the background run pushed");
    // The screen, later in the same process.
    let screen = cell.get_or_init(never);
    assert!(same(background, screen));
    let heard: Heard = Arc::default();
    attach_screen(screen, emit_into(&heard), crate::spawn_named);
    wait_for("the screen's thread never ran", || sync.running());
    let theirs = earshot_views_testkit::call_meeting(&computer.svc, 202);
    computer_pulls(&computer);
    let id = theirs.meeting.to_string();
    wait_for("the web view never heard the pulled meeting", || {
        heard
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.meetings.contains(&id))
    });
    assert_eq!(makes.load(Ordering::SeqCst), 1);
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    sync.close(CLOSE_WAIT);
}

/// Before any screen gives a listener, a tick's changes reach no web view (and nothing fails);
/// the listener given later hears the next tick. Control for the test above: the listener is
/// read at each tick, not when the host was made.
#[test]
fn sync_shared_state_tells_the_web_view_only_once_a_screen_gave_a_listener() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-emit");
    let (opens, makes) = (Arc::default(), Arc::default());
    let sync = phone_host();
    let shared = maker(
        dir.0.join("data"),
        Some(Arc::clone(&sync)),
        None,
        &opens,
        &makes,
    )();
    let svc = shared.slot.services(STORE_WAIT).unwrap();
    join(&svc, &sync, &url, computer.code()).unwrap();
    let first = earshot_views_testkit::call_meeting(&computer.svc, 203);
    computer_pulls(&computer);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    assert!(lists(&svc, first.meeting), "the pass pulled it");
    let heard: Heard = Arc::default();
    shared.emit(emit_into(&heard));
    assert!(heard.lock().unwrap().is_empty(), "nothing heard before");
    let second = earshot_views_testkit::call_meeting(&computer.svc, 204);
    computer_pulls(&computer);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    let events = heard.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .any(|e| e.meetings.contains(&second.meeting.to_string())),
        "{events:?}"
    );
}

/// Off when the phone is not paired, when sync is off, and on a build without sync; run again
/// later when the store cannot be opened.
#[test]
fn sync_background_pass_is_off_unpaired_or_turned_off_and_retries_without_a_store() {
    let dir = TempDir::new("shared-off");
    let (opens, makes) = (Arc::default(), Arc::default());
    let lone = maker(dir.0.join("lone"), Some(phone_host()), None, &opens, &makes)();
    assert_eq!(background_pass(&lone, STORE_WAIT), Background::Off);
    let env = relay();
    let (_computer, phone) = joined_through(&env, None);
    earshot_runtime::sync::set_sync_on(&phone.svc, false).unwrap();
    let cleaning = Cleaning::default();
    assert_eq!(
        phone.sync.pass_in_background(&phone.svc, &cleaning),
        Background::Off
    );
    let without = maker(dir.0.join("none"), None, None, &opens, &makes)();
    assert_eq!(background_pass(&without, STORE_WAIT), Background::Off);
    let unopened = Shared::new(
        Box::new(|| Err(crate::data_folder_error(None))),
        Some(phone_host()),
        None,
        crate::spawn_named,
    );
    assert_eq!(background_pass(&unopened, STORE_WAIT), Background::Retry);
    // A store still opening past the wait: run again later.
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let opening = Shared::new(
        Box::new(move || {
            let _ = rx.recv();
            Err(crate::data_folder_error(None))
        }),
        Some(phone_host()),
        None,
        crate::spawn_named,
    );
    assert_eq!(background_pass(&opening, Duration::ZERO), Background::Retry);
    drop(tx);
}

/// What each pass outcome tells the worker, and the numbers the JNI entry answers.
#[test]
fn sync_background_outcomes_map_to_the_workers_answers() {
    use earshot_runtime::sync::PassOutcome as P;
    assert_eq!(Background::of(P::Off), Background::Off);
    for done in [
        P::ThreadRunning,
        P::AlreadyPassing,
        P::TakenOver,
        P::Done(Ok(())),
    ] {
        assert_eq!(Background::of(done), Background::Done, "{done:?}");
    }
    for retry in [
        P::Done(Err(SyncProblem::Internal)),
        P::LimitReached,
        P::NotStarted,
    ] {
        assert_eq!(Background::of(retry), Background::Retry, "{retry:?}");
    }
    assert_eq!(
        [Background::Done, Background::Retry, Background::Off].map(Background::code),
        [0, 1, 2]
    );
    assert_eq!(BACKGROUND_LIMIT, Duration::from_secs(120));
}

/// While a meeting records or is cleaned up, a background run sends nothing (it would compete
/// with them); once the claim is gone, the next run sends. Control: the same run with no claim.
#[test]
fn sync_background_pass_skips_while_a_meeting_records_or_is_cleaned_up() {
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let cleaning = Arc::new(Cleaning::default());
    let made = earshot_views_testkit::call_meeting(&phone.svc, 205);
    let before = view(&phone.svc, &phone.sync).unwrap();
    assert!(before.waiting > 0);
    let claim = cleaning.claim(made.meeting, Phase::Recording).unwrap();
    assert!(cleaning.any());
    assert_eq!(
        phone.sync.pass_in_background(&phone.svc, &cleaning),
        Background::Done
    );
    claim.recording_ended();
    assert_eq!(
        phone.sync.pass_in_background(&phone.svc, &cleaning),
        Background::Done
    );
    assert!(!phone.sync.passing(), "no pass ran");
    let after = view(&phone.svc, &phone.sync).unwrap();
    assert_eq!(after.waiting, before.waiting, "nothing went out");
    assert_eq!(after.last_success_unix_ms, before.last_success_unix_ms);
    computer_pulls(&computer);
    assert!(!computer.lists(made.meeting));
    drop(claim);
    assert!(!cleaning.any());
    assert_eq!(
        phone.sync.pass_in_background(&phone.svc, &cleaning),
        Background::Done
    );
    assert_eq!(view(&phone.svc, &phone.sync).unwrap().waiting, 0);
    computer_pulls(&computer);
    assert!(computer.lists(made.meeting), "the next run sent it");
}

/// The screen left (its thread paused) while the process lives: a background run passes on its
/// own client.
#[test]
fn sync_background_pass_runs_while_the_screen_is_away() {
    let env = relay();
    let (computer, phone) = joined_through(&env, None);
    let life = run_screen(&phone);
    assert!(life.settled(SETTLE));
    wait_for("the screen's thread never ran", || phone.sync.running());
    life.set(Screen::Hidden);
    assert!(life.settled(SETTLE));
    assert!(!phone.sync.running());
    let made = earshot_views_testkit::call_meeting(&phone.svc, 206);
    assert_eq!(
        phone
            .sync
            .pass_in_background(&phone.svc, &Cleaning::default()),
        Background::Done
    );
    computer_pulls(&computer);
    assert!(computer.lists(made.meeting));
    phone.sync.close(CLOSE_WAIT);
}

/// The screen comes to the front while a background run is on the wire: its thread's start
/// tells the run to stop, the run ends as taken over (nothing to retry) and the thread syncs.
#[test]
fn sync_background_pass_is_taken_over_by_the_screen() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (computer, phone) = joined_through(&env, Some(&proxy.url()));
    let made = earshot_views_testkit::call_meeting(&phone.svc, 207);
    proxy.shut(true);
    let clock = earshot_proc::HandClock::default();
    let awake = clock.awake();
    let cleaning = Cleaning::default();
    let outcome = std::thread::scope(|s| {
        let pass = s.spawn(|| {
            phone
                .sync
                .pass_in_background_on(&phone.svc, &cleaning, &awake)
        });
        wait_for("the run never reached the relay", || proxy.waiting() > 0);
        let life = run_screen(&phone);
        assert!(life.settled(SETTLE));
        wait_for("the screen's thread never ran", || phone.sync.running());
        proxy.shut(false);
        join_within(pass)
    });
    assert_eq!(outcome, Background::Done);
    wait_for("the screen's thread never sent the meeting", || {
        computer_pulls(&computer);
        computer.lists(made.meeting)
    });
    phone.sync.close(CLOSE_WAIT);
}

/// T10.8g's bounded push after a meeting, with a background run on the wire: it waits for that
/// run to end within its own limit, then passes once more itself, instead of answering "already
/// passing" and sending nothing (the control: without the wait it answers that at once).
#[test]
fn sync_pass_after_cleanup_waits_for_a_background_run_and_passes_again() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (computer, phone) = joined_through(&env, Some(&proxy.url()));
    earshot_views_testkit::call_meeting(&phone.svc, 208);
    proxy.shut(true);
    let clock = earshot_proc::HandClock::default();
    let awake = clock.awake();
    let cleaning = Cleaning::default();
    let (background, after, mine) = std::thread::scope(|s| {
        let pass = s.spawn(|| {
            phone
                .sync
                .pass_in_background_on(&phone.svc, &cleaning, &awake)
        });
        wait_for("the run never reached the relay", || proxy.waiting() > 0);
        // The meeting whose cleanup just ended.
        let mine = earshot_views_testkit::call_meeting(&phone.svc, 209).meeting;
        let after = s.spawn(|| phone.sync.pass_after_cleanup_on(&phone.svc, &awake));
        wait_for(
            "the pass after the meeting neither waited nor returned",
            || phone.sync.waited_for_pass() == 1 || after.is_finished(),
        );
        proxy.shut(false);
        (join_within(pass), join_within(after), mine)
    });
    assert_eq!(background, Background::Done);
    assert_eq!(after, PassOutcome::Done(Ok(())), "it passed after waiting");
    assert_eq!(phone.sync.waited_for_pass(), 1);
    assert_eq!(view(&phone.svc, &phone.sync).unwrap().waiting, 0);
    computer_pulls(&computer);
    assert!(computer.lists(mine));
}

/// The wait is within the pass after a meeting's own limit: a run that never ends leaves it
/// answering "already passing" once its time awake is up, sending nothing itself.
#[test]
fn sync_pass_after_cleanup_waits_for_a_background_run_only_within_its_limit() {
    let env = relay();
    let proxy = earshot_views_testkit::gate_proxy::GateProxy::new(env.relay.addr());
    let (_computer, phone) = joined_through(&env, Some(&proxy.url()));
    earshot_views_testkit::call_meeting(&phone.svc, 210);
    proxy.shut(true);
    let clock = earshot_proc::HandClock::default();
    let awake = clock.awake();
    let cleaning = Cleaning::default();
    std::thread::scope(|s| {
        let pass = s.spawn(|| {
            phone
                .sync
                .pass_in_background_on(&phone.svc, &cleaning, &awake)
        });
        wait_for("the run never reached the relay", || proxy.waiting() > 0);
        let after = s.spawn(|| phone.sync.pass_after_cleanup_on(&phone.svc, &awake));
        wait_for("the pass after the meeting never waited", || {
            phone.sync.waited_for_pass() == 1
        });
        clock.sleep(AFTER_MEETING_LIMIT);
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !after.is_finished(),
            "time asleep counted against the limit"
        );
        clock.advance(AFTER_MEETING_LIMIT);
        assert_eq!(join_within(after), PassOutcome::AlreadyPassing);
        assert!(
            phone.sync.passing(),
            "the background run is still on its way"
        );
        proxy.shut(false);
        assert_eq!(join_within(pass), Background::Done);
    });
}

/// Where Tauri puts the app's data on Android: `Context.dataDir` itself, with no identifier
/// joined (Tauri 2.12's own source, at the pinned version), so the background run, given
/// `Context.dataDir`, opens the store the screen opens; likewise the cache folder.
#[test]
fn sync_shared_background_data_folder_is_tauris_app_data_dir() {
    let tauri = tauri_source();
    let rust = std::fs::read_to_string(tauri.join("src/path/android.rs")).unwrap();
    let body = |name: &str| -> String {
        let start = rust
            .find(&format!("pub fn {name}(&self) -> Result<PathBuf> {{"))
            .unwrap_or_else(|| panic!("Tauri has no {name}"));
        let rest = &rust[start..];
        let end = rest.find("\n  }").unwrap();
        rest[..end].split_whitespace().collect()
    };
    assert_eq!(
        body("app_data_dir"),
        "pubfnapp_data_dir(&self)->Result<PathBuf>{self.app_dir(AppDirectory::Data,||self.call_resolve(\"getDataDir\"))"
    );
    assert_eq!(
        body("app_cache_dir"),
        "pubfnapp_cache_dir(&self)->Result<PathBuf>{self.app_dir(AppDirectory::Cache,||self.call_resolve(\"getCacheDir\"))"
    );
    // `app_dir` uses its default unless the app's config overrides it; this app's does not.
    let conf =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json"))
            .unwrap();
    assert!(conf.contains("\"identifier\": \"io.github.pitslug.earshot\""));
    assert!(!conf.contains("appDirectoriesOverride"));
    let kotlin =
        std::fs::read_to_string(tauri.join("mobile/android/src/main/java/app/tauri/PathPlugin.kt"))
            .unwrap();
    let kotlin_body = |name: &str| -> String {
        let start = kotlin
            .find(&format!("fun {name}(invoke: Invoke) {{"))
            .unwrap_or_else(|| panic!("PathPlugin has no {name}"));
        let rest = &kotlin[start..];
        let end = rest.find("\n    }").unwrap();
        rest[..end].split_whitespace().collect()
    };
    assert_eq!(
        kotlin_body("getDataDir"),
        "fungetDataDir(invoke:Invoke){if(Build.VERSION.SDK_INT>=Build.VERSION_CODES.N){resolvePath(invoke,activity.dataDir.absolutePath)}else{resolvePath(invoke,activity.applicationInfo.dataDir)}"
    );
    assert_eq!(
        kotlin_body("getCacheDir"),
        "fungetCacheDir(invoke:Invoke){resolvePath(invoke,activity.cacheDir.absolutePath)"
    );
    // So the background run's folder is the one it is given.
    let given = Path::new("/data/user/0/io.github.pitslug.earshot");
    assert_eq!(app_data_dir_of(given), given);
}

/// The pinned Tauri's source in the cargo registry (`cargo fetch` puts it there).
fn tauri_source() -> PathBuf {
    let manifest =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let version = manifest
        .lines()
        .find_map(|l| l.strip_prefix("tauri = { version = \"="))
        .and_then(|l| l.split('"').next())
        .expect("tauri is pinned with =");
    let home = std::env::var_os("CARGO_HOME").map_or_else(
        || {
            let user = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .expect("a home folder");
            PathBuf::from(user).join(".cargo")
        },
        PathBuf::from,
    );
    let registry = home.join("registry").join("src");
    std::fs::read_dir(&registry)
        .unwrap_or_else(|_| {
            panic!(
                "no cargo registry at {}: run `cargo fetch`",
                registry.display()
            )
        })
        .filter_map(|e| e.ok().map(|e| e.path().join(format!("tauri-{version}"))))
        .find(|p| p.join("src/path/android.rs").is_file())
        .unwrap_or_else(|| {
            panic!(
                "tauri {version}'s source is not under {}: run `cargo fetch`",
                registry.display()
            )
        })
}

/// The shipped code of a file of this crate.
fn shipped_of(name: &str) -> String {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name))
            .unwrap();
    crate::source_scan::blank(&crate::shipped_scan::shipped(&text))
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// The shared state is made in one place and reached through the one cell by both entries: the
/// screen's setup and the background run. Controls: a second maker in `run()`, or a host or slot
/// made outside the shared state, is refused.
#[test]
fn sync_shared_state_is_made_only_through_the_one_cell() {
    fn holds(lib: &str, shared: &str) -> bool {
        let made = concat!("PhoneSync::", "on_phone()");
        lib.matches("phone_shared::SHARED.get_or_init(").count() == 1
            && lib.contains("phone_shared::production(root.clone(),cache.as_deref())")
            && !lib.contains(made)
            && !lib.contains("StoreSlot::default()")
            && !lib.contains("Cleaning::default()")
            && !lib.contains("start_opening(")
            && shared.matches("SHARED.get_or_init(").count() == 1
            && shared.matches(made).count() == 1
            && shared.matches("Shared::new(").count() == 1
            && shared.matches("StoreSlot::default()").count() == 1
            && shared.contains("crate::start_opening_with(&slot,open,spawn);")
    }
    let lib = shipped_of("lib.rs");
    let shared = shipped_of("phone_shared.rs");
    assert!(holds(&lib, &shared));
    // The screen adds its own parts only after taking the state.
    let take = lib.find("phone_shared::SHARED.get_or_init(").unwrap();
    let attach = lib.find("phone_shared::attach_screen(").unwrap();
    assert!(take < attach);
    // The background run's entry takes the same cell.
    assert!(
        shared.contains(
            "letshared=SHARED.get_or_init(||production(Ok(app_data_dir_of(data)),cache));"
        )
    );
    let second = lib.replacen(
        "letslot=",
        "let_=phone_shared::SHARED.get_or_init(||phone_shared::production(root.clone(),cache.as_deref()));letslot=",
        1,
    );
    assert!(!holds(&second, &shared));
    let own_host = lib.replacen(
        "letslot=",
        concat!("let_=PhoneSync::", "on_phone();letslot="),
        1,
    );
    assert!(!holds(&own_host, &shared));
    assert!(!holds(
        &lib.replacen("letslot=", "let_=StoreSlot::default();letslot=", 1),
        &shared
    ));
}

/// The background run's JNI entry installs the panic hook before anything else, as `run()` does
/// (a process WorkManager started never ran `run()`). Controls: a hook second, or none, refused.
#[test]
fn sync_background_entry_installs_the_panic_hook_first() {
    fn first_in_entry(text: &str) -> Option<String> {
        let code = crate::source_scan::blank(text);
        let name = concat!("BackgroundSync_", "nativePass");
        let at = code.find(name)?;
        let open = code[at..].find(") -> jint {")? + at + ") -> jint {".len();
        code[open..]
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
    }
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/background_jni.rs"),
    )
    .unwrap();
    let code = crate::source_scan::blank(&text);
    let first = "crate::crash::install_panic_hook();";
    assert_eq!(first_in_entry(&code).as_deref(), Some(first));
    let entry = |body: &str| {
        format!(
            "pub extern \"system\" {} {}(e: E) -> jint {{\n{body}\n}}\n",
            "fn",
            concat!("Java_a_", "BackgroundSync_", "nativePass")
        )
    };
    assert_eq!(
        first_in_entry(&entry(&format!("    // first\n    {first}"))).as_deref(),
        Some(first)
    );
    assert_ne!(
        first_in_entry(&entry(&format!("    let b = 1;\n    {first}"))).as_deref(),
        Some(first)
    );
    assert_ne!(
        first_in_entry(&entry("    let b = 1;")).as_deref(),
        Some(first)
    );
    // The entry answers the run's code, and a panic answers "run again later".
    let code: String = code.split_whitespace().collect();
    assert!(code.contains("ran.unwrap_or(Background::Retry).code()"));
    assert!(code.contains("crate::phone_shared::run_in_background("));
}
