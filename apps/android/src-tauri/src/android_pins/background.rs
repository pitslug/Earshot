//! Background sync (T10.8vb): the Kotlin worker `BackgroundSync` against `background_jni.rs`
//! and `phone_sync::Background`, the activity that schedules it, the R8 rule, the source
//! manifest's removal of WorkManager's foreground service, and that no other Kotlin names
//! WorkManager (so WorkManager's boot receiver, which reschedules the app's enqueued work, has
//! exactly this one unique work to reschedule).

use crate::phone_sync::Background;

use super::saf::{Declared, jvm_static_funs};
use super::{KOTLIN_DIR, elements, external_funs, int, kotlin_body, kotlin_consts, lib_name, read};

fn background_sync() -> String {
    read(&format!("{KOTLIN_DIR}/BackgroundSync.kt"))
}

/// The Kotlin declaration of the native pass, as background_jni.rs's docs write it.
const NATIVE_PASS: &str = "private external fun nativePass(dataDir: String, cacheDir: String): Int";

/// The JNI symbol of `BackgroundSync.nativePass`.
const NATIVE_PASS_SYMBOL: &str = "Java_io_github_pitslug_earshot_BackgroundSync_nativePass";

/// Every body of the worker, line by line.
const GLUE: [(&str, &[&str]); 3] = [
    (
        "override fun doWork(): Result {",
        &[
            "val code = try {",
            "System.loadLibrary(LIBRARY)",
            "KeystoreSecrets.nativeInit(applicationContext)",
            "nativePass(applicationContext.dataDir.absolutePath, applicationContext.cacheDir.absolutePath)",
            "} catch (e: Throwable) {",
            "RETRY",
            "}",
            "return when (code) {",
            "DONE -> Result.success()",
            "OFF -> {",
            "cancel(applicationContext)",
            "Result.success()",
            "}",
            "else -> Result.retry()",
            "}",
        ],
    ),
    (
        "fun schedule(context: Context) {",
        &[
            "try {",
            "val constraints = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()",
            "val request = PeriodicWorkRequest.Builder(BackgroundSync::class.java, MINUTES, TimeUnit.MINUTES).setConstraints(constraints).build()",
            "WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)",
            "} catch (e: Throwable) {",
            "Log.e(LOG_TAG, \"background sync could not be scheduled\")",
            "}",
        ],
    ),
    (
        "fun cancel(context: Context) {",
        &["WorkManager.getInstance(context).cancelUniqueWork(NAME)"],
    ),
];

#[test]
fn pins_background_sync_jni_name_and_signature() {
    let kotlin = background_sync();
    let package = "io.github.pitslug.earshot";
    assert!(kotlin.lines().any(|l| l == format!("package {package}")));
    assert!(kotlin.lines().any(|l| l
        == "class BackgroundSync(context: Context, params: WorkerParameters) : Worker(context, params) {"));
    // One native function, static in the companion (so the JVM passes the class, as the Rust
    // entry takes it), private, with background_jni.rs's documented declaration.
    assert!(
        external_funs(&kotlin).is_empty(),
        "no public native function"
    );
    let lines: Vec<&str> = kotlin.lines().map(str::trim).collect();
    let natives: Vec<&&str> = lines.iter().filter(|l| l.contains("external ")).collect();
    assert_eq!(natives, [&NATIVE_PASS]);
    let at = lines
        .iter()
        .position(|l| *l == NATIVE_PASS)
        .expect("nativePass");
    assert_eq!(lines[at - 1], "@JvmStatic");
    let funs = jvm_static_funs(&kotlin.replace("private external fun ", "external fun "));
    assert_eq!(
        funs,
        [Declared {
            name: "nativePass".to_owned(),
            params: vec!["dataDir".to_owned(), "cacheDir".to_owned()],
            signature: "(Ljava/lang/String;Ljava/lang/String;)I".to_owned(),
            external: true,
        }]
    );
    // The Rust entry: its doc names the same declaration, it is the only export of its file,
    // and it takes the class and two strings in that order and answers an int.
    let rust = read("src/background_jni.rs");
    assert!(rust.contains(&format!("//! @JvmStatic\n//! {NATIVE_PASS}\n")));
    let exported: Vec<String> = rust
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    assert_eq!(exported, [NATIVE_PASS_SYMBOL]);
    assert_eq!(
        NATIVE_PASS_SYMBOL,
        format!(
            "Java_{}_BackgroundSync_nativePass",
            package.replace('.', "_")
        )
    );
    let signature = &rust[rust.find(NATIVE_PASS_SYMBOL).unwrap()..];
    let signature = &signature[..signature.find('{').unwrap()];
    let params: Vec<&str> = signature
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with(','))
        .collect();
    assert_eq!(
        params,
        [
            "mut env: JNIEnv<'local>,",
            "_class: JClass<'local>,",
            "data_dir: JString<'local>,",
            "cache_dir: JString<'local>,",
        ]
    );
    assert!(signature.trim_end().ends_with(") -> jint"));
}

#[test]
fn pins_background_sync_constants() {
    let c = kotlin_consts(&background_sync());
    assert_eq!(c["LIBRARY"], lib_name());
    assert_eq!(c["LOG_TAG"], "earshot-sync");
    assert_eq!(c["NAME"], "earshot-background-sync");
    // About every 15 minutes: the platform's minimum interval for periodic work.
    assert_eq!(int(&c, "MINUTES"), 15);
    // The answers of `nativePass`, as Rust gives them.
    assert_eq!(int(&c, "DONE"), i64::from(Background::Done.code()));
    assert_eq!(int(&c, "RETRY"), i64::from(Background::Retry.code()));
    assert_eq!(int(&c, "OFF"), i64::from(Background::Off.code()));
    assert_eq!(c.len(), 7, "{c:?}");
}

#[test]
fn pins_background_sync_is_glue_only() {
    // Every function, line by line: the worker hands the vault its context, runs the Rust pass on
    // its own thread and maps the answer; scheduling is one unique periodic work, KEEP, on a
    // connected network; cancelling names only that work. A rule belongs in Rust
    // (`phone_shared::run_in_background`, `PhoneSync::pass_in_background`).
    let kotlin = background_sync();
    for (signature, expected) in GLUE {
        assert_eq!(
            kotlin_body(&kotlin, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // Nothing else is declared in the class or its companion: the pinned functions, the native
    // pass and the constants.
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
        NATIVE_PASS,
        "private const val LIBRARY = \"earshot_android_lib\"",
        "private const val LOG_TAG = \"earshot-sync\"",
        "private const val NAME = \"earshot-background-sync\"",
        "private const val MINUTES = 15L",
        "private const val DONE = 0",
        "private const val RETRY = 1",
        "private const val OFF = 2",
    ]);
    declared.sort_unstable();
    expected.sort_unstable();
    assert_eq!(declared, expected);
    // The worker calls only the vault's init and the pass (besides loading the library and the
    // work's own result and cancel), and logs only the fixed scheduling failure.
    let work = kotlin_body(&kotlin, GLUE[0].0).join("\n");
    assert_eq!(work.matches("KeystoreSecrets.").count(), 1);
    assert_eq!(work.matches("nativePass(").count(), 1);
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
fn pins_the_activity_schedules_background_sync_at_each_start() {
    let activity = read(&format!("{KOTLIN_DIR}/MainActivity.kt"));
    assert_eq!(
        kotlin_body(&activity, "override fun onStart() {"),
        ["super.onStart()", "BackgroundSync.schedule(this)"]
    );
}

#[test]
fn pins_only_background_sync_names_work_manager() {
    // WorkManager's boot receiver reschedules every enqueued work of the app: the app's Kotlin
    // enqueues exactly one unique work, in one place, and cancels only that one.
    // Every Kotlin and Java file of every source set, Tauri's generated classes included.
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
    // One call of a `cancel...` method in the app's own Kotlin: `cancel(context)`'s
    // `cancelUniqueWork(NAME)`.
    assert_eq!(cancels, 1);
    assert_eq!(kotlin.matches("cancelUniqueWork(NAME)").count(), 1);
    assert!(!kotlin.contains("cancelAllWork"));
    assert!(!kotlin.contains("OneTimeWorkRequest"));
}

#[test]
fn pins_r8_keeps_the_workers_constructor_and_native_pass() {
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
        &lines[at + 1..at + 4],
        [
            "public <init>(android.content.Context, androidx.work.WorkerParameters);",
            "native <methods>;",
            "}",
        ]
    );
}

#[test]
fn pins_the_manifest_removes_work_managers_foreground_service() {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    assert!(manifest.contains("xmlns:tools=\"http://schemas.android.com/tools\""));
    let removed: Vec<_> = elements(&manifest, "service")
        .into_iter()
        .filter(|s| s.get("tools:node") == Some(&"remove"))
        .collect();
    assert_eq!(removed.len(), 1);
    assert_eq!(
        removed[0]["android:name"],
        "androidx.work.impl.foreground.SystemForegroundService"
    );
    assert_eq!(removed[0].len(), 2, "{:?}", removed[0]);
    // The only merger instruction of the manifest.
    assert_eq!(manifest.matches("tools:").count(), 1);
}
