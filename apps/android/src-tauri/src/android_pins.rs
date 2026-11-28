//! Pins between the Rust side of recording (T10.3) and the files Android reads: the Kotlin
//! service and plugin, the R8 rules, the manifest and the window's capabilities. A name that
//! drifts on one side would fail only on the phone (an unlinked native method, a rejected start),
//! so each is parsed and compared here.

use std::collections::BTreeMap;
use std::path::PathBuf;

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
    let manifest = read("Cargo.toml");
    let lib = manifest
        .split("\n[lib]")
        .nth(1)
        .expect("[lib] section")
        .split("\n[")
        .next()
        .unwrap();
    let name = lib
        .lines()
        .find_map(|l| l.trim().strip_prefix("name = "))
        .expect("[lib] name")
        .trim_matches('"');
    assert_eq!(c["LIBRARY"], name);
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
            "android.permission.POST_NOTIFICATIONS",
            "android.permission.RECORD_AUDIO",
            "android.permission.WAKE_LOCK",
        ],
        "exactly these, and never INTERNET"
    );
    let services = elements(&manifest, "service");
    assert_eq!(services.len(), 1);
    let s = &services[0];
    assert_eq!(s["android:name"], ".CaptureService");
    assert_eq!(s["android:exported"], "false");
    assert_eq!(s["android:foregroundServiceType"], "microphone");
}

/// Whether a capability file names any permission of the recorder plugin.
fn names_recorder(capabilities: &str) -> bool {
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
            id.split(':').next() == Some(crate::recording::PLUGIN_NAME)
        })
}

#[test]
fn pins_the_window_cannot_reach_the_recorder_plugin() {
    // Tauri hands an unhandled `plugin:recorder|...` invoke from the web view to the Kotlin
    // plugin; the capability file is the only guard, so it must name no recorder permission.
    assert!(!names_recorder(&read("capabilities/default.json")));
    // The check sees one when it is there (both forms).
    assert!(names_recorder(
        r#"{"permissions": ["core:default", "recorder:default"]}"#
    ));
    assert!(names_recorder(
        r#"{"permissions": [{"identifier": "recorder:allow-start-recording"}]}"#
    ));
    assert!(!names_recorder(r#"{"permissions": ["recorders:default"]}"#));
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

#[test]
fn pins_the_service_applies_every_lifecycle_action_and_decides_nothing_itself() {
    let lifecycle = lifecycle();
    let service = service();
    let actions = sealed_cases(&lifecycle, "CaptureAction");
    assert_eq!(
        actions,
        ["StartReader", "StopReader", "Report", "SendStop", "Finish"]
    );
    // Each action is applied by exactly this line of the service's dispatch (a no-op arm would
    // pass a name check).
    let applied = [
        "is CaptureAction.SendStop -> context?.let { sendStop(it, action.session) }",
        "is CaptureAction.StartReader -> live?.startReader(action.session, action.rate)",
        "is CaptureAction.StopReader -> live?.stopReader(action.session)",
        "is CaptureAction.Report -> live?.report(action.session, action.code)",
        "is CaptureAction.Finish -> live?.finish()",
    ];
    for action in &actions {
        let line = applied
            .iter()
            .find(|l| l.starts_with(&format!("is CaptureAction.{action} ->")))
            .unwrap_or_else(|| panic!("no expected line for {action}"));
        assert!(
            service.lines().any(|l| l.trim() == *line),
            "the service applies {action} as `{line}`"
        );
    }
    let commands = sealed_cases(&lifecycle, "CaptureCommand");
    assert_eq!(commands.len(), 7, "{commands:?}");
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
