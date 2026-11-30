//! Background sync (T10.8vb): the Kotlin worker `BackgroundSync` against `background_jni.rs`,
//! `background_work` and `phone_sync::Background`, the activity that hands it the context, the R8
//! rule, the source manifest's two removals (WorkManager's foreground service and diagnostics
//! receiver), and that no other Kotlin names WorkManager and no Kotlin calls `schedule` or
//! `cancel` (Rust alone decides, so WorkManager's boot receiver, which reschedules the app's
//! enqueued work, has exactly this one unique work to reschedule).

use crate::background_work::{CANCEL_METHOD, SCHEDULE_METHOD, WORK_SIGNATURE};
use crate::phone_sync::Background;

use super::backup::merger_instructions;
use super::saf::{Declared, jvm_static_funs};
use super::{KOTLIN_DIR, elements, external_funs, int, kotlin_body, kotlin_consts, lib_name, read};

fn background_sync() -> String {
    read(&format!("{KOTLIN_DIR}/BackgroundSync.kt"))
}

/// The Kotlin declarations of the native functions, as background_jni.rs's docs write them.
const NATIVE_INIT: &str = "private external fun nativeInit(context: Context): Boolean";
const NATIVE_PASS: &str = "private external fun nativePass(dataDir: String, cacheDir: String): Int";

/// The JNI symbols of the two native functions.
const NATIVE_INIT_SYMBOL: &str = "Java_io_github_pitslug_earshot_BackgroundSync_nativeInit";
const NATIVE_PASS_SYMBOL: &str = "Java_io_github_pitslug_earshot_BackgroundSync_nativePass";

/// Every body of the worker, line by line.
const GLUE: [(&str, &[&str]); 4] = [
    (
        "override fun doWork(): Result {",
        &[
            "val code = try {",
            "System.loadLibrary(LIBRARY)",
            "KeystoreSecrets.nativeInit(applicationContext)",
            "nativeInit(applicationContext)",
            "nativePass(applicationContext.dataDir.absolutePath, applicationContext.cacheDir.absolutePath)",
            "} catch (e: Throwable) {",
            "RETRY",
            "}",
            "return if (code == RETRY) Result.retry() else Result.success()",
        ],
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
            "Log.e(LOG_TAG, \"background sync is unavailable: it could not be started\")",
            "}",
        ],
    ),
    (
        "fun schedule(context: Context) {",
        &[
            "val constraints = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()",
            "val request = PeriodicWorkRequest.Builder(BackgroundSync::class.java, MINUTES, TimeUnit.MINUTES).setConstraints(constraints).build()",
            "WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)",
        ],
    ),
    (
        "fun cancel(context: Context) {",
        &["WorkManager.getInstance(context).cancelUniqueWork(NAME)"],
    ),
];

/// The parameter lines of the Rust function `symbol` in `rust`, and whether it ends with
/// `ret`. Reads a one-line or a many-line signature.
fn rust_params<'a>(rust: &'a str, symbol: &str) -> (Vec<&'a str>, &'a str) {
    let from = &rust[rust.find(&format!("fn {symbol}<")).unwrap()..];
    let signature = &from[..from.find('{').unwrap()];
    let open = signature.find('(').unwrap();
    let close = signature.rfind(')').unwrap();
    let params = signature[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    (params, signature[close + 1..].trim())
}

#[test]
fn pins_background_sync_jni_names_and_signatures() {
    let kotlin = background_sync();
    let package = "io.github.pitslug.earshot";
    assert!(kotlin.lines().any(|l| l == format!("package {package}")));
    assert!(kotlin.lines().any(|l| l
        == "class BackgroundSync(context: Context, params: WorkerParameters) : Worker(context, params) {"));
    // Two native functions, static in the companion (so the JVM passes the class, as the Rust
    // entries take it), private, with background_jni.rs's documented declarations.
    assert!(
        external_funs(&kotlin).is_empty(),
        "no public native function"
    );
    let lines: Vec<&str> = kotlin.lines().map(str::trim).collect();
    let natives: Vec<&&str> = lines.iter().filter(|l| l.contains("external ")).collect();
    assert_eq!(natives, [&NATIVE_INIT, &NATIVE_PASS]);
    let mut funs = jvm_static_funs(&kotlin.replace("private external fun ", "external fun "));
    funs.sort_by(|a, b| a.name.cmp(&b.name));
    let declared = |name: &str, params: &[&str], signature: &str, external| Declared {
        name: name.to_owned(),
        params: params.iter().map(|p| (*p).to_owned()).collect(),
        signature: signature.to_owned(),
        external,
    };
    // The static functions Rust calls, by `background_work`'s names and signature.
    assert_eq!(
        funs,
        [
            declared(CANCEL_METHOD, &["context"], WORK_SIGNATURE, false),
            declared(
                "nativeInit",
                &["context"],
                "(Landroid/content/Context;)Z",
                true
            ),
            declared(
                "nativePass",
                &["dataDir", "cacheDir"],
                "(Ljava/lang/String;Ljava/lang/String;)I",
                true
            ),
            declared(SCHEDULE_METHOD, &["context"], WORK_SIGNATURE, false),
        ]
    );
    // The Rust entries: the doc names the declarations, they are the file's only exports, and
    // each takes the class then its arguments in order.
    let rust = read("src/background_jni.rs");
    for decl in [NATIVE_INIT, NATIVE_PASS] {
        assert!(
            rust.contains(&format!("//! @JvmStatic\n//! {decl}\n")),
            "{decl}"
        );
    }
    for (method, decl) in [
        (SCHEDULE_METHOD, "fun schedule(context: Context)"),
        (CANCEL_METHOD, "fun cancel(context: Context)"),
    ] {
        assert!(
            rust.contains(&format!("//! @JvmStatic\n//! {decl}\n")),
            "{method}"
        );
    }
    let mut exported: Vec<String> = rust
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    exported.sort();
    assert_eq!(exported, [NATIVE_INIT_SYMBOL, NATIVE_PASS_SYMBOL]);
    for (symbol, method) in [
        (NATIVE_INIT_SYMBOL, "nativeInit"),
        (NATIVE_PASS_SYMBOL, "nativePass"),
    ] {
        assert_eq!(
            symbol,
            format!("Java_{}_BackgroundSync_{method}", package.replace('.', "_"))
        );
    }
    assert_eq!(
        rust_params(&rust, NATIVE_PASS_SYMBOL),
        (
            vec![
                "mut env: JNIEnv<'local>",
                "_class: JClass<'local>",
                "data_dir: JString<'local>",
                "cache_dir: JString<'local>",
            ],
            "-> jint"
        )
    );
    assert_eq!(
        rust_params(&rust, NATIVE_INIT_SYMBOL),
        (
            vec![
                "mut env: JNIEnv<'local>",
                "class: JClass<'local>",
                "context: JObject<'local>",
            ],
            "-> jboolean"
        )
    );
    // The seam calls exactly the two static methods with the kept context, attached as a daemon.
    assert!(rust.contains("call(SCHEDULE_METHOD)"));
    assert!(rust.contains("call(CANCEL_METHOD)"));
    assert!(rust.contains("attach_current_thread_as_daemon()"));
    let compact: String = rust.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("WORK_SIGNATURE,&[JValue::Object(kept.context.as_obj())],"));
}

#[test]
fn pins_background_sync_constants() {
    let c = kotlin_consts(&background_sync());
    assert_eq!(c["LIBRARY"], lib_name());
    assert_eq!(c["LOG_TAG"], "earshot-sync");
    assert_eq!(c["NAME"], "earshot-background-sync");
    // About every 15 minutes: the platform's minimum interval for periodic work.
    assert_eq!(int(&c, "MINUTES"), 15);
    // The answer of `nativePass` that asks to run again, as Rust gives it; every other answer is
    // a success (Off included: the worker never cancels).
    assert_eq!(int(&c, "RETRY"), i64::from(Background::Retry.code()));
    assert_ne!(Background::Done.code(), Background::Retry.code());
    assert_ne!(Background::Off.code(), Background::Retry.code());
    assert_eq!(c.len(), 5, "{c:?}");
}

#[test]
fn pins_background_sync_is_glue_only() {
    // Every function, line by line: the worker hands the vault and this object the context, runs
    // the Rust pass on its own thread and maps the answer; scheduling is one unique periodic
    // work, KEEP, on a connected network; cancelling names only that work. A rule belongs in Rust
    // (`background_work`, `phone_shared::run_in_background`, `PhoneSync::pass_in_background`).
    let kotlin = background_sync();
    for (signature, expected) in GLUE {
        assert_eq!(
            kotlin_body(&kotlin, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // `schedule` and `cancel` are static (Rust calls them on the class).
    let lines: Vec<&str> = kotlin.lines().map(str::trim).collect();
    for f in [GLUE[2].0, GLUE[3].0] {
        let at = lines.iter().position(|l| *l == f).unwrap();
        assert_eq!(lines[at - 1], "@JvmStatic", "{f}");
    }
    // Nothing else is declared in the class or its companion: the pinned functions, the native
    // functions, the constants and the logged flag.
    let mut declared: Vec<&str> = kotlin
        .lines()
        .filter(|l| l.starts_with("  "))
        .map(str::trim)
        .filter(|l| {
            !l.starts_with("val ")
                && !l.starts_with('*')
                && !l.starts_with("/*")
                && ["fun ", "var ", "val ", "class ", "object ", "init "]
                    .iter()
                    .any(|k| l.starts_with(k) || l.contains(&format!(" {k}")))
        })
        .collect();
    // Plain `val`s are only the locals of the pinned bodies.
    let locals = GLUE
        .iter()
        .flat_map(|g| g.1.iter())
        .filter(|l| l.starts_with("val "))
        .count();
    assert_eq!(
        kotlin
            .lines()
            .filter(|l| l.trim().starts_with("val "))
            .count(),
        locals
    );
    let mut expected: Vec<&str> = GLUE.iter().map(|g| g.0).collect();
    expected.extend([
        "companion object {",
        NATIVE_INIT,
        NATIVE_PASS,
        "private var failureLogged = false",
        "private const val LIBRARY = \"earshot_android_lib\"",
        "private const val LOG_TAG = \"earshot-sync\"",
        "private const val NAME = \"earshot-background-sync\"",
        "private const val MINUTES = 15L",
        "private const val RETRY = 1",
    ]);
    declared.sort_unstable();
    expected.sort_unstable();
    assert_eq!(declared, expected);
    // The worker calls only the vault's init, this object's init and the pass, and never
    // schedules or cancels; only `start` logs, with fixed words.
    let work = kotlin_body(&kotlin, GLUE[0].0).join("\n");
    assert_eq!(work.matches("KeystoreSecrets.").count(), 1);
    assert_eq!(work.matches("nativeInit(").count(), 2);
    assert_eq!(work.matches("nativePass(").count(), 1);
    assert!(!work.contains("cancel") && !work.contains("schedule"));
    assert_eq!(kotlin.matches("Log.").count(), 1);
    // No foreground work, expedited work, exact alarm or exemption from battery optimisation.
    for word in [
        "setForeground",
        "ForegroundInfo",
        "setExpedited",
        "AlarmManager",
        "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS",
        "isIgnoringBatteryOptimizations",
    ] {
        assert!(!kotlin.contains(word), "{word}");
    }
}

#[test]
fn pins_the_activity_only_hands_background_sync_the_context() {
    let activity = read(&format!("{KOTLIN_DIR}/MainActivity.kt"));
    assert_eq!(
        kotlin_body(
            &activity,
            "override fun onCreate(savedInstanceState: Bundle?) {"
        )
        .last()
        .map(String::as_str),
        Some("BackgroundSync.start(this)")
    );
    assert!(!activity.contains("onStart"));
}

#[test]
fn pins_only_rust_schedules_and_only_background_sync_names_work_manager() {
    // WorkManager's boot receiver reschedules every enqueued work of the app: the app's Kotlin
    // enqueues exactly one unique work, in one place, cancels only that one, and no Kotlin calls
    // `schedule` or `cancel` (Rust does, `background_work`). Every Kotlin and Java file of every
    // source set, Tauri's generated classes included.
    fn jvm_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                jvm_files(&path, out);
            } else if path.extension().is_some_and(|x| x == "kt" || x == "java") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    jvm_files(&super::crate_dir().join("gen/android/app/src"), &mut files);
    let mut naming = Vec::new();
    let (mut enqueues, mut cancels) = (0, 0);
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        if text.contains("WorkManager") || text.contains("androidx.work") {
            naming.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
        for call in [
            format!("BackgroundSync.{SCHEDULE_METHOD}("),
            format!("BackgroundSync.{CANCEL_METHOD}("),
            format!("{SCHEDULE_METHOD}(applicationContext"),
            format!("{CANCEL_METHOD}(applicationContext"),
        ] {
            assert!(!text.contains(&call), "{} calls {call}", path.display());
        }
        if !path.components().any(|c| c.as_os_str() == "generated") {
            enqueues += text.matches(".enqueue").count();
            // Every WorkManager `cancel...Work...` call (not a field read such as `.cancelled`).
            cancels += text
                .match_indices(".cancel")
                .filter(|(at, _)| {
                    let id: String = text[at + 1..]
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric())
                        .collect();
                    id.contains("Work")
                })
                .count();
        }
    }
    assert!(files.len() >= 9, "{files:?}");
    assert_eq!(naming, ["BackgroundSync.kt"]);
    let kotlin = background_sync();
    assert_eq!(enqueues, 1);
    assert_eq!(
        kotlin.matches("enqueueUniquePeriodicWork(NAME, ").count(),
        1
    );
    assert_eq!(cancels, 1);
    assert_eq!(kotlin.matches("cancelUniqueWork(NAME)").count(), 1);
    assert!(!kotlin.contains("cancelAllWork"));
    assert!(!kotlin.contains("OneTimeWorkRequest"));
}

#[test]
fn pins_r8_keeps_the_workers_constructor_natives_and_static_calls() {
    let rules = read("gen/android/app/proguard-rules.pro");
    let lines: Vec<&str> = rules
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let at = lines
        .iter()
        .position(|l| *l == "-keep class io.github.pitslug.earshot.BackgroundSync {")
        .expect("keep rule");
    assert_eq!(
        &lines[at + 1..at + 6],
        [
            "public <init>(android.content.Context, androidx.work.WorkerParameters);".to_owned(),
            "native <methods>;".to_owned(),
            format!("public static void {SCHEDULE_METHOD}(android.content.Context);"),
            format!("public static void {CANCEL_METHOD}(android.content.Context);"),
            "}".to_owned(),
        ]
    );
}

#[test]
fn pins_the_manifest_removes_work_managers_foreground_service_and_diagnostics() {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    assert!(manifest.contains("xmlns:tools=\"http://schemas.android.com/tools\""));
    let removed = |kind: &str| -> Vec<Vec<(String, String)>> {
        elements(&manifest, kind)
            .into_iter()
            .filter(|s| s.contains_key("tools:node"))
            .map(|s| {
                s.into_iter()
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect()
            })
            .collect()
    };
    let one = |name: &str| {
        vec![vec![
            ("android:name".to_owned(), name.to_owned()),
            ("tools:node".to_owned(), "remove".to_owned()),
        ]]
    };
    assert_eq!(
        removed("service"),
        one("androidx.work.impl.foreground.SystemForegroundService")
    );
    assert_eq!(
        removed("receiver"),
        one("androidx.work.impl.diagnostics.DiagnosticsReceiver")
    );
    // These two are the manifest's only merger instructions.
    assert_eq!(merger_instructions(&manifest).len(), 2);
}
