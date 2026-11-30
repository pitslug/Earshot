//! The phone opens a network connection only to download a model (T10.4g), to the sync relay it
//! paired with (T10.8d; PLAN D26) and, since T10.10a, to the one online summary service the user
//! set up (an OpenAI-compatible server or the Anthropic API, D19): the release APK holds INTERNET
//! for those three alone.
//!
//! What these tests prove, and what they do not:
//! - every HTTP request of a shipped crate goes through `earshot-net` (xtask's `net` ci step:
//!   Tauri's own HTTP client only beneath `tauri`, compiled out by `custom-protocol`, D26);
//! - the phone's Rust source (this crate and its Android adapter crates) names no network
//!   client, no address lookup and none of the runtime entry points known to connect (the
//!   summary writers' setup, sync setup, join and threads, updates), except exactly three network
//!   users ([`network_requests_go_only_through_the_models_download_and_the_sync_relay`] and
//!   [`the_online_summary_service_is_built_in_one_file`]): the
//!   model download, the manifest's downloader in `android_models.rs` (the manifest's hosts on
//!   hop 0, its redirect hosts after), and pairing in `phone_sync.rs` (the runtime's sync host:
//!   its join, device list and removal, whose one client's allowlist is exactly the paired
//!   relay origin by the desktop's address rule: `https://`, or `http://` to a loopback address
//!   only). Since T10.8e it runs the relay's sync thread while the screen is in front: of the
//!   host's thread calls it makes exactly the screen lifecycle's start, gone and pause (on the
//!   lifecycle's own thread) and the kind switches' tick, each once, and no other file of the
//!   phone makes any. The pairing
//!   tests (`phone_sync_tests.rs`, compiled only for tests) may also name the computer's side
//!   of pairing, setting up the first device and offering a code, which the phone never does. It
//!   is a scan of names: a runtime function that connects inside and is not on the list would
//!   pass it, except that every public method of the sync host and every public function of the
//!   runtime's sync module must be on a list (a call the phone makes, one it never makes, a
//!   forbidden word, or one that opens no connection with its reason;
//!   [`network_scan_classifies_every_sync_host_method_and_sync_function`], T10.8 closing review). A phone meeting's final pass (T10.4) runs no summary writer: its
//!   cleanup's work is built only by `in_person_meeting::production_work_asking` (the runtime
//!   keeps `CleanupWork`'s fields to itself, so the phone cannot hand it a writer; its final pass
//!   runs with no summary, pinned by the runtime's `in_person_cleanup_work_runs_no_summary_writer`),
//!   and the runtime entry points the phone's meetings call are a reviewed list
//!   ([`phone_meetings_call_only_the_reviewed_runtime_entry_points`]). Since T10.9a that work
//!   then runs the stored order's summary step through the phone's writers, a sealed
//!   `offload::AskWriters` (since T10.10a `offload::ComputersAndOnline`: its computer steps
//!   through `offload::ComputersOnly`, which builds no writer, and the one online service, the
//!   third user below): each lookup builds its own sync client,
//!   whose allowlist is the paired relay only (the runtime's sync client, the same relay as
//!   pairing), and its one request, redirect hops included, ends within `PEER_LOOKUP_LIMIT`. An
//!   ask the cleanup did not reach is asked the same way at the next start (`lib.rs`'s
//!   `start_ask_recovery`, `offload::ask_pending`). The
//!   phone's offload host is set once, in `phone_sync.rs`
//!   ([`phone_offload_names_only_reviewed_entry_points`]). The third user (T10.10a): those same
//!   asks run with `offload::ComputersAndOnline`, built only in [`ONLINE_WRITERS_FILE`], whose
//!   endpoint step builds the one summary service the runtime's path may (its pins and scan are
//!   the runtime's, `offload_online.rs`): one client whose allowlist is exactly the endpoint's
//!   address by the desktop's address rule, only while it is the online service picked, never for
//!   a meeting kept on the phone, the Anthropic key sent only to the address it was saved for. The
//!   endpoint's tests (`phone_online_tests.rs`, compiled only for tests) may name the summary
//!   endpoint's mock crate, a dev edge only;
//! - in the background (T10.8vb) the WorkManager worker `BackgroundSync.kt` reaches the network
//!   only through its one native call, `background_jni.rs`'s pass (`PhoneSync::pass_in_background`,
//!   the same host's bounded pass), whose own destination is the paired relay; since T10.8vc the
//!   pass also runs summary offload's step, which hands a run back to the phone's offload host,
//!   so a continuation may then reach the users above that the phone's writers reach (the paired
//!   relay, and the one online service): no new destination. WorkManager itself schedules the
//!   work and opens no connection;
//! - the app's Kotlin and Java, in every source set, names no connection API of its own
//!   ([`kotlin_opens_no_connection`]); Tauri's generated web view classes (regenerated by each
//!   build, not in git) are scanned for every name but their own `loadUrl`, which only follows
//!   navigations the guard below allows, and their `loadDataWithBaseURL`, allowed only with no
//!   base address;
//! - the web view never leaves the app's own pages (`navigation::navigation_allowed`, registered
//!   in `run()`), and the page's content security policy is pinned whole
//!   ([`web_page_reaches_only_the_ipc`]).

use std::path::{Path, PathBuf};

/// `.rs` files under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The phone's Rust: this crate and the Android adapter crates it links.
pub(crate) fn phone_rust() -> Vec<(PathBuf, String)> {
    let root = crate_dir().join("../../..");
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    for adapter in [
        "earshot-capture-android",
        "earshot-device-android",
        "earshot-vault-android",
        "earshot-keystore-android",
    ] {
        rust_files(&root.join("crates").join(adapter).join("src"), &mut files);
    }
    files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect()
}

/// Names that build a network client or call a service that connects. Written split so this
/// file does not hold them whole.
fn forbidden() -> Vec<String> {
    [
        ("Net", "Client"),
        ("Net", "Config"),
        ("Allow", "list"),
        ("earshot_", "net"),
        ("req", "west"),
        ("ure", "q::"),
        ("hyp", "er::"),
        ("Tcp", "Stream"),
        ("Udp", "Socket"),
        ("Tcp", "Listener"),
        ("Downloader::", "new"),
        ("Summary", "Service"),
        ("Sync", "Client"),
        ("Upd", "ater"),
        ("download::", "download("),
        ("host::", "download_model"),
        ("host::", "download_cuda_part"),
        // Wrappers that connect inside: summary writers, sync, updates, address lookups.
        ("summary_", "from_settings"),
        ("own_model_", "endpoint"),
        ("set_up_first_", "device"),
        ("offer_pairing_", "code"),
        ("join_with_", "code"),
        ("join_unless_", "set_up"),
        ("remove_other_", "device"),
        ("remove_this_", "device"),
        ("Sync", "Thread"),
        ("Sync", "Host"),
        ("sync::", "thread"),
        ("update", "::"),
        ("ToSocket", "Addrs"),
        ("to_socket", "_addrs"),
        ("lookup_", "host"),
        // Summary writers and the work after a meeting: a phone meeting (T10.4) brings any of
        // these in only through a reviewed change.
        ("Llm", "Client"),
        ("earshot_", "llm"),
        ("run_", "summary"),
        ("after_", "meeting"),
        ("Settings", "Writers"),
        ("Off", "load"),
        // T10.8 closing review: the host's own first-device setup and the free device list, both
        // of which connect. (The offload module and the host's offload seam are reviewed lists
        // of their own: `REVIEWED_OFFLOAD` and `SET_OFFLOAD_HOST`.)
        ("set_up_unless_", "set_up"),
        ("vault_", "devices("),
    ]
    .iter()
    .map(|(a, b)| format!("{a}{b}"))
    .collect()
}

/// The sync entry points the phone's pairing calls (T10.8d), named only in `phone_sync.rs`.
fn sync_words() -> Vec<String> {
    [
        ("Sync", "Host"),
        ("join_unless_", "set_up"),
        ("remove_this_", "device"),
    ]
    .iter()
    .map(|(a, b)| format!("{a}{b}"))
    .collect()
}

/// The host's thread calls the phone makes (T10.8e), each exactly once in `phone_sync.rs`'s
/// code: the screen lifecycle's start when the screen is in front, its gone and pause when the
/// screen leaves (never stop_soon, sync turned off, which hands back what this phone asked),
/// and the kind switches' tick. Since T10.8g also the one bounded pass after a meeting's cleanup
/// (the owner, 2026-11-30): the paired relay only, through the same host and client, on the
/// cleanup's thread (not a screen step), stopped at `AFTER_MEETING_LIMIT`. Since T10.8va the
/// same one call also served the background run; since T10.8vc the background run
/// (`PhoneSync::pass_in_background`, stopped at `BACKGROUND_LIMIT`) makes its own one call, the
/// same bounded pass with summary offload's step after its tick (`PhoneSync::pass_offloading`):
/// the paired relay only, its step's work handed to the offload host [`SET_OFFLOAD_HOST`] set,
/// whose writers are the sealed `offload::AskWriters` ([`REVIEWED_OFFLOAD`]).
const HOST_THREAD_CALLS: &[&str] = &[
    concat!(".start_", "if_on("),
    concat!(".say_gone_", "within("),
    concat!(".pau", "se("),
    concat!(".nud", "ge("),
    concat!(".pass_", "within("),
    concat!(".pass_offloading_", "within("),
];

/// The host's calls that start, wake or stop its sync thread (and its start-up steps) that the
/// phone never makes.
const HOST_THREAD_CALLS_NEVER: &[&str] = &[
    concat!(".stop_", "soon("),
    concat!(".start_", "up("),
    concat!(".sync_", "now("),
    concat!(".tick_", "now("),
    concat!(".stop_thread_", "and_wait("),
    concat!(".say_", "gone("),
    concat!(".bac", "k("),
    concat!(".repair_", "removals("),
    concat!(".copy_ignores_", "without_vault("),
];

/// The pairing calls the phone makes (T10.8d), each exactly once in `phone_sync.rs`'s code: its
/// join, its device list and its removal (since the T10.8 lane review the removal that never
/// starts the thread again: the screen lifecycle owns every start).
const PAIRING_CALLS: &[&str] = &[
    concat!(".join_unless_", "set_up("),
    concat!(".remove_this_", "device_no_restart("),
    concat!(".list_", "devices("),
];

/// The host's other calls the phone never makes: the removal that starts the thread again itself
/// (the desktop's), and setting up the first device (the computer's side, which connects).
const HOST_CALLS_NEVER: &[&str] = &[
    concat!(".remove_this_", "device("),
    concat!(".set_up_unless_", "set_up("),
];

/// The host's offload seam (T10.9): who does summary offload's work. Called exactly once, in
/// [`SET_OFFLOAD_HOST_FILE`] (T10.9a: the phone's host that writes nothing, set before the first
/// start).
const SET_OFFLOAD_HOST: &str = concat!(".set_offload_", "host(");

/// The one file allowed to call [`SET_OFFLOAD_HOST`], exactly once (T10.9a).
const SET_OFFLOAD_HOST_FILE: Option<&str> = Some("phone_sync.rs");

/// The one file that builds the phone's writers with the online service (T10.10a), exactly once.
const ONLINE_WRITERS_FILE: &str = "phone_summaries.rs";

/// How the phone's writers with the online service are built.
const ONLINE_WRITERS_BUILD: &str = concat!("ComputersAndOnline", "::new(");

/// The test file of the third network user, which alone may name the endpoint mock's crate.
const ONLINE_TESTS_FILE: &str = "phone_online_tests.rs";

/// The endpoint mock's crate: one of the two names holding a forbidden word that the online
/// tests use.
const ENDPOINT_MOCK: &str = concat!("earshot_", "llm", "_replay");

/// The other: one listener standing where the relay was, which accepts and never answers, so the
/// push before the online step can be shown to stop with the app (T10.10a review). Once only.
const BLACK_HOLE: &str = concat!("std::net::Tcp", "Listener::bind(");

/// What the phone may name from the runtime's offload module, each with why (T10.9a, reviewed);
/// the views' offload copy (`earshot_views::offload`) is not this module. Only
/// `ComputersAndOnline` builds a summary writer, the one online service's (T10.10a, the third
/// network user, built only in [`ONLINE_WRITERS_FILE`]); `ComputersOnly` builds none
/// (`offload_asking_builds_no_writer` and the scan of the asking path's files, in the runtime).
const REVIEWED_OFFLOAD: &[(&str, &str)] = &[
    (
        "AskingHost",
        "the phone's offload host: continues a handed-back run with the phone's writers \
         (`ComputersAndOnline`, so a computer's hand-back may move on to the online service), \
         each continuation cancelled by the app's exit; declines every request asked of the \
         phone",
    ),
    (
        "ComputersOnly",
        "the order's computer steps, building nothing: each peer lookup bounded (redirect hops \
         included), on a sync client of its own whose allowlist is the paired relay only; the \
         phone hands it to `ComputersAndOnline`",
    ),
    (
        "ComputersAndOnline",
        "T10.10a: the phone's writers, built only in `phone_summaries.rs` \
         (`ONLINE_WRITERS_FILE`): computer steps through `ComputersOnly`; the endpoint step \
         builds one summary service whose allowlist is exactly the endpoint's address, only \
         while it is the online service picked and never for a kept meeting, every request \
         within `ONLINE_SUMMARY_LIMIT` in all, after the phone's bounded push of the meeting's \
         rows; Claude Code and Codex refused as not installed; the local model never built",
    ),
    (
        "ASKING_CLAIM_WITHIN_MS",
        "T10.9c: how long the phone's request of a computer step that is not the last stays \
         open for a claim (10 minutes), a constant read by the phone's tests; sends nothing",
    ),
    (
        "ASKING_LAST_STEP_OPEN_MS",
        "T10.9c: how long the phone's request of its run's last step stays open for a claim \
         (7 days), a constant read by the phone's tests; sends nothing",
    ),
    (
        "ask_computers",
        "the cleanup's summary step (its caller is `in_person_meeting::production_work_asking`), \
         named by the phone's tests only: the order's computer steps and online service through \
         `ComputersAndOnline`",
    ),
    (
        "ask_pending",
        "start-up recovery of asks a cleanup did not reach: the same steps through \
         `ComputersAndOnline`, on a thread of its own once the store has opened, stopped by the \
         app's exit",
    ),
    (
        "resume_continuations",
        "start-up recovery of a continuation whose thread died: the run's own steps through \
         `ComputersAndOnline`, on the same thread as `ask_pending`",
    ),
    (
        "mark_ask_pending",
        "named by the phone's tests only: a pending ask for start-up recovery to find",
    ),
    (
        "ask_is_pending",
        "named by the phone's tests only: reads whether a pending ask is still stored",
    ),
    ("Spawn", "how the host starts a thread, a type"),
    ("WriterKind", "a presence word, kept with a device's name"),
];

/// The host's public methods that open no connection and start, wake or stop no thread, each
/// with why the phone may call it.
const HOST_LOCAL: &[(&str, &str)] = &[
    ("new", "builds the host: nothing runs until a start"),
    (
        "with_timing",
        "builds the host with other timings: nothing runs",
    ),
    (
        "set_damage_listener",
        "who hears a tick's damage counts, in process",
    ),
    (
        "set_change_listener",
        "who hears a tick's changes, in process",
    ),
    (
        "set_presence_listener",
        "who hears the presence a tick read, in process",
    ),
    ("vault", "the vault the host holds, on the device"),
    ("passing", "reads whether a bounded pass is on its way"),
    ("running", "reads whether the thread runs"),
];

/// The sync module's public functions that open no connection, each with why the phone may
/// call it. Every other public function of the module is a forbidden word ([`forbidden`]).
const SYNC_LOCAL: &[(&str, &str)] = &[
    ("push_guard", "a store guard, on the device"),
    ("check_address", "the address rule, on text"),
    ("sync_settings", "reads the store"),
    ("set_device_name", "writes the store"),
    ("set_offer_summaries", "writes the store"),
    ("set_sync_on", "writes the store"),
    ("set_sync_voiceprints", "writes the store"),
    ("set_sync_dictionary", "writes the store"),
    ("pull_cursor", "reads the store"),
    ("sync_overview", "reads the store and the vault"),
    ("sync_status", "reads the store"),
    ("tick_seen", "a value, in process"),
    ("clean_name", "a rule on text"),
    ("computer_name", "reads this computer's name"),
    ("own_name", "a rule on text"),
    ("removal_repair", "writes the store"),
    ("encode_step", "bytes, in process"),
    ("repair_step", "reads the store"),
    ("repair_progress", "reads the store"),
    ("repair_percent", "arithmetic"),
    ("start_repair", "writes the store"),
    ("backoff", "arithmetic"),
    ("online", "arithmetic on a presence's age"),
];

/// The public types of the runtime's sync module (other than the host) with public methods that
/// open no connection, each with why. The two that can connect, the client and the thread, are
/// forbidden words ([`forbidden`]) wherever the phone names them, so their methods need no list;
/// `network_scan_classifies_every_sync_host_method_and_sync_function` checks every such type is
/// one or the other. Crate-private types (the relay client, the cursor) cannot be named by the
/// phone.
const SYNC_LOCAL_TYPES: &[(&str, &str)] = &[
    ("TickReport", "counts a tick reported"),
    ("SyncChanges", "ids a tick changed"),
    ("Peer", "a device's presence as read"),
    ("SyncProblem", "a problem's word and kind"),
    ("DeviceToken", "the token's bytes, on the device"),
    ("AddressRefused", "an address refusal's copy"),
    ("SyncSettings", "settings as read"),
    ("ModelPlace", "a presence word"),
    ("Beats", "presence bookkeeping, in process"),
    ("RemovalRepaired", "the repair's counts"),
    ("PairingOffer", "a code already offered"),
    ("Superseder", "a signal between threads, in process"),
];

/// The connecting types of the sync module, each a forbidden word.
const SYNC_CONNECTING_TYPES: &[&str] = &[concat!("Sync", "Client"), concat!("Sync", "Thread")];

/// The public types declared in `text` (`pub struct`, `pub enum` or `pub trait` at the start of a
/// line) whose own impl blocks in `text` hold public methods.
fn public_types_with_methods(text: &str) -> Vec<String> {
    let code = code_of(text);
    let ident_end = |s: &str| {
        s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(s.len())
    };
    let mut declared = Vec::new();
    for line in code.lines() {
        for kind in ["pub struct ", "pub enum ", "pub trait "] {
            if let Some(rest) = line.strip_prefix(kind) {
                declared.push(rest[..ident_end(rest)].to_owned());
            }
        }
    }
    let mut out = Vec::new();
    for item in crate::shipped_scan::items(&code, "\nimpl") {
        let header = item.lines().nth(1).unwrap_or_default();
        if header.contains(" for ") {
            continue;
        }
        let mut rest = header.trim_start_matches("impl").trim_start();
        if rest.starts_with('<') {
            rest = rest[rest.find('>').map_or(0, |i| i + 1)..].trim_start();
        }
        let name = rest[..ident_end(rest)].to_owned();
        if declared.contains(&name) && !public_fns(item, "    ").is_empty() && !out.contains(&name)
        {
            out.push(name);
        }
    }
    out
}

/// The names of the public functions in the shipped code of `text` written at the start of a
/// line after exactly `indent` (`pub fn <name>`, also `pub const fn`, `pub async fn` and
/// `pub unsafe fn` in any order), in order: `""` for a module's own functions, four spaces for
/// the methods of its impl blocks. A `pub(crate)` or narrower function cannot be called by the
/// phone and is not read.
fn public_fns(text: &str, indent: &str) -> Vec<String> {
    let code = format!("\n{}", code_of(text));
    let start = format!("\n{indent}{}", concat!("pub", " "));
    code.match_indices(&start)
        .filter_map(|(at, _)| {
            let mut rest = &code[at + start.len()..];
            loop {
                let next = ["const ", "async ", "unsafe "]
                    .iter()
                    .find_map(|q| rest.strip_prefix(q));
                match next {
                    Some(r) => rest = r.trim_start(),
                    None => break,
                }
            }
            let rest = rest.strip_prefix("fn ")?;
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            Some(rest[..end].to_owned())
        })
        .collect()
}

/// Whether a call written `.<name>(` in `calls` is to `name`.
fn calls_name(calls: &[&str], name: &str) -> bool {
    calls
        .iter()
        .any(|c| c.trim_start_matches('.').trim_end_matches('(') == name)
}

/// Whether `name` is one of the forbidden words (a whole name, or one written with its `(`).
fn forbidden_name(name: &str) -> bool {
    forbidden().iter().any(|w| w.trim_end_matches('(') == name)
}

/// The host methods of `names` that no list classifies.
fn unclassified_host(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| {
            !(HOST_LOCAL.iter().any(|(l, _)| l == n)
                || calls_name(HOST_THREAD_CALLS, n)
                || calls_name(HOST_THREAD_CALLS_NEVER, n)
                || calls_name(PAIRING_CALLS, n)
                || calls_name(HOST_CALLS_NEVER, n)
                || calls_name(&[SET_OFFLOAD_HOST], n)
                || forbidden_name(n))
        })
        .cloned()
        .collect()
}

/// The sync module functions of `names` that no list classifies.
fn unclassified_sync(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| !(SYNC_LOCAL.iter().any(|(l, _)| l == n) || forbidden_name(n)))
        .cloned()
        .collect()
}

/// How often `code` (white space removed) names the removal other than as the host's method that
/// never restarts: the free function, by path, imported or as a value, or the restarting method.
fn free_removals(code: &str) -> usize {
    let word = concat!("remove_this_", "device");
    let method = concat!(".remove_this_", "device_no_restart(");
    code.matches(word).count() - code.matches(method).count()
}

/// The shipped code of `text` through the shared reader (`shipped_scan::shipped`: every
/// `#[cfg(test)]` item left out), with comments and literals blanked, lines and offsets kept.
fn code_of(text: &str) -> String {
    crate::source_scan::blank(&crate::shipped_scan::shipped(text))
}

/// `code` with all white space removed, so a call split across lines (`host\n    .pause(`)
/// reads as one: the pins match `.<name>(` in it.
fn calls_in(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The computer's side of pairing, which only the pairing tests name (its device list too).
fn computer_side_words() -> Vec<String> {
    [
        ("set_up_first_", "device"),
        ("offer_pairing_", "code"),
        ("vault_", "devices("),
    ]
    .iter()
    .map(|(a, b)| format!("{a}{b}"))
    .collect()
}

/// Whether `path` is the file named `name`.
fn is(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|n| n == name)
}

#[test]
fn network_requests_go_only_through_the_models_download_and_the_sync_relay() {
    let files = phone_rust();
    assert!(files.len() > 10, "found too few files: {}", files.len());
    let sync = sync_words();
    let computer_side = computer_side_words();
    let mut found = Vec::new();
    for (path, text) in &files {
        for word in forbidden() {
            let allowed = (is(path, "phone_sync.rs") && sync.contains(&word))
                || (is(path, "phone_sync_tests.rs")
                    && (sync.contains(&word) || computer_side.contains(&word)))
                || (is(path, ONLINE_TESTS_FILE)
                    && ENDPOINT_MOCK.starts_with(word.as_str())
                    && text.matches(word.as_str()).count() == text.matches(ENDPOINT_MOCK).count())
                || (is(path, ONLINE_TESTS_FILE)
                    && BLACK_HOLE.contains(word.as_str())
                    && text.matches(word.as_str()).count() == 1
                    && text.matches(BLACK_HOLE).count() == 1);
            if text.contains(&word) && !allowed {
                found.push(format!("{} names {word}", path.display()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
    // The second network path: pairing, in `phone_sync.rs`, through the runtime's sync host
    // (its removal through the host only) and join; the tests' file is compiled for tests only.
    let lib = &files
        .iter()
        .find(|(p, _)| is(p, "phone_sync.rs"))
        .unwrap()
        .1;
    let shipped = code_of(lib);
    let code = calls_in(&shipped);
    // Each call once, in code (a doc comment naming it does not count).
    for call in PAIRING_CALLS {
        assert_eq!(
            code.matches(call).count(),
            1,
            "phone_sync.rs calls {call} once"
        );
    }
    for call in HOST_THREAD_CALLS {
        assert_eq!(
            code.matches(call).count(),
            1,
            "phone_sync.rs calls {call} once"
        );
    }
    for call in HOST_THREAD_CALLS_NEVER.iter().chain(HOST_CALLS_NEVER) {
        assert!(!code.contains(call), "phone_sync.rs calls {call}");
    }
    // The removal is named only as the host's method: never the free function (which connects).
    assert_eq!(
        free_removals(&code),
        0,
        "phone_sync.rs names the free removal"
    );
    // The start, the gone and the stop are made only by the screen lifecycle's host steps, so
    // they run on its thread: each sits inside `impl ScreenSteps for HostSteps`.
    let steps = shipped
        .split_once("impl ScreenSteps for HostSteps {")
        .map(|(_, rest)| rest.split_once("\n}\n").map_or(rest, |(body, _)| body))
        .unwrap_or_default();
    let steps = calls_in(steps);
    for call in &HOST_THREAD_CALLS[..3] {
        assert!(steps.contains(call), "{call} is a screen step");
    }
    // No other file of the phone makes them.
    for (path, text) in &files {
        if is(path, "phone_sync.rs") || is(path, "phone_sync_tests.rs") {
            continue;
        }
        let code = calls_in(&code_of(text));
        for call in HOST_THREAD_CALLS.iter().chain(HOST_THREAD_CALLS_NEVER) {
            if *call == concat!(".bac", "k(") {
                continue;
            }
            assert!(!code.contains(call), "{} calls {call}", path.display());
        }
    }
    assert!(lib.contains("#[cfg(test)]\n#[path = \"phone_sync_tests.rs\"]\nmod tests;"));
    for word in &computer_side {
        assert!(!lib.contains(word.as_str()), "the phone never {word}");
    }
    // Controls: the code reader drops a doc comment naming a call and keeps the call itself, and
    // it finds a call whose own text is split by white space (inside the pinned `.<name>(`).
    let call = HOST_THREAD_CALLS[0];
    let sample = format!("/// see host{call})\nhost{call});\n");
    assert_eq!(calls_in(&code_of(&sample)).matches(call).count(), 1);
    let name = call.trim_start_matches('.').trim_end_matches('(');
    for split in [
        format!("fn f() {{\n    host.{name}\n        (&services);\n}}\n"),
        format!("fn f() {{\n    host\n        . {name} (&services);\n}}\n"),
    ] {
        assert_eq!(
            calls_in(&code_of(&split)).matches(call).count(),
            1,
            "{split}"
        );
    }
    // The one network path: one downloader per download, over the manifest's hosts, in
    // `android_models.rs`, handed to `phone_models::download` and nowhere else.
    let entry = concat!("Downloader::", "for_manifest");
    let users: Vec<&PathBuf> = files
        .iter()
        .filter(|(_, t)| t.contains(entry))
        .map(|(p, _)| p)
        .collect();
    assert_eq!(users.len(), 1, "{users:?}");
    assert!(users[0].ends_with("android_models.rs"), "{users:?}");
    let text = &files.iter().find(|(p, _)| p == users[0]).unwrap().1;
    assert_eq!(text.matches(entry).count(), 1);
    assert_eq!(text.matches(".fetch(").count(), 1);
    assert!(text.contains("phone_models::download("));
    // A control: the scan finds these names where they are (the runtime's download).
    let runtime = std::fs::read_to_string(
        crate_dir().join("../../../crates/earshot-runtime/src/download.rs"),
    )
    .unwrap();
    assert!(forbidden().iter().any(|w| runtime.contains(w.as_str())));
}

/// The control (T10.8k): the network scan's matcher, on what its reader reads, sees each host
/// call placed after each kind of test-only item exactly once.
#[test]
fn network_scan_finds_a_host_call_after_test_items() {
    for call in HOST_THREAD_CALLS.iter().chain(HOST_THREAD_CALLS_NEVER) {
        let line = format!("host{call}&services);");
        for planted in crate::source_scan::after_test_items(&line) {
            assert_eq!(
                calls_in(&code_of(&planted)).matches(call).count(),
                1,
                "{planted}"
            );
        }
    }
}

/// The runtime's sync source folder.
fn runtime_sync_dir() -> PathBuf {
    crate_dir().join("../../../crates/earshot-runtime/src/sync")
}

/// T10.8 closing review: every public method of the sync host and every public function of the
/// runtime's sync module is classified: a call the phone makes (pinned above), one it never
/// makes, a forbidden word, or one that opens no connection, with its reason. A new host method
/// or sync function fails here until it is placed on a list.
#[test]
fn network_scan_classifies_every_sync_host_method_and_sync_function() {
    let dir = runtime_sync_dir();
    let host = public_fns(
        &std::fs::read_to_string(dir.join("host.rs")).unwrap(),
        "    ",
    );
    assert!(host.len() > 20, "found too few host methods: {host:?}");
    let left = unclassified_host(&host);
    assert!(left.is_empty(), "host methods on no list: {left:?}");
    let mut sync = Vec::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_some_and(|x| x == "rs") && !is(&path, "host.rs") {
            sync.extend(public_fns(&std::fs::read_to_string(&path).unwrap(), ""));
        }
    }
    assert!(sync.len() > 20, "found too few sync functions: {sync:?}");
    let left = unclassified_sync(&sync);
    assert!(left.is_empty(), "sync functions on no list: {left:?}");
    // Every list entry still names something (a renamed method leaves no stale reason).
    for (name, _) in HOST_LOCAL {
        assert!(host.iter().any(|h| h == name), "no host method {name}");
    }
    for (name, _) in SYNC_LOCAL {
        assert!(sync.iter().any(|f| f == name), "no sync function {name}");
    }
    // The new forbidden words, and the offload seam, are spelled as the runtime writes them.
    let host_text = std::fs::read_to_string(dir.join("host.rs")).unwrap();
    let mod_text = std::fs::read_to_string(dir.join("mod.rs")).unwrap();
    for (text, word) in [
        (&host_text, concat!("pub fn set_up_unless_", "set_up(")),
        (&mod_text, concat!("pub fn vault_", "devices(")),
    ] {
        assert!(text.contains(word), "the runtime writes {word}");
        assert!(
            forbidden().iter().any(|w| word.contains(w.as_str())),
            "{word} is forbidden"
        );
    }
    let seam = SET_OFFLOAD_HOST.trim_start_matches('.');
    assert!(host_text.contains(&format!("pub fn {seam}")));
    // Every public type of the module with public methods is classified: a connecting type is
    // a forbidden word; any other has its reason.
    let mut types = Vec::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_some_and(|x| x == "rs") && !is(&path, "host.rs") {
            types.extend(public_types_with_methods(
                &std::fs::read_to_string(&path).unwrap(),
            ));
        }
    }
    for t in SYNC_CONNECTING_TYPES {
        assert!(types.iter().any(|x| x == t), "no type {t}");
        assert!(forbidden().iter().any(|w| w == t), "{t} is forbidden");
    }
    let left: Vec<&String> = types
        .iter()
        .filter(|t| {
            !SYNC_CONNECTING_TYPES.contains(&t.as_str())
                && !SYNC_LOCAL_TYPES.iter().any(|(l, _)| l == t)
        })
        .collect();
    assert!(left.is_empty(), "sync types on no list: {left:?}");
    for (name, _) in SYNC_LOCAL_TYPES {
        assert!(types.iter().any(|t| t == name), "no sync type {name}");
    }
}

/// The classifier's controls: a planted method or function is reported exactly once, one after a
/// test-only item is read and a test-only one is not, and a line at another depth is not a
/// method of the impl (or a function of the module).
#[test]
fn network_scan_classifier_reports_what_no_list_holds() {
    let planted = concat!("brand_new_", "call");
    let impl_text = format!(
        "impl H {{\n    #[cfg(test)]\n    pub fn hidden_for_test(&self) {{}}\n    pub fn running(&self) {{}}\n    pub fn {planted}(&self) {{}}\n}}\npub fn module_level() {{}}\n"
    );
    let names = public_fns(&impl_text, "    ");
    assert_eq!(names, ["running", planted]);
    assert_eq!(unclassified_host(&names), [planted]);
    let module = public_fns(&impl_text, "");
    assert_eq!(module, ["module_level"]);
    assert_eq!(unclassified_sync(&module), ["module_level"]);
    assert!(unclassified_sync(&["backoff".to_owned()]).is_empty());
    assert!(unclassified_sync(&[concat!("vault_", "devices").to_owned()]).is_empty());
    assert!(unclassified_host(&[concat!("set_up_unless_", "set_up").to_owned()]).is_empty());
    // Every qualifier is read; a crate-private function is not.
    let qualified = "pub const fn a() {}\npub async fn b() {}\npub unsafe fn c() {}\npub const unsafe fn d() {}\npub(crate) fn e() {}\npub struct S;\n";
    assert_eq!(public_fns(qualified, ""), ["a", "b", "c", "d"]);
    // A public type with a public method is listed once; a private type, a trait impl and a
    // type with no public method are not.
    let types = "pub struct A;\nimpl A {\n    pub fn x(&self) {}\n}\nimpl A {\n    pub const fn y(&self) {}\n}\npub struct B;\nimpl B {\n    fn z(&self) {}\n}\npub(crate) struct C;\nimpl C {\n    pub fn w(&self) {}\n}\nimpl std::fmt::Debug for A {\n    pub fn v(&self) {}\n}\npub enum D<'a> { X(&'a u8) }\nimpl<'a> D<'a> {\n    pub fn u(&self) {}\n}\n";
    assert_eq!(public_types_with_methods(types), ["A", "D"]);
}

/// The views' offload module, whose copy the phone may name freely (not the runtime's module).
const VIEWS_OFFLOAD: &str = concat!("earshot_views", "::");

/// T10.8 lane review, for T10.9: the phone names nothing of the runtime's offload module but
/// [`REVIEWED_OFFLOAD`], and calls the host's offload seam only from
/// [`SET_OFFLOAD_HOST_FILE`], exactly once there. The views' offload copy stays
/// free to import.
#[test]
fn phone_offload_names_only_reviewed_entry_points() {
    let module = concat!("off", "load");
    let mut named = Vec::new();
    for (path, text) in phone_rust() {
        if path.ends_with("network_scan.rs") {
            continue;
        }
        named.extend(module_names(&text, module, &[VIEWS_OFFLOAD]));
        let calls = calls_in(&code_of(&text)).matches(SET_OFFLOAD_HOST).count();
        let named_file = SET_OFFLOAD_HOST_FILE.is_some_and(|f| is(&path, f));
        let seam = SET_OFFLOAD_HOST
            .trim_start_matches('.')
            .trim_end_matches('(');
        let mentions = calls_in(&code_of(&text)).matches(seam).count();
        assert_eq!(
            mentions,
            calls,
            "{} names the offload seam other than as a call",
            path.display()
        );
        assert_eq!(
            calls,
            usize::from(named_file),
            "{} calls the offload seam",
            path.display()
        );
    }
    named.sort();
    named.dedup();
    let left: Vec<&String> = named
        .iter()
        .filter(|n| !REVIEWED_OFFLOAD.iter().any(|(r, _)| r == n))
        .collect();
    assert!(left.is_empty(), "offload names not reviewed: {left:?}");
    // Every reviewed entry is named by the phone and is still the runtime's (a renamed item
    // leaves no stale reason).
    let runtime = crate_dir().join("../../../crates/earshot-runtime/src");
    let declared = [
        std::fs::read_to_string(runtime.join("offload.rs")).unwrap(),
        std::fs::read_to_string(runtime.join("offload_asking.rs")).unwrap(),
        std::fs::read_to_string(runtime.join("offload_online.rs")).unwrap(),
    ]
    .concat();
    for (name, _) in REVIEWED_OFFLOAD {
        assert!(named.iter().any(|n| n == name), "the phone names no {name}");
        assert!(
            [
                "pub struct ",
                "pub enum ",
                "pub type ",
                "pub fn ",
                "pub const "
            ]
            .iter()
            .any(|k| declared.contains(&format!("{k}{name}"))),
            "the runtime declares no {name}"
        );
    }
    // Controls: the runtime's module by path, imported or as a module is read; the views' copy
    // is not; a seam call is counted once.
    let read = |parts: &[&str]| module_names(&parts.concat(), module, &[VIEWS_OFFLOAD]);
    assert_eq!(
        read(&["use earshot_runtime::off", "load::{ask, Off", "load};"]),
        ["ask", concat!("Off", "load")]
    );
    assert_eq!(
        read(&["x = earshot_runtime::off", "load::ask(s);"]),
        ["ask"]
    );
    assert_eq!(read(&["use earshot_runtime::off", "load;"]), ["<module>"]);
    assert!(read(&["use earshot_views::off", "load::{COPY, view};"]).is_empty());
    let planted = format!("fn f() {{\n    host{SET_OFFLOAD_HOST}h);\n}}\n");
    assert_eq!(
        calls_in(&code_of(&planted))
            .matches(SET_OFFLOAD_HOST)
            .count(),
        1
    );
}

/// The free-removal control: the free function by path, imported or as a value, and the
/// restarting method are each counted; the phone's method is not.
#[test]
fn network_scan_finds_a_free_removal() {
    let word = concat!("remove_this_", "device");
    for (sample, n) in [
        (format!("earshot_runtime::sync::{word}(&s, v)?;"), 1),
        (format!("use earshot_runtime::sync::{word};"), 1),
        (format!("let leave = sync::{word};"), 1),
        (format!("host.{word}(&s)?;"), 1),
        (format!("host.{word}_no_restart(&s)?;"), 0),
        (format!("host\n    .{word}_no_restart(&s)?;"), 0),
    ] {
        let code = calls_in(&code_of(&format!("fn f() {{\n    {sample}\n}}\n")));
        assert_eq!(free_removals(&code), n, "{sample}");
    }
}

/// What the phone's Rust names of `in_person_meeting`, comment lines skipped: every identifier
/// of a `use ...::{...}` group (nested groups included) and each single `in_person_meeting::<name>`.
/// An alias (`x as y`) and the module itself named without `::` (`use ... in_person_meeting as
/// m;`, `use ...::in_person_meeting;`) are named as `<alias ...>` / `<module>`, which no reviewed
/// list holds: their later uses would not be seen.
fn in_person_names(text: &str) -> Vec<String> {
    module_names(text, concat!("in_person", "_meeting"), &[])
}

/// [`in_person_names`] for any `module`, skipping a naming directly after one of `not_after`
/// (another crate's module of the same name, such as `earshot_views::offload`).
fn module_names(text: &str, module: &str, not_after: &[&str]) -> Vec<String> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let code: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .map(|l| format!("{l}\n"))
        .collect();
    let mut rest = code.as_str();
    while let Some(at) = rest.find(module) {
        let before = rest[..at].chars().next_back();
        let skipped = not_after.iter().any(|p| rest[..at].ends_with(p));
        rest = &rest[at + module.len()..];
        if before.is_some_and(ident) || rest.starts_with(ident) || skipped {
            continue;
        }
        let Some(after) = rest.strip_prefix("::") else {
            out.push("<module>".to_owned());
            continue;
        };
        if let Some(group) = after.strip_prefix('{') {
            let mut depth = 1usize;
            let end = group
                .char_indices()
                .find(|&(_, c)| {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .map(|(i, _)| i)
                .expect("a closed group");
            let body = &group[..end];
            for item in body.split(',') {
                if item.split_whitespace().any(|w| w == "as") {
                    out.push(format!("<alias {}>", item.trim()));
                }
            }
            out.extend(
                body.split(|c: char| !ident(c))
                    .filter(|w| !w.is_empty() && *w != "as" && *w != "self")
                    .map(str::to_owned),
            );
        } else {
            let end = after.find(|c: char| !ident(c)).unwrap_or(after.len());
            out.push(after[..end].to_owned());
            if after[end..].trim_start().starts_with("as ") {
                out.push(format!("<alias {}>", &after[..end]));
            }
        }
    }
    out
}

/// The runtime's in-person driver as the phone's meetings may call it (T10.4, reviewed): the
/// plan, the start, the host loop, the cleanup with its production work (no summary writer) and
/// the types they take or give; since T10.4m the stored meeting a finish cleans up
/// (`unfinished_outcome` and its `FinishCheck`, reading the store only), its plan
/// (`plan_for_finish` and its `FinishPlan`: the plan's rule over the recorded model) and ONNX
/// Runtime loaded for it (`load_onnx_for`, the hold's own load); `Readings` is the trait the
/// plan takes. Since T10.4o the start takes the meeting's queue ticket and returns the session
/// itself (`StartedMeeting` is gone): its models, ONNX Runtime included, load on the session's
/// hold thread, which connects nowhere. Since T10.9a the cleanup's work is
/// `production_work_asking`: the production work (its final pass still runs no summary writer),
/// then the stored order's summary step through the phone's writers (since T10.10a
/// `offload::ComputersAndOnline`, in [`REVIEWED_OFFLOAD`]: its computers asked, or the one online
/// service writing on the phone, built only in [`ONLINE_WRITERS_FILE`]; an order with neither
/// asks nothing). A new entry point joins this list only through a reviewed change.
const REVIEWED_IN_PERSON: &[&str] = &[
    "CleanupClocks",
    "CleanupContext",
    "CleanupVerdict",
    "DeviceReadings",
    "FinishCheck",
    "FinishPlan",
    "InPersonPlan",
    "Readings",
    "Retranscription",
    "cleanup",
    "load_onnx_for",
    "plan_for_finish",
    "plan_for_meeting",
    "production_work_asking",
    "run_session",
    "start_meeting",
    "unfinished_outcome",
];

#[test]
fn phone_meetings_call_only_the_reviewed_runtime_entry_points() {
    let files = phone_rust();
    let mut named: Vec<String> = Vec::new();
    let mut users = Vec::new();
    for (path, text) in &files {
        if path.ends_with("network_scan.rs") {
            continue;
        }
        let names = in_person_names(text);
        if !names.is_empty() {
            users.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
        named.extend(names);
    }
    named.sort();
    named.dedup();
    assert_eq!(
        users,
        ["phone_meeting.rs"],
        "only the phone's meetings name the driver"
    );
    assert_eq!(
        named, REVIEWED_IN_PERSON,
        "a new entry point is reviewed first"
    );
    // The scan reads every form, and names what it cannot follow.
    let read = |parts: &[&str]| in_person_names(&parts.concat());
    assert_eq!(
        read(&[
            "use a::in_person",
            "_meeting::{Plan, run};\n x = in_person",
            "_meeting::cleanup(1);"
        ]),
        ["Plan", "run", "cleanup"]
    );
    assert_eq!(
        read(&["use a::in_person", "_meeting::{Plan, sub::{Deep, Er}};"]),
        ["Plan", "sub", "Deep", "Er"]
    );
    assert_eq!(
        read(&["use a::in_person", "_meeting::{run as go};"]),
        ["<alias run as go>", "run", "go"]
    );
    assert_eq!(
        read(&["use a::in_person", "_meeting::cleanup as tidy;"]),
        ["cleanup", "<alias cleanup>"]
    );
    assert_eq!(read(&["use a::in_person", "_meeting as m;"]), ["<module>"]);
    assert_eq!(read(&["use a::in_person", "_meeting;"]), ["<module>"]);
    assert_eq!(
        read(&["// in_person", "_meeting::cleanup in a comment"]),
        Vec::<String>::new()
    );
    assert_eq!(
        read(&["x::in_person", "_meetings::y"]),
        Vec::<String>::new()
    );
}

/// `.kt` and `.java` files under `dir`, recursively.
fn jvm_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            jvm_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "kt" || x == "java") {
            out.push(path);
        }
    }
}

/// Connection APIs of the JVM and Android, written split. Since the T10.8 closing review also the
/// web view's other loads that can reach an address (`postUrl`, `loadData`) and the common HTTP,
/// media and image libraries that fetch by address.
const JVM_NETWORK: &[&str] = &[
    concat!("java", ".net"),
    concat!("javax", ".net"),
    concat!("android.net", ".http"),
    concat!("ok", "http"),
    concat!("Ok", "Http"),
    concat!("Cro", "net"),
    concat!("cro", "net"),
    concat!("Http", "URLConnection"),
    concat!("Http", "sURLConnection"),
    concat!("Web", "Socket"),
    concat!("Socket", "("),
    concat!("Download", "Manager"),
    concat!("Volley", ""),
    concat!("setData", "Source"),
    concat!("open", "Connection"),
    concat!("open", "Stream"),
    concat!("post", "Url"),
    concat!("load", "Data("),
    concat!("Http", "Client"),
    concat!("kt", "or"),
    concat!("Kt", "or"),
    concat!("Retro", "fit"),
    concat!("Exo", "Player"),
    concat!("Gli", "de"),
    concat!("Pica", "sso"),
];

/// The web view's loads the app's own Kotlin never calls: an address, or text whose base address
/// would let it fetch relative to one. Tauri's generated classes call both: `loadUrl` only follows
/// the navigations the guard allows, and `loadDataWithBaseURL` only with no base address.
const JVM_OWN_NEVER: &[&str] = &[concat!("loadUrl", "("), concat!("loadDataWith", "BaseURL(")];

/// Web addresses written in the app's own Kotlin (Tauri's generated classes are left out: they
/// are the web view's, whose navigations the guard decides).
const JVM_ADDRESSES: &[&str] = &[concat!("\"http", "://"), concat!("\"https", "://")];

/// What the scan finds in one Kotlin or Java file's `text`; `generated` for Tauri's web view
/// classes.
fn jvm_findings(text: &str, generated: bool) -> Vec<String> {
    let mut found: Vec<String> = JVM_NETWORK
        .iter()
        .filter(|w| text.contains(*w))
        .map(|w| (*w).to_owned())
        .collect();
    if generated {
        // Every base-URL load of the generated classes passes no base address.
        let load = JVM_OWN_NEVER[1];
        for (at, _) in text.match_indices(load) {
            if !text[at + load.len()..].trim_start().starts_with("null,") {
                found.push(format!("{load} with a base address"));
            }
        }
    } else {
        found.extend(
            JVM_OWN_NEVER
                .iter()
                .chain(JVM_ADDRESSES)
                .filter(|w| text.contains(*w))
                .map(|w| (*w).to_owned()),
        );
    }
    found
}

#[test]
fn kotlin_opens_no_connection() {
    // Every source set of the app module (main, debug, release, ...).
    let mut files = Vec::new();
    jvm_files(&crate_dir().join("gen/android/app/src"), &mut files);
    let mut own = 0;
    for path in &files {
        let generated = path.components().any(|c| c.as_os_str() == "generated");
        own += usize::from(!generated);
        let text = std::fs::read_to_string(path).unwrap();
        let found = jvm_findings(&text, generated);
        assert!(found.is_empty(), "{} names {found:?}", path.display());
    }
    assert!(own >= 9, "found {own} of the app's own Kotlin files");
    // The background worker (T10.8vb) is among them: WorkManager schedules, it does not connect.
    assert!(
        files.iter().any(|p| p.ends_with("BackgroundSync.kt")),
        "the scan reads the background worker"
    );
    // Controls: the lists find what they name, each exactly once.
    assert_eq!(jvm_findings("import java.net.URL", false).len(), 1);
    assert_eq!(
        jvm_findings(r#"val a = "https://example.org""#, false).len(),
        1
    );
    let base_load = concat!("view.loadDataWith", "BaseURL(");
    assert_eq!(
        jvm_findings(&format!("{base_load}null, html, m, e, null)"), false).len(),
        1,
        "the app's own Kotlin never loads with a base address, null or not"
    );
    assert!(jvm_findings(&format!("{base_load}null, html, m, e, null)"), true).is_empty());
    assert_eq!(
        jvm_findings(&format!("{base_load}base, html, m, e, null)"), true).len(),
        1
    );
    assert_eq!(
        jvm_findings(&format!("view.{}a, body)", concat!("post", "Url(")), true).len(),
        1
    );
    assert_eq!(
        jvm_findings(
            &format!("view.{}html, m, e)", concat!("load", "Data(")),
            true
        )
        .len(),
        1
    );
    assert_eq!(
        jvm_findings(&format!("view.{}u)", concat!("loadUrl", "(")), false).len(),
        1
    );
    assert!(jvm_findings(&format!("view.{}u)", concat!("loadUrl", "(")), true).is_empty());
}

#[test]
fn web_page_reaches_only_the_ipc() {
    let conf: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(crate_dir().join("tauri.conf.json")).unwrap(),
    )
    .unwrap();
    // The whole policy: a change to any directive is a change to what the page can reach.
    assert_eq!(
        conf["app"]["security"]["csp"].as_str().unwrap(),
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src \
         'self' data:; font-src 'self'; media-src blob:; connect-src ipc: http://ipc.localhost; \
         object-src 'none'; base-uri 'none'; form-action 'none'"
    );
}

/// The third network user (T10.10a): the phone's writers with the online service are built once,
/// in [`ONLINE_WRITERS_FILE`]'s shipped code, and nowhere else in the phone; the runtime's path
/// builds exactly one summary service (the endpoint's), through the one constructor whose client
/// allowlists only the configured address. The online tests name the endpoint mock's crate only
/// as itself. Controls: a build in another file, a second build and a build after a test-only
/// item are each found.
#[test]
fn the_online_summary_service_is_built_in_one_file() {
    let files = phone_rust();
    let mut builds = Vec::new();
    for (path, text) in &files {
        let n = calls_in(&code_of(text))
            .matches(ONLINE_WRITERS_BUILD)
            .count();
        if n > 0 {
            builds.push((path.file_name().unwrap().to_string_lossy().into_owned(), n));
        }
    }
    assert_eq!(builds, [(ONLINE_WRITERS_FILE.to_owned(), 1)], "{builds:?}");
    let runtime = std::fs::read_to_string(
        crate_dir().join("../../../crates/earshot-runtime/src/offload_online.rs"),
    )
    .unwrap();
    let code = calls_in(&code_of(&runtime));
    let service = concat!("Summary", "Service::");
    assert_eq!(code.matches(service).count(), 1, "one summary service");
    assert_eq!(code.matches(concat!("Summary", "Service::new(")).count(), 1);
    // The online tests name the mock's crate and no other part of the forbidden word.
    let tests = &files
        .iter()
        .find(|(p, _)| is(p, ONLINE_TESTS_FILE))
        .unwrap()
        .1;
    assert!(tests.contains(ENDPOINT_MOCK));
    // Controls.
    let planted = format!(
        "fn f() {{
    let w = {ONLINE_WRITERS_BUILD}c, k);
}}
"
    );
    assert_eq!(
        calls_in(&code_of(&planted))
            .matches(ONLINE_WRITERS_BUILD)
            .count(),
        1
    );
    let split = format!(
        "fn f() {{
    let w = {}
        (c, k);
}}
",
        ONLINE_WRITERS_BUILD.trim_end_matches('(')
    );
    assert_eq!(
        calls_in(&code_of(&split))
            .matches(ONLINE_WRITERS_BUILD)
            .count(),
        1
    );
    for after in
        crate::source_scan::after_test_items(&format!("let w = {ONLINE_WRITERS_BUILD}c, k);"))
    {
        assert_eq!(
            calls_in(&code_of(&after))
                .matches(ONLINE_WRITERS_BUILD)
                .count(),
            1,
            "{after}"
        );
    }
}
