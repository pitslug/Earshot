//! Pins between the Rust side of recording (T10.3), of the vault (T10.5bb, in `saf`) and of the
//! vault folder (T10.5bc, in `vault`), of background sync (T10.8vb, in `background`) and the files Android reads: the Kotlin service, plugins
//! and documents object, the R8 rules, the manifest and the window's capabilities. A name that drifts on one side would fail only on the
//! phone (an unlinked native method, a rejected start), so each is parsed and compared here.

use std::collections::BTreeMap;
use std::path::PathBuf;

mod background;
mod backup;
mod keystore;
mod saf;
mod vault;

use earshot_capture_android::{
    FAIL_BUSY, FAIL_FOREGROUND, FAIL_READ, FAIL_RECORDER, FAIL_SERVICE_ENDED, NO_TIMESTAMP,
};

use crate::recording::{
    BUSY, ENSURE_PERMISSIONS, INVALID_ARGS, NOT_ALLOWED, PERMISSION_DENIED, PLUGIN_CLASS,
    PLUGIN_PACKAGE, START_RECORDING, STOP_RECORDING, StartArgs, StopArgs,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    let path = crate_dir().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

const KOTLIN_DIR: &str = "gen/android/app/src/main/java/io/github/pitslug/earshot";

fn service() -> String {
    read(&format!("{KOTLIN_DIR}/CaptureService.kt"))
}

fn lifecycle() -> String {
    read(&format!("{KOTLIN_DIR}/CaptureLifecycle.kt"))
}

fn plugin() -> String {
    read(&format!("{KOTLIN_DIR}/RecorderPlugin.kt"))
}

/// Every `const val NAME = VALUE` of a Kotlin file (any visibility), value as written with a
/// string's quotes removed. A name declared twice fails.
fn kotlin_consts(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("private ").unwrap_or(line);
        let Some(rest) = line.strip_prefix("const val ") else {
            continue;
        };
        let (name, value) = rest.split_once(" = ").expect("const val NAME = VALUE");
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        assert!(
            out.insert(name.trim().to_owned(), value.to_owned())
                .is_none(),
            "{name} declared twice"
        );
    }
    out
}

/// The `var NAME: TYPE` fields of the Kotlin class `class_name { ... }`.
fn kotlin_fields(text: &str, class_name: &str) -> Vec<(String, String)> {
    let start = text
        .find(&format!("class {class_name} {{"))
        .unwrap_or_else(|| panic!("class {class_name}"));
    let body = &text[start..];
    let body = &body[..body.find('}').expect("class end")];
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("var "))
        .map(|f| {
            let (name, rest) = f.split_once(':').expect("var NAME: TYPE");
            let ty = rest.split('=').next().unwrap().trim();
            (name.trim().to_owned(), ty.to_owned())
        })
        .collect()
}

/// The `external fun` declarations of a Kotlin file, as written after `external fun `.
fn external_funs(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("external fun "))
        .map(str::to_owned)
        .collect()
}

/// The names of the functions annotated `@Command` in a Kotlin file.
fn commands(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    lines
        .windows(2)
        .filter(|w| w[0] == "@Command")
        .map(|w| {
            let name = w[1].strip_prefix("fun ").expect("fun after @Command");
            name[..name.find('(').unwrap()].to_owned()
        })
        .collect()
}

fn int(consts: &BTreeMap<String, String>, name: &str) -> i64 {
    let v = consts.get(name).unwrap_or_else(|| panic!("no {name}"));
    v.trim_end_matches('L')
        .parse()
        .unwrap_or_else(|_| panic!("{name} = {v}"))
}

#[test]
fn pins_kotlin_parser_reads_whole_values() {
    // `= 10` must not pass for `= 1`.
    let c = kotlin_consts("  const val A = 10\n  private const val B = -1L\n const val S = \"x\"");
    assert_eq!(int(&c, "A"), 10);
    assert_ne!(int(&c, "A"), 1);
    assert_eq!(int(&c, "B"), -1);
    assert_eq!(c["S"], "x");
}

#[test]
fn pins_service_failure_codes_and_no_timestamp_match_the_crate() {
    // The failure codes live once, in the lifecycle; the service defines none of its own.
    let c = kotlin_consts(&lifecycle());
    let s = kotlin_consts(&service());
    assert!(
        !s.keys().any(|k| k.starts_with("FAIL_")),
        "one copy of the codes"
    );
    for (name, code) in [
        ("FAIL_RECORDER", FAIL_RECORDER),
        ("FAIL_READ", FAIL_READ),
        ("FAIL_SERVICE_ENDED", FAIL_SERVICE_ENDED),
        ("FAIL_FOREGROUND", FAIL_FOREGROUND),
        ("FAIL_BUSY", FAIL_BUSY),
    ] {
        assert_eq!(int(&c, name), i64::from(code), "{name}");
    }
    let fails = c.keys().filter(|k| k.starts_with("FAIL_")).count();
    assert_eq!(fails, 5, "every service failure code is known to the crate");
    assert_eq!(int(&s, "NO_TIMESTAMP"), NO_TIMESTAMP);
}

#[test]
fn pins_service_loads_this_crates_library() {
    let c = kotlin_consts(&service());
    assert!(service().contains("System.loadLibrary(LIBRARY)"));
    assert_eq!(c["LIBRARY"], lib_name());
}

#[test]
fn pins_jni_names_match_the_service_class() {
    let service = service();
    assert!(
        service
            .lines()
            .any(|l| l == "package io.github.pitslug.earshot")
    );
    assert!(
        service
            .lines()
            .any(|l| l == "class CaptureService : Service() {")
    );
    let funs = external_funs(&service);
    assert_eq!(
        funs,
        [
            "nativeChunk(session: Long, pcm: ShortArray, frames: Int, timeNanos: Long)",
            "nativeFailed(session: Long, code: Int)",
        ],
        "the JNI signatures in earshot-capture-android's android.rs"
    );
    let android = read("../../../crates/earshot-capture-android/src/android.rs");
    let prefix = "Java_io_github_pitslug_earshot_CaptureService_";
    let mut exported: Vec<String> = android
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    exported.sort();
    let mut expected: Vec<String> = funs
        .iter()
        .map(|f| format!("{prefix}{}", &f[..f.find('(').unwrap()]))
        .collect();
    expected.sort();
    assert_eq!(exported, expected);
}

#[test]
fn pins_r8_keeps_the_services_native_methods() {
    let rules = read("gen/android/app/proguard-rules.pro");
    let lines: Vec<&str> = rules
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let at = lines
        .iter()
        .position(|l| *l == "-keep class io.github.pitslug.earshot.CaptureService {")
        .expect("keep rule");
    assert_eq!(&lines[at + 1..at + 3], ["native <methods>;", "}"]);
}

#[test]
fn pins_plugin_names_codes_and_commands_match_recording() {
    let plugin = plugin();
    assert!(
        plugin
            .lines()
            .any(|l| l == format!("package {PLUGIN_PACKAGE}"))
    );
    assert!(
        plugin
            .lines()
            .any(|l| l.starts_with(&format!("class {PLUGIN_CLASS}(")))
    );
    let c = kotlin_consts(&plugin);
    for (name, code) in [
        ("PERMISSION_DENIED", PERMISSION_DENIED),
        ("NOT_ALLOWED", NOT_ALLOWED),
        ("BUSY", BUSY),
        ("INVALID_ARGS", INVALID_ARGS),
    ] {
        assert_eq!(c[name], code, "{name}");
    }
    let mut cmds = commands(&plugin);
    cmds.sort();
    let mut expected = vec![ENSURE_PERMISSIONS, START_RECORDING, STOP_RECORDING];
    expected.sort_unstable();
    assert_eq!(cmds, expected);
}

#[test]
fn pins_start_and_stop_args_match_the_kotlin_fields() {
    let plugin = plugin();
    let keys = |v: serde_json::Value| -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let names = |fields: Vec<(String, String)>| -> Vec<String> {
        let mut n: Vec<String> = fields.into_iter().map(|f| f.0).collect();
        n.sort();
        n
    };
    let start = serde_json::to_value(StartArgs {
        session: 1,
        sample_rate: 1,
    })
    .unwrap();
    assert_eq!(names(kotlin_fields(&plugin, "StartArgs")), keys(start));
    let stop = serde_json::to_value(StopArgs { session: 1 }).unwrap();
    assert_eq!(names(kotlin_fields(&plugin, "StopArgs")), keys(stop));
    // A Java long holds the session id, an int the rate.
    assert_eq!(
        kotlin_fields(&plugin, "StartArgs"),
        [
            ("session".to_owned(), "Long".to_owned()),
            ("sampleRate".to_owned(), "Int".to_owned())
        ]
    );
}

/// Each `<tag ...>` element of an XML text, its attributes as written.
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<BTreeMap<&'a str, &'a str>> {
    xml.split('<')
        .filter(|e| {
            e.strip_prefix(tag)
                .is_some_and(|r| r.starts_with(char::is_whitespace))
        })
        .map(|e| {
            let e = &e[..e.find('>').unwrap_or(e.len())];
            let mut attrs = BTreeMap::new();
            for part in e.split('"').collect::<Vec<_>>().chunks(2) {
                if let [key, value] = part {
                    let key = key.trim().trim_end_matches('=');
                    let key = key.rsplit(char::is_whitespace).next().unwrap();
                    attrs.insert(key, *value);
                }
            }
            attrs
        })
        .collect()
}

#[test]
fn pins_manifest_permissions_and_the_microphone_service() {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    let mut permissions: Vec<&str> = elements(&manifest, "uses-permission")
        .iter()
        .map(|a| a["android:name"])
        .collect();
    permissions.sort_unstable();
    assert_eq!(
        permissions,
        [
            "android.permission.FOREGROUND_SERVICE",
            "android.permission.FOREGROUND_SERVICE_MICROPHONE",
            "android.permission.INTERNET",
            "android.permission.POST_NOTIFICATIONS",
            "android.permission.RECORD_AUDIO",
            "android.permission.WAKE_LOCK",
        ],
        "exactly these: INTERNET only for model downloads (T10.4g) and the paired sync relay (T10.8d)"
    );
    // The one service the app declares; WorkManager's foreground service is only removed
    // (`background`, T10.8vb).
    let services: Vec<_> = elements(&manifest, "service")
        .into_iter()
        .filter(|s| s.get("tools:node") != Some(&"remove"))
        .collect();
    assert_eq!(services.len(), 1);
    let s = &services[0];
    assert_eq!(s["android:name"], ".CaptureService");
    assert_eq!(s["android:exported"], "false");
    assert_eq!(s["android:foregroundServiceType"], "microphone");
}

/// Whether a capability file names any permission of the plugin `plugin`.
fn names_plugin(capabilities: &str, plugin: &str) -> bool {
    let v: serde_json::Value = serde_json::from_str(capabilities).unwrap();
    v["permissions"]
        .as_array()
        .expect("permissions")
        .iter()
        .any(|p| {
            let id = p
                .as_str()
                .or_else(|| p["identifier"].as_str())
                .unwrap_or_default();
            id.split(':').next() == Some(plugin)
        })
}

#[test]
fn pins_the_window_cannot_reach_the_recorder_plugin() {
    // Tauri hands an unhandled `plugin:recorder|...` invoke from the web view to the Kotlin
    // plugin; the capability file is the only guard, so it must name no recorder permission.
    let recorder = crate::recording::PLUGIN_NAME;
    assert!(!names_plugin(&read("capabilities/default.json"), recorder));
    // The check sees one when it is there (both forms).
    assert!(names_plugin(
        r#"{"permissions": ["core:default", "recorder:default"]}"#,
        recorder
    ));
    assert!(names_plugin(
        r#"{"permissions": [{"identifier": "recorder:allow-start-recording"}]}"#,
        recorder
    ));
    assert!(!names_plugin(
        r#"{"permissions": ["recorders:default"]}"#,
        recorder
    ));
}

/// The names of the subclasses of the sealed Kotlin class `sealed` declared in `text`.
fn sealed_cases(text: &str, sealed: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.ends_with(&format!(": {sealed}()")))
        .filter_map(|l| {
            let l = l
                .strip_prefix("data class ")
                .or_else(|| l.strip_prefix("object "))?;
            Some(l[..l.find(['(', ' ']).unwrap()].to_owned())
        })
        .collect()
}

/// The body of the Kotlin function whose whole declaration line (trimmed) is `signature`: every line up to the `}` at the declaration's own indentation, trimmed, without
/// blank lines and `//` comments. Fails unless exactly one declaration matches.
fn kotlin_body(text: &str, signature: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].trim() == signature)
        .collect();
    assert_eq!(starts.len(), 1, "one declaration of `{signature}`");
    let first = lines[starts[0]];
    let indent = &first[..first.len() - first.trim_start().len()];
    let close = format!("{indent}}}");
    let mut body = Vec::new();
    for line in &lines[starts[0] + 1..] {
        if *line == close {
            return body;
        }
        let t = line.trim();
        if !t.is_empty() && !t.starts_with("//") {
            body.push(t.to_owned());
        }
    }
    panic!("no end of `{signature}`");
}

#[test]
fn pins_the_service_applies_every_lifecycle_action_and_decides_nothing_itself() {
    let lifecycle = lifecycle();
    let service = service();
    let actions = sealed_cases(&lifecycle, "CaptureAction");
    assert_eq!(
        actions,
        ["StartReader", "StopReader", "Report", "SendStop", "Finish"]
    );
    let commands = sealed_cases(&lifecycle, "CaptureCommand");
    assert_eq!(commands.len(), 7, "{commands:?}");
    // Every piece of the service's glue, line by line: the order of the steps, the commands each
    // event becomes, and that each action is applied and nothing else is decided. A rule that
    // changes belongs in CaptureLifecycle; a change here is a review of the glue.
    let glue: [(&str, &[&str]); 13] = [
        (
            "fun start(context: Context, session: Long, rate: Int) {",
            &[
                "val intent = Intent(context, CaptureService::class.java)",
                ".setAction(ACTION_START)",
                ".putExtra(EXTRA_SESSION, session)",
                ".putExtra(EXTRA_RATE, rate)",
                "context.startForegroundService(intent)",
                "dispatch(context, live, CaptureCommand.Request(session))",
            ],
        ),
        (
            "fun stop(context: Context, session: Long) {",
            &["dispatch(context, live, CaptureCommand.AskStop(session))"],
        ),
        (
            "private fun dispatch(context: Context?, service: CaptureService?, command: CaptureCommand) {",
            &[
                "val next = CaptureLifecycle.transition(state, command)",
                "state = next.state",
                "for (action in next.actions) {",
                "when (action) {",
                "is CaptureAction.SendStop -> context?.let { sendStop(it, action.session) }",
                "is CaptureAction.StartReader -> service?.startReader(action.session, action.rate)",
                "is CaptureAction.StopReader -> service?.stopReader(action.session)",
                "is CaptureAction.Report -> service?.report(action.session, action.code)",
                "is CaptureAction.Finish -> service?.finish()",
                "}",
                "}",
            ],
        ),
        (
            "private fun sendStop(context: Context, session: Long) {",
            &[
                "val intent = Intent(context, CaptureService::class.java)",
                ".setAction(ACTION_STOP)",
                ".putExtra(EXTRA_SESSION, session)",
                "try {",
                "context.startService(intent)",
                "} catch (e: Exception) {",
                "dispatch(context, live, CaptureCommand.StopUndelivered(session))",
                "}",
            ],
        ),
        (
            "override fun onCreate() {",
            &[
                "super.onCreate()",
                "live = this",
                "DeviceReadings.start(this)",
            ],
        ),
        (
            "override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {",
            &[
                "lastStartId = startId",
                "live = this",
                "val session = intent?.getLongExtra(EXTRA_SESSION, 0L) ?: 0L",
                "val foreground = enterForeground()",
                "val command = when (intent?.action) {",
                "ACTION_START -> CaptureCommand.Start(session, intent?.getIntExtra(EXTRA_RATE, 0) ?: 0, foreground)",
                "ACTION_STOP -> CaptureCommand.Stop(session)",
                "else -> CaptureCommand.Stop(0L)",
                "}",
                "dispatch(this, this, command)",
                "return START_NOT_STICKY",
            ],
        ),
        (
            "override fun onDestroy() {",
            &[
                "dispatch(this, this, CaptureCommand.Destroyed)",
                "if (live === this) live = null",
                "super.onDestroy()",
            ],
        ),
        (
            "private fun finish() {",
            &["if (stopSelfResult(lastStartId)) stopForeground(STOP_FOREGROUND_REMOVE)"],
        ),
        (
            "private fun readerEnded(session: Long) {",
            &[
                "Handler(Looper.getMainLooper()).post { dispatch(this, this, CaptureCommand.ReaderEnded(session)) }",
            ],
        ),
        (
            "private fun enterForeground(): Boolean {",
            &[
                "return try {",
                "showChannel()",
                "if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {",
                "startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)",
                "} else {",
                "startForeground(NOTIFICATION_ID, notification())",
                "}",
                "true",
                "} catch (e: Exception) {",
                "false",
                "}",
            ],
        ),
        (
            "private fun startReader(session: Long, rate: Int) {",
            &[
                "val power = getSystemService(Context.POWER_SERVICE) as PowerManager",
                "wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG).apply {",
                "setReferenceCounted(false)",
                "acquire(WAKE_LOCK_TIMEOUT_MS)",
                "}",
                "reader = Reader(session, rate).also { it.start() }",
            ],
        ),
        (
            "private fun stopReader(session: Long) {",
            &[
                "val r = reader ?: return",
                "if (r.session != session) return",
                "r.running = false",
                "r.join(READER_JOIN_MS)",
                "reader = null",
                "wakeLock?.let { if (it.isHeld) it.release() }",
                "wakeLock = null",
            ],
        ),
        (
            "private fun report(session: Long, code: Int) {",
            &[
                "try {",
                "nativeFailed(session, code)",
                "} catch (e: LinkageError) {",
                "Log.e(LOG_TAG, \"capture failed with code $code and the native library could not be told\")",
                "}",
            ],
        ),
    ];
    for (signature, expected) in glue {
        assert_eq!(
            kotlin_body(&service, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // The plugin's busy check reads the lifecycle's state and nothing else.
    let lines: Vec<&str> = service.lines().map(str::trim).collect();
    let getter = lines
        .iter()
        .position(|l| *l == "val requestedSession: Long")
        .expect("the requestedSession getter");
    assert_eq!(lines[getter + 1], "get() = state.requested");
    // The start id begins at 0 (stopSelfResult with it ends nothing queued).
    assert_eq!(
        service
            .lines()
            .filter(|l| l.trim().starts_with("private var lastStartId"))
            .map(str::trim)
            .collect::<Vec<_>>(),
        ["private var lastStartId = 0"]
    );
    // `dispatch(` is called only at the pinned sites above (plus its declaration).
    let mut calls: Vec<&str> = service
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("dispatch("))
        .collect();
    calls.sort_unstable();
    let mut expected_calls = vec![
        "dispatch(context, live, CaptureCommand.Request(session))",
        "dispatch(context, live, CaptureCommand.AskStop(session))",
        "private fun dispatch(context: Context?, service: CaptureService?, command: CaptureCommand) {",
        "dispatch(context, live, CaptureCommand.StopUndelivered(session))",
        "dispatch(this, this, command)",
        "dispatch(this, this, CaptureCommand.Destroyed)",
        "Handler(Looper.getMainLooper()).post { dispatch(this, this, CaptureCommand.ReaderEnded(session)) }",
    ];
    expected_calls.sort_unstable();
    assert_eq!(calls, expected_calls);
    // The rules are the lifecycle's: no session rule names a reader or a cancel in the service.
    for gone in [
        "cancelledSession",
        "FAIL_BUSY",
        "FAIL_FOREGROUND",
        "FAIL_SERVICE_ENDED",
    ] {
        assert!(!service.contains(gone), "{gone} belongs to the lifecycle");
    }
    // The lifecycle file holds no Android type.
    assert!(!lifecycle.contains("import android"), "pure Kotlin");
}

#[test]
fn pins_a_session_is_started_at_most_once_and_a_running_one_can_always_be_stopped() {
    // Until a JVM test can drive CaptureLifecycle (no test framework yet: the owner's licence
    // question), its whole transition and the plugin's start are pinned as text. The plugin
    // refuses any start while a session is requested, the same session included, before it
    // starts the service.
    assert_eq!(
        kotlin_body(&plugin(), "fun startRecording(invoke: Invoke) {"),
        [
            "val args = invoke.parseArgs(StartArgs::class.java)",
            "if (args.session <= 0L || args.sampleRate <= 0) {",
            "invoke.reject(\"invalid start arguments\", INVALID_ARGS)",
            "return",
            "}",
            "if (getPermissionState(MICROPHONE) != PermissionState.GRANTED) {",
            "invoke.reject(\"microphone permission not granted\", PERMISSION_DENIED)",
            "return",
            "}",
            "if (CaptureService.requestedSession != 0L) {",
            "invoke.reject(\"another recording is still running\", BUSY)",
            "return",
            "}",
            "try {",
            "CaptureService.start(activity, args.session, args.sampleRate)",
            "} catch (e: Exception) {",
            "invoke.reject(\"the recording service could not start\", NOT_ALLOWED)",
            "return",
            "}",
            "invoke.resolve()",
        ]
    );
    assert_eq!(
        kotlin_body(
            &lifecycle(),
            "fun transition(state: CaptureState, command: CaptureCommand): CaptureTransition {"
        ),
        [
            "val actions = mutableListOf<CaptureAction>()",
            "var requested = state.requested",
            "var recording = state.recording",
            "var cancelled = state.cancelled",
            "var finish = false",
            "when (command) {",
            "is CaptureCommand.Request -> requested = command.session",
            "is CaptureCommand.AskStop -> {",
            "val session = command.session",
            "if (session > 0L && (session == requested || session == recording)) {",
            "if (requested == session) requested = 0L",
            "actions.add(CaptureAction.SendStop(session))",
            "}",
            "}",
            "is CaptureCommand.StopUndelivered -> {",
            "cancelled = cancelled + command.session",
            "if (recording == command.session) {",
            "actions.add(CaptureAction.StopReader(recording))",
            "recording = 0L",
            "cancelled = cancelled - command.session",
            "}",
            "finish = true",
            "}",
            "is CaptureCommand.Start -> {",
            "val session = command.session",
            "when {",
            "session in cancelled -> cancelled = cancelled - session",
            "session <= 0L || command.rate <= 0 -> {}",
            "recording == session -> {} // the same start twice: already recording",
            "!command.foreground -> {",
            "actions.add(CaptureAction.Report(session, FAIL_FOREGROUND))",
            "if (requested == session) requested = 0L",
            "}",
            "recording == 0L -> {",
            "recording = session",
            "actions.add(CaptureAction.StartReader(session, command.rate))",
            "}",
            "else -> actions.add(CaptureAction.Report(session, FAIL_BUSY))",
            "}",
            "if (session > 0L && recording != session && requested == session) requested = 0L",
            "finish = true",
            "}",
            "is CaptureCommand.Stop -> {",
            "if (command.session > 0L && recording == command.session) {",
            "actions.add(CaptureAction.StopReader(recording))",
            "if (requested == recording) requested = 0L",
            "recording = 0L",
            "}",
            "finish = true",
            "}",
            "is CaptureCommand.ReaderEnded -> {",
            "if (command.session > 0L && recording == command.session) {",
            "actions.add(CaptureAction.StopReader(recording))",
            "if (requested == recording) requested = 0L",
            "recording = 0L",
            "finish = true",
            "}",
            "}",
            "is CaptureCommand.Destroyed -> {",
            "if (recording != 0L) {",
            "actions.add(CaptureAction.StopReader(recording))",
            "actions.add(CaptureAction.Report(recording, FAIL_SERVICE_ENDED))",
            "if (requested == recording) requested = 0L",
            "recording = 0L",
            "}",
            "}",
            "}",
            "if (finish && recording == 0L) actions.add(CaptureAction.Finish)",
            "return CaptureTransition(CaptureState(requested, recording, cancelled), actions)",
        ]
    );
}

fn readings() -> String {
    read(&format!("{KOTLIN_DIR}/DeviceReadings.kt"))
}

/// The `[lib] name` of this crate's Cargo.toml: the library the Kotlin side loads.
fn lib_name() -> String {
    let manifest = read("Cargo.toml");
    let lib = manifest
        .split("\n[lib]")
        .nth(1)
        .expect("[lib] section")
        .split("\n[")
        .next()
        .unwrap()
        .to_owned();
    lib.lines()
        .find_map(|l| l.trim().strip_prefix("name = "))
        .expect("[lib] name")
        .trim_matches('"')
        .to_owned()
}

#[test]
fn pins_device_readings_jni_names_and_bodies() {
    use earshot_device_android::{
        NO_BATTERY, NO_READING, PLUGGED_METHOD, READ_SIGNATURE, READINGS_CLASS, THERMAL_METHOD,
    };
    let readings = readings();
    let lines: Vec<&str> = readings.lines().map(str::trim).collect();
    // The class Rust names is the Kotlin object.
    let (package, class) = READINGS_CLASS.rsplit_once('/').unwrap();
    assert!(
        readings
            .lines()
            .any(|l| l == format!("package {}", package.replace('/', ".")))
    );
    assert!(readings.lines().any(|l| l == format!("object {class} {{")));
    // One native method, static (the JNI entry takes the class), and nothing else external.
    let externals: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains("external fun"))
        .collect();
    assert_eq!(externals.len(), 1, "one native method");
    assert_eq!(
        lines[externals[0]],
        "private external fun nativeInit(context: Context): Boolean"
    );
    assert_eq!(lines[externals[0] - 1], "@JvmStatic");
    let android = read("../../../crates/earshot-device-android/src/android.rs");
    let exported: Vec<String> = android
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    assert_eq!(
        exported,
        [format!(
            "Java_{}_nativeInit",
            READINGS_CLASS.replace('/', "_")
        )]
    );
    // The two functions Rust calls by name: static, `(context: Context): Int`, as the
    // signature Rust passes.
    assert_eq!(READ_SIGNATURE, "(Landroid/content/Context;)I");
    for method in [THERMAL_METHOD, PLUGGED_METHOD] {
        let declaration = format!("fun {method}(context: Context): Int {{");
        let at = lines
            .iter()
            .position(|l| *l == declaration)
            .unwrap_or_else(|| panic!("{declaration}"));
        assert_eq!(lines[at - 1], "@JvmStatic", "{method} is static");
    }
    // The native library folder (T10.4): static, `(context: Context): String`, as Rust calls it.
    use earshot_device_android::{LIBRARY_DIR_METHOD, LIBRARY_DIR_SIGNATURE};
    assert_eq!(
        LIBRARY_DIR_SIGNATURE,
        "(Landroid/content/Context;)Ljava/lang/String;"
    );
    let declaration = format!("fun {LIBRARY_DIR_METHOD}(context: Context): String {{");
    let at = lines
        .iter()
        .position(|l| *l == declaration)
        .unwrap_or_else(|| panic!("{declaration}"));
    assert_eq!(lines[at - 1], "@JvmStatic");
    // The numbers the Kotlin side returns for no reading, and the library it loads.
    let c = kotlin_consts(&readings);
    assert_eq!(int(&c, "NO_READING"), i64::from(NO_READING));
    assert_eq!(int(&c, "NO_BATTERY"), i64::from(NO_BATTERY));
    assert_eq!(c["LIBRARY"], lib_name());
    assert_eq!(c["LOG_TAG"], "earshot-device");
    // The failure is logged once: the flag starts false and only `start` sets it.
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("failureLogged = "))
            .collect::<Vec<_>>(),
        [
            &"private var failureLogged = false",
            &"failureLogged = true"
        ]
    );
    // Every body, line by line: the reads return Android's own number or a sentinel and decide
    // nothing (the meaning is earshot-device-android's, host-tested), and neither needs a
    // permission (the manifest pin above lists exactly the recording's five).
    let bodies: [(&str, &[&str]); 4] = [
        (
            "fun nativeLibraryDir(context: Context): String {",
            &["return context.applicationInfo?.nativeLibraryDir ?: \"\""],
        ),
        (
            "fun start(context: Context) {",
            &[
                "val started = try {",
                "System.loadLibrary(LIBRARY)",
                "nativeInit(context.applicationContext)",
                "} catch (e: Throwable) {",
                "false",
                "}",
                "if (!started && !failureLogged) {",
                "failureLogged = true",
                "Log.e(LOG_TAG, \"device readings unavailable: they could not be started\")",
                "}",
            ],
        ),
        (
            "fun thermalStatus(context: Context): Int {",
            &[
                "if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {",
                "val power = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return NO_READING",
                "return try {",
                "power.currentThermalStatus",
                "} catch (e: Exception) {",
                "NO_READING",
                "}",
                "}",
                "return NO_READING",
            ],
        ),
        (
            "fun plugged(context: Context): Int {",
            &[
                "val battery = try {",
                "context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))",
                "} catch (e: Exception) {",
                "null",
                "} ?: return NO_READING",
                "if (!battery.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true)) return NO_BATTERY",
                "return battery.getIntExtra(BatteryManager.EXTRA_PLUGGED, NO_READING)",
            ],
        ),
    ];
    for (signature, expected) in bodies {
        assert_eq!(
            kotlin_body(&readings, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // The activity hands over the context at each start (to the readings and to the phone's
    // secrets, T10.8c, whose `start` touches neither the Keystore nor a file) and does nothing
    // else new (background sync's `start` only hands Rust the context, pinned in `background`).
    assert_eq!(
        kotlin_body(
            &read(&format!("{KOTLIN_DIR}/MainActivity.kt")),
            "override fun onCreate(savedInstanceState: Bundle?) {"
        ),
        [
            "enableEdgeToEdge()",
            "super.onCreate(savedInstanceState)",
            "DeviceReadings.start(this)",
            "KeystoreSecrets.start(this)",
            "BackgroundSync.start(this)",
        ]
    );
}

#[test]
fn pins_r8_keeps_the_device_readings_native_and_called_methods() {
    use earshot_device_android::{
        LIBRARY_DIR_METHOD, PLUGGED_METHOD, READINGS_CLASS, THERMAL_METHOD,
    };
    let rules = read("gen/android/app/proguard-rules.pro");
    let lines: Vec<&str> = rules
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let keep = format!("-keep class {} {{", READINGS_CLASS.replace('/', "."));
    let at = lines.iter().position(|l| *l == keep).expect("keep rule");
    assert_eq!(
        &lines[at + 1..at + 6],
        [
            "native <methods>;".to_owned(),
            format!("public static int {THERMAL_METHOD}(android.content.Context);"),
            format!("public static int {PLUGGED_METHOD}(android.content.Context);"),
            format!(
                "public static java.lang.String {LIBRARY_DIR_METHOD}(android.content.Context);"
            ),
            "}".to_owned(),
        ]
    );
}

/// A Kotlin script without its comments: `//` to the end of the line and `/* ... */` (Kotlin's
/// block comments nest), outside string literals. Line breaks are kept, so a commented-out block
/// leaves only blank lines.
fn without_kotlin_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut depth = 0usize;
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if depth > 0 {
            match (c, chars.peek()) {
                ('/', Some('*')) => {
                    chars.next();
                    depth += 1;
                }
                ('*', Some('/')) => {
                    chars.next();
                    depth -= 1;
                }
                ('\n', _) => out.push('\n'),
                _ => {}
            }
        } else if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
        } else {
            match (c, chars.peek()) {
                ('/', Some('/')) => {
                    while chars.peek().is_some_and(|n| *n != '\n') {
                        chars.next();
                    }
                }
                ('/', Some('*')) => {
                    chars.next();
                    depth = 1;
                }
                ('"', _) => {
                    in_string = true;
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
    }
    assert_eq!(depth, 0, "an unclosed block comment");
    out
}

/// Every statement of a Gradle Kotlin script with the blocks it sits in (`android`,
/// `packaging`, ...), one statement or block opening per line as the committed scripts are
/// written; comments ([`without_kotlin_comments`]) and blank lines are skipped.
fn gradle_statements(text: &str) -> Vec<(Vec<String>, String)> {
    let mut path: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for line in without_kotlin_comments(text).lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('}') {
            // `}` or `}.files.toTypedArray()`: the block closes either way.
            path.pop().expect("a `}` closes an open block");
        } else if let Some(name) = line.strip_suffix('{') {
            path.push(name.trim().to_owned());
        } else {
            out.push((path.clone(), line.to_owned()));
        }
    }
    assert!(path.is_empty(), "unclosed blocks {path:?}");
    out
}

#[test]
fn pins_gradle_extracts_native_libraries_at_install() {
    // T10.4f: ONNX Runtime must be a file in the app's native library folder, which Android
    // writes only with legacy JNI packaging; `cargo xtask android build` checks the merged
    // manifest's `extractNativeLibs="true"` too.
    let statements = gradle_statements(&read("gen/android/app/build.gradle.kts"));
    let legacy: Vec<&(Vec<String>, String)> = statements
        .iter()
        .filter(|(_, s)| s.contains("useLegacyPackaging"))
        .collect();
    assert_eq!(
        legacy,
        [&(
            ["android", "packaging", "jniLibs"]
                .map(String::from)
                .to_vec(),
            "useLegacyPackaging = true".to_owned()
        )]
    );
    // Nothing turns extraction off another way.
    assert!(
        !statements
            .iter()
            .any(|(_, s)| s.contains("extractNativeLibs"))
    );
}

#[test]
fn pins_gradle_statements_skip_commented_out_blocks() {
    let text = "android {\n\
        /* packaging {\n\
            jniLibs {\n\
                useLegacyPackaging = true /* nested */\n\
            }\n\
        } */\n\
        // packaging { jniLibs { useLegacyPackaging = true } }\n\
        namespace = \"a//b\" // trailing\n\
    }\n";
    let statements = gradle_statements(text);
    assert_eq!(
        statements,
        [(
            vec!["android".to_owned()],
            "namespace = \"a//b\"".to_owned()
        )]
    );
    // With the comment markers removed, the same text pins the setting.
    let live = text
        .replace("/* packaging", "packaging")
        .replace("} */", "}");
    assert!(
        gradle_statements(&live)
            .iter()
            .any(|(p, l)| p == &["android", "packaging", "jniLibs"]
                && l.starts_with("useLegacyPackaging = true"))
    );
}
