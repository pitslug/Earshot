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
        let root = data.clone();
        Shared::new(
            Arc::new(move || {
                opens.fetch_add(1, Ordering::SeqCst);
                crate::opener(Ok(root.clone()), crate::RECOVER)
            }),
            Some(data),
            sync,
            notes,
            crate::spawn_named,
        )
    }
}

/// An open that always fails (the data folder error).
fn failing_open() -> crate::phone_shared::OpenWith {
    Arc::new(|| Box::new(|| Err(crate::data_folder_error(None))))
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
    attach_screen(
        screen,
        Some(&dir.0.join("data")),
        None,
        emit_into(&heard),
        crate::spawn_named,
    );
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
    attach_screen(
        screen,
        Some(&dir.0.join("data")),
        None,
        emit_into(&heard),
        crate::spawn_named,
    );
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
        failing_open(),
        None,
        Some(phone_host()),
        None,
        crate::spawn_named,
    );
    assert_eq!(background_pass(&unopened, STORE_WAIT), Background::Retry);
    // A store still opening past the wait: run again later.
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = Arc::new(Mutex::new(rx));
    let opening = Shared::new(
        Arc::new(move || {
            let rx = Arc::clone(&rx);
            Box::new(move || {
                let _ = rx.lock().unwrap().recv();
                Err(crate::data_folder_error(None))
            })
        }),
        None,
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
    // `app_dir` returns that default as it is (nothing joined) unless the app's config overrides
    // it, and with no override in the config it finds none; this app's config has none.
    let module = std::fs::read_to_string(tauri.join("src/path/mod.rs")).unwrap();
    let start = module
        .find("pub(crate) fn app_dir(")
        .expect("Tauri has no app_dir");
    let rest = &module[start..];
    let app_dir: String = rest[..rest.find("\n  }").unwrap()]
        .split_whitespace()
        .collect();
    assert_eq!(
        app_dir,
        "pub(crate)fnapp_dir(&self,dir:AppDirectory,default:implFnOnce()->Result<PathBuf>,)->Result<PathBuf>{matchself.app_directory_override(dir)?{Some(path)=>Ok(path),None=>default(),}"
    );
    let squeezed: String = module.split_whitespace().collect();
    assert!(squeezed.contains(
        "fnapp_directory_override(&self,dir:AppDirectory)->Result<Option<PathBuf>>{letSome(config)=&self.app_handle().config().app.app_directories_overrideelse{returnOk(None);};"
    ));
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

/// The version of `name` in the workspace's `Cargo.lock` (exactly one entry).
fn locked_version(name: &str) -> String {
    let lock =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Cargo.lock"))
            .unwrap();
    let header = format!("name = \"{name}\"\nversion = \"");
    let found: Vec<&str> = lock
        .match_indices(&header)
        .map(|(at, _)| {
            let rest = &lock[at + header.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect();
    assert_eq!(found.len(), 1, "one {name} in Cargo.lock: {found:?}");
    found[0].to_owned()
}

/// `name-version`'s source in the cargo registry, holding `probe` (`cargo fetch` puts it there).
fn registry_crate(name: &str, version: &str, probe: &str) -> PathBuf {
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
        .filter_map(|e| e.ok().map(|e| e.path().join(format!("{name}-{version}"))))
        .find(|p| p.join(probe).is_file())
        .unwrap_or_else(|| {
            panic!(
                "{name} {version}'s source is not under {}: run `cargo fetch`",
                registry.display()
            )
        })
}

/// `text` with all white space removed.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// T10.8vc review: on Android the process ends right after the screen's `exiting()`, so the
/// process's exit token (`Shared::stop`) is never renewed and no background run follows an exit
/// in the same process. Read from the pinned sources: an Activity's `onDestroy` sends the window
/// `Destroyed` only when it is not a configuration change (a rotation never reaches `exiting`);
/// tauri-runtime-wry turns the last window's `Destroyed` into `ExitRequested` and, unless
/// prevented (this app never prevents it), `ControlFlow::Exit`; tao's Android loop then sends
/// `LoopDestroyed` and returns, which tauri-runtime-wry turns into `RunEvent::Exit` (our
/// `exiting`), and tao's `run` ends the process with `std::process::exit`. Tauri's `App::run` is
/// that runtime's `run`. The versions are asserted from `Cargo.lock`, so an upgrade fails here
/// until these lines are read again.
#[test]
fn sync_shared_exit_ends_the_process_at_the_pinned_tao_and_tauri() {
    let (tao_v, wry_v) = (locked_version("tao"), locked_version("tauri-runtime-wry"));
    assert_eq!(tao_v, "0.37.2", "tao moved: re-read its Android exit path");
    assert_eq!(
        wry_v, "2.12.3",
        "tauri-runtime-wry moved: re-read its exit path"
    );
    let tao = registry_crate("tao", &tao_v, "src/platform_impl/android/mod.rs");
    let wry = registry_crate("tauri-runtime-wry", &wry_v, "src/lib.rs");
    // tao 0.37.2 src/platform_impl/android/ndk_glue.rs, `onDestroy` (about lines 726-741).
    let glue = squeezed(
        &std::fs::read_to_string(tao.join("src/platform_impl/android/ndk_glue.rs")).unwrap(),
    );
    assert!(glue.contains(
        "if!is_changing_configurations{wake(Event::WindowEvent{id:WindowId(super::WindowId(activity_id)),event:WindowEvent::Destroyed,});"
    ));
    assert_eq!(glue.matches("WindowEvent::Destroyed").count(), 1);
    // tao 0.37.2 src/platform_impl/android/mod.rs: `run` (about 199-205) and `run_return`'s exit.
    let android =
        squeezed(&std::fs::read_to_string(tao.join("src/platform_impl/android/mod.rs")).unwrap());
    assert!(android.contains(
        "{letexit_code=self.run_return(event_handler);::std::process::exit(exit_code);}"
    ));
    assert!(android.contains(
        "self.call_event_handler(event_handler,control_flow,event::Event::LoopDestroyed);returncode;"
    ));
    // tauri-runtime-wry 2.12.3 src/lib.rs: `run` (about 3091), `LoopDestroyed` (about 4131) and
    // the last window's `Destroyed` (about 4256-4268).
    let runtime = squeezed(&std::fs::read_to_string(wry.join("src/lib.rs")).unwrap());
    assert!(runtime.contains(
        "fnrun<F:FnMut(RunEvent<T>)+'static>(self,callback:F){letevent_handler=make_event_handler(self.context,callback);self.event_loop.run(event_handler)}"
    ));
    assert!(runtime.contains("Event::LoopDestroyed=>{callback(RunEvent::Exit);}"));
    assert_eq!(runtime.matches("callback(RunEvent::Exit)").count(), 1);
    assert!(runtime.contains(
        "callback(RunEvent::ExitRequested{code:None,tx});letrecv=rx.try_recv();letshould_prevent=matches!(recv,Ok(ExitRequestedEventAction::Prevent));if!should_prevent{*control_flow=ControlFlow::Exit;}"
    ));
    // Tauri's `App::run` (the pinned tauri, src/app.rs) runs that runtime.
    let app = squeezed(&std::fs::read_to_string(tauri_source().join("src/app.rs")).unwrap());
    assert!(
        app.contains(".runtime.take().unwrap().run(self.make_run_event_loop_callback(callback));")
    );
    // This app: `exiting` only on `RunEvent::Exit`, and it never prevents an exit.
    let lib = squeezed(include_str!("lib.rs"));
    assert!(lib.contains("tauri::RunEvent::Exit=>exiting(app),"));
    assert_eq!(lib.matches("exiting(app)").count(), 1);
    assert!(!lib.contains("prevent_exit"));
    assert!(!lib.contains("ExitRequested"));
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

/// Every shipped file of this crate (reached from `lib.rs` and `main.rs` through module
/// declarations that are not test-only, the print scan's reader), as (file name, shipped code
/// with comments and literals blanked and white space removed).
fn shipped_files() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (shipped, _tests) =
        crate::print_scan::declared_files(&[src.join("lib.rs"), src.join("main.rs")]);
    shipped
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            let code = crate::source_scan::blank(&crate::shipped_scan::shipped(&text))
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let name = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (name, code)
        })
        .collect()
}

/// What makes a store, a host, the claims or the state, each to be made only in
/// `phone_shared.rs` (the one cell's maker), and the cell taken by exactly the two entries.
const MADE_ONCE: &[&str] = &[
    concat!("PhoneSync::", "on_phone()"),
    "StoreSlot::default()",
    "Cleaning::default()",
    "Shared::new(",
];

/// Whether `files` make the shared state only through the one cell (module docs of
/// `phone_shared`): each of [`MADE_ONCE`] once, in `phone_shared.rs`; no host built another way;
/// the cell taken once by `run()` and once by the background run; no direct store open.
fn made_only_through_the_one_cell(files: &[(String, String)]) -> bool {
    let count = |word: &str| -> Vec<(&str, usize)> {
        files
            .iter()
            .map(|(n, c)| (n.as_str(), c.matches(word).count()))
            .filter(|(_, k)| *k > 0)
            .collect()
    };
    MADE_ONCE
        .iter()
        .all(|w| count(w) == [("phone_shared.rs", 1)])
        && count(concat!("PhoneSync::", "new(")).is_empty()
        && count(concat!("PhoneSync::", "with_timing(")).is_empty()
        && count("SHARED.get_or_init(") == [("lib.rs", 1), ("phone_shared.rs", 1)]
        && count("start_opening(").is_empty()
        && count("start_opening_with(") == [("lib.rs", 1), ("phone_shared.rs", 2)]
}

/// The shared state is made in one place and reached through the one cell by both entries: the
/// screen's setup and the background run, over every shipped file of the crate. Controls: a
/// second taker, a host, a slot or the claims made in any other shipped file, or a direct open,
/// is refused.
#[test]
fn sync_shared_state_is_made_only_through_the_one_cell() {
    let mut files = shipped_files();
    files.sort();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for expected in [
        "lib.rs",
        "main.rs",
        "phone_shared.rs",
        "phone_sync.rs",
        "background_jni.rs",
    ] {
        assert!(names.contains(&expected), "{names:?}");
    }
    assert!(!names.iter().any(|n| n.ends_with("_tests.rs")), "{names:?}");
    assert!(made_only_through_the_one_cell(&files));
    let lib = &files.iter().find(|(n, _)| n == "lib.rs").unwrap().1;
    // The screen adds its own parts only after taking the state.
    let take = lib.find("phone_shared::SHARED.get_or_init(").unwrap();
    let attach = lib.find("phone_shared::attach_screen(").unwrap();
    assert!(take < attach);
    // The background run's entry takes the same cell.
    let shared = &files
        .iter()
        .find(|(n, _)| n == "phone_shared.rs")
        .unwrap()
        .1;
    assert!(shared.contains(
        "letshared=SHARED.get_or_init(||production(Some(&app_data_dir_of(data)),cache));"
    ));
    // Controls, each planted in another shipped file.
    for planted in [
        "let_=phone_shared::SHARED.get_or_init(||phone_shared::production(None,None));",
        concat!("let_=PhoneSync::", "on_phone();"),
        concat!("let_=PhoneSync::", "new(v);"),
        "let_=StoreSlot::default();",
        "let_=Cleaning::default();",
        "let_=Shared::new(o,None,None,None,s);",
        "start_opening(&slot,root);",
    ] {
        let mut changed = files.clone();
        let other = changed
            .iter_mut()
            .find(|(n, _)| n == "phone_sync.rs")
            .unwrap();
        other.1.push_str(planted);
        assert!(!made_only_through_the_one_cell(&changed), "{planted}");
    }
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

// ---- the review's findings (T10.8va) ----

/// A vault over the real Keystore vault that can be made to fail to answer, as a Keystore not
/// ready (before `KeystoreSecrets.nativeInit`) or failing for a moment does.
struct FlakyVault {
    inner: KeystoreVault<MemoryKeystore>,
    failing: std::sync::atomic::AtomicBool,
}

impl FlakyVault {
    fn fails(&self) -> bool {
        self.failing.load(Ordering::SeqCst)
    }
}

impl SyncVault for FlakyVault {
    fn save(
        &self,
        key: &earshot_runtime::sync::VaultKey,
        token: &earshot_runtime::sync::DeviceToken,
    ) -> Result<(), earshot_runtime::sync::VaultError> {
        self.inner.save(key, token)
    }
    fn has(&self) -> Result<bool, earshot_runtime::sync::VaultError> {
        if self.fails() {
            return Err(earshot_runtime::sync::VaultError::Store);
        }
        self.inner.has()
    }
    fn remove(&self) -> Result<(), earshot_runtime::sync::VaultError> {
        self.inner.remove()
    }
    fn load(
        &self,
    ) -> Result<Option<earshot_runtime::sync::SyncSecrets>, earshot_runtime::sync::VaultError> {
        if self.fails() {
            return Err(earshot_runtime::sync::VaultError::Store);
        }
        self.inner.load()
    }
}

/// A paired phone whose Keystore fails to answer runs again later; it is never told to stop
/// asking (the host reads that as off). Off stands only on a positive reading: sync off, or the
/// vault read and empty. Control: the same phone with its Keystore answering passes.
#[test]
fn sync_background_pass_with_a_failing_vault_runs_again_and_is_never_off() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-flaky");
    let svc = open_services(&dir.0.join("data")).unwrap();
    let vault = Arc::new(FlakyVault {
        inner: KeystoreVault::new(Secrets::new(MemoryKeystore::default())),
        failing: std::sync::atomic::AtomicBool::new(false),
    });
    let sync = PhoneSync::with_timing(Arc::clone(&vault) as Arc<dyn SyncVault>, quick());
    let cleaning = Cleaning::default();
    // Not paired with sync left off: off whatever the vault does.
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Off);
    vault.failing.store(true, Ordering::SeqCst);
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Off);
    vault.failing.store(false, Ordering::SeqCst);
    // Sync on, not paired, the vault read and empty: off.
    earshot_runtime::sync::set_sync_on(&svc, true).unwrap();
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Off);
    // Sync on, the vault failing: not known, so run again.
    vault.failing.store(true, Ordering::SeqCst);
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Retry);
    vault.failing.store(false, Ordering::SeqCst);
    join(&svc, &sync, &url, computer.code()).unwrap();
    let made = earshot_views_testkit::call_meeting(&svc, 211);
    vault.failing.store(true, Ordering::SeqCst);
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Retry);
    // Sync off is read from the store: off whatever the vault does.
    earshot_runtime::sync::set_sync_on(&svc, false).unwrap();
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Off);
    earshot_runtime::sync::set_sync_on(&svc, true).unwrap();
    // The control: the Keystore answers again and the run passes.
    vault.failing.store(false, Ordering::SeqCst);
    assert_eq!(sync.pass_in_background(&svc, &cleaning), Background::Done);
    computer_pulls(&computer);
    assert!(computer.lists(made.meeting));
}

/// An open that failed in a process a background run started is tried again by the next entry:
/// the screen's attach, or the next background run; one state either way. Control: with nothing
/// to try it again, the slot stays on its failure.
#[test]
fn sync_shared_state_tries_a_failed_open_again_at_the_next_entry() {
    let dir = TempDir::new("shared-reopen");
    // The data folder is a file at first: the open fails.
    let data = dir.0.join("data");
    std::fs::write(&data, "not a folder").unwrap();
    let (opens, makes) = (Arc::default(), Arc::default());
    let cell = SharedCell::new();
    let background = cell.get_or_init(maker(
        data.clone(),
        Some(phone_host()),
        None,
        &opens,
        &makes,
    ));
    assert_eq!(background_pass(background, STORE_WAIT), Background::Retry);
    assert!(background.slot.services(STORE_WAIT).is_err());
    // The control: nothing tried again, the failure stays.
    std::fs::remove_file(&data).unwrap();
    assert!(background.slot.services(STORE_WAIT).is_err());
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    // The screen, later in the same process, tries it again.
    let screen = cell.get_or_init(never);
    assert!(same(background, screen));
    let heard: Heard = Arc::default();
    attach_screen(
        screen,
        Some(&data),
        None,
        emit_into(&heard),
        crate::spawn_named,
    );
    assert!(
        screen.slot.services(STORE_WAIT).is_ok(),
        "the screen opened it"
    );
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    // An open that worked is never started again.
    assert!(!screen.reopen_if_failed());
    assert_eq!(background_pass(screen, STORE_WAIT), Background::Off);
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert_eq!(makes.load(Ordering::SeqCst), 1);
    screen.sync.as_ref().unwrap().close(CLOSE_WAIT);
    // And the next background run tries a failed one again too.
    let other = TempDir::new("shared-reopen-run");
    let data = other.0.join("data");
    std::fs::write(&data, "not a folder").unwrap();
    let again = maker(data.clone(), Some(phone_host()), None, &opens, &makes)();
    assert_eq!(background_pass(&again, STORE_WAIT), Background::Retry);
    std::fs::remove_file(&data).unwrap();
    assert_eq!(background_pass(&again, STORE_WAIT), Background::Off);
    assert!(again.slot.services(STORE_WAIT).is_ok());
}

/// A background run given no cache folder leaves the shared notes unknown; the screen names
/// them from its own cache folder. A folder already known is kept, and a screen whose data
/// folder differs is told apart (it is reported).
#[test]
fn sync_shared_state_names_the_shared_notes_a_background_run_did_not_know() {
    let dir = TempDir::new("shared-notes");
    let data = dir.0.join("data");
    let cache = dir.0.join("cache");
    let (opens, makes) = (Arc::default(), Arc::default());
    let shared = maker(data.clone(), Some(phone_host()), None, &opens, &makes)();
    assert_eq!(shared.shared_notes(), None);
    let heard: Heard = Arc::default();
    attach_screen(
        &shared,
        Some(&data),
        Some(&cache),
        emit_into(&heard),
        crate::spawn_named,
    );
    let notes = cache.join(crate::vault_folder::SHARED_NOTES_DIR);
    assert_eq!(shared.shared_notes(), Some(notes.clone()));
    shared.fill_shared_notes(dir.0.join("elsewhere"));
    assert_eq!(shared.shared_notes(), Some(notes), "a known folder is kept");
    assert!(!shared.data_differs(Some(&data)));
    assert!(!shared.data_differs(None));
    assert!(shared.data_differs(Some(&dir.0.join("another"))));
    shared.sync.as_ref().unwrap().close(CLOSE_WAIT);
}

/// The end to end of the above: with no folder known a pulled deletion sweeps nothing; once a
/// screen names it, the next pulled deletion sweeps it.
#[test]
fn sync_shared_state_sweeps_the_notes_the_screen_named() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-sweep");
    let notes = dir
        .0
        .join("cache")
        .join(crate::vault_folder::SHARED_NOTES_DIR);
    std::fs::create_dir_all(notes.join("a")).unwrap();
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
    let first = earshot_views_testkit::call_meeting(&computer.svc, 212);
    let second = earshot_views_testkit::call_meeting(&computer.svc, 213);
    computer_pulls(&computer);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    // The control: a deletion pulled with no folder known sweeps nothing.
    computer.svc.delete_meeting(first.meeting).unwrap();
    computer_pulls(&computer);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 1);
    // The screen names the folder; the next pulled deletion sweeps it.
    shared.fill_shared_notes(notes.clone());
    computer.svc.delete_meeting(second.meeting).unwrap();
    computer_pulls(&computer);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    wait_for("the pulled deletion never swept the shared notes", || {
        std::fs::read_dir(&notes).unwrap().count() == 0
    });
}

/// A meeting counts from before it starts (its microphone may be live, its id not yet known)
/// until its Recording claim is held, so a background run never slips in between; a failed start
/// releases it. Control: with no guard and no claim, nothing holds.
#[test]
fn sync_cleaning_counts_a_meeting_from_before_its_start() {
    let cleaning = Arc::new(Cleaning::default());
    assert!(!cleaning.any());
    let starting = cleaning.starting();
    assert!(cleaning.any(), "a meeting starting holds");
    let id = earshot_core::identity::EntityId::from_bytes([7; 16]);
    let claim = cleaning.claim(id, Phase::Recording).unwrap();
    drop(starting);
    assert!(cleaning.any(), "its claim holds from there");
    drop(claim);
    assert!(!cleaning.any());
    // A failed start: the guard dropped with no claim.
    drop(cleaning.starting());
    assert!(!cleaning.any());
    // The phone's meeting start takes the guard before the meeting starts and drops it only
    // once the claim is held.
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/phone_meeting.rs"))
            .unwrap();
    let code: String = crate::source_scan::blank(&crate::shipped_scan::shipped(&text))
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let guard = code.find("letstarting=self.cleaning.starting();");
    let start = code.find("letsession=start_meeting(");
    let claim = code.find("letclaim=self.cleaning.claim(session.meeting(),Phase::Recording);");
    let release = code.find("drop(starting);");
    assert!(
        matches!(
            (guard, start, claim, release),
            (Some(g), Some(s), Some(c), Some(r)) if g < s && s < c && c < r
        ),
        "{guard:?} {start:?} {claim:?} {release:?}"
    );
    assert_eq!(code.matches(".starting()").count(), 1);
}

// ---- the re-review's gap: the screen's threads outlive a failed open (T10.8va) ----

/// The screen-side threads whose bodies have returned, by name (only
/// [`sync_screen_threads_outlive_a_failed_open`] spawns through [`spawn_recorded`]).
static FINISHED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// A named thread whose body's return is recorded in [`FINISHED`].
fn spawn_recorded(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            body();
            FINISHED.lock().unwrap().push(name);
        })
        .map(drop)
}

/// The screen's own open fails (and its reopen at attach fails too); a background run later in
/// the process opens the store. The screen's lifecycle, the start-up damage scan and the recovery
/// of summary asks, which waited on the failed open instead of ending, then each run once:
/// foreground sync starts and sends, the scan and the ask recovery finish. The control (the
/// threads ending on a failed open, as before) never waits on it and ends before the reopen.
#[test]
fn sync_screen_threads_outlive_a_failed_open() {
    let env = relay();
    let url = env.relay.url();
    let computer = Computer::set_up(&url);
    let dir = TempDir::new("shared-outlive");
    let data = dir.0.join("data");
    let sync = phone_host();
    let made = {
        let svc = open_services(&data).unwrap();
        join(&svc, &sync, &url, computer.code()).unwrap();
        earshot_views_testkit::call_meeting(&svc, 214).meeting
    };
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let opens = Arc::new(AtomicUsize::new(0));
    let open: crate::phone_shared::OpenWith = {
        let failing = Arc::clone(&failing);
        let opens = Arc::clone(&opens);
        let data = data.clone();
        Arc::new(move || {
            opens.fetch_add(1, Ordering::SeqCst);
            if failing.load(Ordering::SeqCst) {
                Box::new(|| Err(crate::data_folder_error(None)))
            } else {
                crate::opener(Ok(data.clone()), crate::RECOVER)
            }
        })
    };
    let shared = Shared::new(
        open,
        Some(data.clone()),
        Some(Arc::clone(&sync)),
        None,
        crate::spawn_named,
    );
    // The open failed before the screen attaches; the screen's own reopen fails too.
    assert!(shared.slot.services(STORE_WAIT).is_err());
    let heard: Heard = Arc::default();
    attach_screen(
        &shared,
        Some(&data),
        None,
        emit_into(&heard),
        spawn_recorded,
    );
    assert!(shared.slot.services(STORE_WAIT).is_err());
    assert_eq!(opens.load(Ordering::SeqCst), 2, "the screen tried again");
    // Each of the screen's threads waits on the failed open rather than ending.
    let threads = [
        LIFECYCLE_THREAD,
        "earshot-damage-start",
        crate::ASK_RECOVERY_THREAD,
    ];
    let waited = shared
        .slot
        .wait_for_failure_waiters(&threads, Duration::from_secs(30));
    let finished_early = FINISHED.lock().unwrap().clone();
    assert!(waited, "ended instead of waiting: {finished_early:?}");
    assert!(finished_early.is_empty(), "{finished_early:?}");
    assert!(!sync.running());
    // A background run later in the process opens it.
    failing.store(false, Ordering::SeqCst);
    assert_eq!(background_pass(&shared, STORE_WAIT), Background::Done);
    assert_eq!(opens.load(Ordering::SeqCst), 3);
    wait_for("foreground sync never started", || sync.running());
    wait_for("the scan or the ask recovery never ran", || {
        FINISHED.lock().unwrap().len() >= 2
    });
    let mut finished = FINISHED.lock().unwrap().clone();
    finished.sort_unstable();
    assert_eq!(
        finished,
        ["earshot-damage-start", crate::ASK_RECOVERY_THREAD],
        "each once"
    );
    assert!(shared.slot.damage.made().is_some(), "the start-up scan ran");
    wait_for("foreground sync never sent the meeting", || {
        computer_pulls(&computer);
        computer.lists(made)
    });
    sync.close(CLOSE_WAIT);
}
