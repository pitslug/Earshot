//! `cargo xtask android build` (T10.2a, PLAN D26, docs/android-build.md): the Android app's
//! release APK for `arm64-v8a`, through the Tauri CLI in `apps/android` (`tauri android build`),
//! which builds the front end, then `earshot-android` through Gradle's Rust task, then the APK.
//!
//! Tauri's dev-server proxy, the only code that calls its reqwest on Android, is compiled
//! exactly when `tauri/custom-protocol` is off (tauri's build.rs), whatever the profile.
//! `earshot-android` turns that feature on by default, and the net guard's allowance
//! ([`crate::net_guard::ALLOWED_BENEATH`]) rests on it. Gradle may
//! download its distribution (pinned by SHA-256 in `gradle-wrapper.properties`) and its
//! plugins and libraries from Google's Maven and Maven Central, for the build only.
//!
//! Windows needs Developer Mode on (or an administrator shell): the CLI symlinks the built
//! library into the Gradle project.
//!
//! After the build, the library that went into the APK must export every JNI entry point of
//! the Android adapter crates ([`JNI_SOURCES`]): a missing one would fail only on the phone (an
//! unlinked native method, or readings that silently stay unknown). The library is read out of
//! the APK just built ([`LIBRARY_ENTRY`]), the NDK's `llvm-readelf` lists its dynamic symbols
//! and [`missing_symbols`] compares.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::build::find_android_ndk;
use crate::proc::{run_in_job_with_timeout, run_with_timeout};

/// Deadline of one APK build: a cold one downloads Gradle and its plugins and compiles Tauri.
const APK_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Deadline of the symbol listing of the built library.
const READELF_TIMEOUT: Duration = Duration::from_secs(120);

/// The Rust sources (repo-relative) holding every JNI entry point the phone's library must
/// export: each `pub extern "system" fn Java_*` in them. A new Android adapter with JNI entry
/// points joins this list (`android_jni_sources_list_every_file_with_a_jni_entry_point`).
pub const JNI_SOURCES: [&str; 3] = [
    "crates/earshot-capture-android/src/android.rs",
    "crates/earshot-device-android/src/android.rs",
    "crates/earshot-vault-android/src/android.rs",
];

/// The APK entry of the app's Rust library.
pub const LIBRARY_ENTRY: &str = "lib/arm64-v8a/libearshot_android_lib.so";

/// The most bytes [`LIBRARY_ENTRY`] may hold before the check refuses to read it (the release
/// library is tens of MB).
const LIBRARY_MAX_BYTES: u64 = 512 << 20;

/// Where the check writes the library it read out of the APK, for `llvm-readelf`.
#[must_use]
pub fn extracted_library_path(root: &Path) -> PathBuf {
    root.join(r"target\xtask-android\libearshot_android_lib.so")
}

/// The JNI entry points a Rust source exports: the names of its `pub extern "system" fn Java_*`.
#[must_use]
pub fn jni_exports(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .filter(|l| l.starts_with("Java_"))
        .map(|l| l[..l.find(['<', '(']).unwrap_or(l.len())].trim().to_owned())
        .collect()
}

/// Every function a Rust source names `Java_*` or `JNI_OnLoad`, however it is spelled: any `fn`
/// token followed by such a name, comments included. Decides which sources must be in
/// [`JNI_SOURCES`], and must equal [`jni_exports`] for each of them.
#[must_use]
pub fn jni_tokens(source: &str) -> Vec<String> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("fn") {
        let before = rest[..at].chars().next_back();
        let after = &rest[at + 2..];
        rest = after;
        if before.is_some_and(ident) || !after.starts_with(char::is_whitespace) {
            continue;
        }
        let name: String = after
            .trim_start()
            .chars()
            .take_while(|&c| ident(c))
            .collect();
        if name.starts_with("Java_") || name == "JNI_OnLoad" {
            out.push(name);
        }
    }
    out
}

/// The functions an ELF library defines and exports, from `llvm-readelf --dyn-symbols` output:
/// rows of type `FUNC`, binding `GLOBAL` or `WEAK`, with a section (not `UND`), the name
/// without its `@version`.
#[must_use]
pub fn defined_dynamic_symbols(readelf: &str) -> BTreeSet<String> {
    readelf
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let numbered = f
                .first()
                .and_then(|n| n.strip_suffix(':'))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            if !numbered || f.len() < 8 {
                return None;
            }
            let exported = f[3] == "FUNC" && matches!(f[4], "GLOBAL" | "WEAK") && f[6] != "UND";
            exported.then(|| f[7].split('@').next().unwrap_or_default().to_owned())
        })
        .collect()
}

/// The names in `expected` that `defined` lacks, in order.
#[must_use]
pub fn missing_symbols(expected: &[String], defined: &BTreeSet<String>) -> Vec<String> {
    expected
        .iter()
        .filter(|name| !defined.contains(*name))
        .cloned()
        .collect()
}

/// Checks the library in the APK just built ([`LIBRARY_ENTRY`] of `apk`) exports every JNI
/// entry point of [`JNI_SOURCES`]; returns how many were checked.
///
/// # Errors
/// A source with no entry point, or one naming a `Java_` function or `JNI_OnLoad` the strict
/// reader does not read; no library entry in the APK (or an unreadable one); no or unreadable
/// `llvm-readelf` output; or any entry point missing.
pub fn check_jni_exports(root: &Path, ndk: &Path, apk: &Path) -> Result<usize> {
    let mut expected = Vec::new();
    for rel in JNI_SOURCES {
        let path = root.join(rel);
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let names = jni_exports(&text);
        if names.is_empty() {
            bail!("{} has no JNI entry point", path.display());
        }
        if jni_tokens(&text) != names {
            bail!(
                "{} names a JNI function the check cannot read: write each as \
                 `pub extern \"system\" fn Java_...` on one line",
                path.display()
            );
        }
        expected.extend(names);
    }
    let file = std::fs::File::open(apk).with_context(|| format!("open {}", apk.display()))?;
    let bytes = crate::archive::read_zip_entry(
        std::io::BufReader::new(file),
        LIBRARY_ENTRY,
        LIBRARY_MAX_BYTES,
    )
    .with_context(|| format!("read the library out of {}", apk.display()))?;
    let lib = extracted_library_path(root);
    if let Some(dir) = lib.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::write(&lib, &bytes).with_context(|| format!("write {}", lib.display()))?;
    let readelf = ndk.join(r"toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe");
    let mut cmd = std::process::Command::new(&readelf);
    cmd.arg("--dyn-symbols").arg(&lib);
    let out = run_with_timeout(&mut cmd, READELF_TIMEOUT)
        .with_context(|| format!("{} could not run", readelf.display()))?;
    out.require_complete("llvm-readelf")?;
    if !out.success || !out.stdout.contains("Symbol table '.dynsym'") {
        bail!("llvm-readelf listed no dynamic symbols: {}", out.describe());
    }
    let missing = missing_symbols(&expected, &defined_dynamic_symbols(&out.stdout));
    if !missing.is_empty() {
        bail!(
            "{LIBRARY_ENTRY} in {} does not export these JNI entry points: {}",
            apk.display(),
            missing.join(", ")
        );
    }
    Ok(expected.len())
}

/// The pnpm arguments of the release APK build.
#[must_use]
pub fn apk_build_args() -> Vec<&'static str> {
    vec![
        "--filter",
        "@earshot/android",
        "tauri",
        "android",
        "build",
        "--apk",
        "--target",
        "aarch64",
        "--ci",
    ]
}

/// Where Gradle writes the release APK of the Android app (`apps/android`, unsigned).
#[must_use]
pub fn apk_path(root: &Path) -> PathBuf {
    root.join(
        r"apps\android\src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release-unsigned.apk",
    )
}

/// The folder `ANDROID_NDK_HOME`, `ANDROID_NDK_ROOT` or `NDK_HOME` names, else the newest NDK
/// in the SDK.
fn ndk() -> Option<PathBuf> {
    ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT", "NDK_HOME"]
        .into_iter()
        .find_map(|v| find_android_ndk(std::env::var_os(v), None))
        .or_else(|| {
            let sdk =
                std::env::var_os("ANDROID_HOME").or_else(|| std::env::var_os("ANDROID_SDK_ROOT"));
            find_android_ndk(None, sdk)
        })
}

/// Builds the release APK and returns its path.
///
/// # Errors
/// A missing SDK, NDK or Java, a failed build, or no APK where Gradle writes it.
pub fn build(root: &Path) -> Result<PathBuf> {
    if std::env::var_os("ANDROID_HOME").is_none() && std::env::var_os("ANDROID_SDK_ROOT").is_none()
    {
        bail!("ANDROID_HOME is not set (GATE-05; `cargo xtask doctor` checks it)");
    }
    if std::env::var_os("JAVA_HOME").is_none() {
        bail!(
            r"JAVA_HOME is not set: Android Studio's runtime is C:\Program Files\Android\Android Studio\jbr"
        );
    }
    let ndk = ndk().context("no Android NDK (GATE-05; `cargo xtask doctor` checks it)")?;
    let apk = apk_path(root);
    if apk.exists() {
        std::fs::remove_file(&apk).with_context(|| format!("remove the old {}", apk.display()))?;
    }
    let args = apk_build_args();
    let mut cmd = crate::ui::pnpm_command(root, &args);
    // The Tauri CLI and cargo-ndk read either name.
    cmd.env("NDK_HOME", &ndk).env("ANDROID_NDK_HOME", &ndk);
    eprintln!("xtask android: pnpm {}", args.join(" "));
    let out = run_in_job_with_timeout(&mut cmd, APK_TIMEOUT)
        .context("the APK build could not start or did not finish within the deadline")?;
    if !out.success {
        let hint = if out.stderr.contains("symbolic link") || out.stdout.contains("symbolic link") {
            "Windows refused the CLI's symlink: turn on Developer Mode (Settings, System, Advanced, \
             For developers).\n"
        } else {
            ""
        };
        bail!("the APK build failed: {hint}{}", out.describe());
    }
    if !apk.is_file() {
        bail!("the build passed but left no APK at {}", apk.display());
    }
    let checked = check_jni_exports(root, &ndk, &apk)?;
    eprintln!("xtask android: the library exports all {checked} JNI entry points");
    eprintln!("xtask android: ok, {}", apk.display());
    Ok(apk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_build_is_a_release_apk_for_arm64_only() {
        let args = apk_build_args();
        assert_eq!(
            args[..5],
            ["--filter", "@earshot/android", "tauri", "android", "build"]
        );
        assert!(args.windows(2).any(|w| w == ["--target", "aarch64"]));
        assert!(args.contains(&"--apk"));
        // A release APK; whether Tauri's dev proxy is compiled is the crate's default feature
        // (`android_crate_builds_without_tauris_dev_proxy_by_default`), not the profile.
        assert!(!args.iter().any(|a| *a == "--debug" || *a == "-d"));
        assert!(
            apk_path(Path::new(r"C:\repo"))
                .ends_with(r"release\app-universal-release-unsigned.apk")
        );
    }

    #[test]
    fn android_crate_builds_without_tauris_dev_proxy_by_default() {
        // PLAN D26: Tauri compiles its dev-server proxy (its only reqwest caller on Android)
        // exactly when `tauri/custom-protocol` is off, so the net guard's allowance holds only
        // while every default build of the crate turns it on.
        let file = crate::repo_root().join(r"apps\android\src-tauri\Cargo.toml");
        let manifest: toml::Table = std::fs::read_to_string(&file).unwrap().parse().unwrap();
        let features = manifest["features"].as_table().expect("[features]");
        let list = |name: &str| -> Vec<String> {
            features[name]
                .as_array()
                .unwrap_or_else(|| panic!("feature {name}"))
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(list("custom-protocol"), ["tauri/custom-protocol"]);
        assert!(list("default").contains(&"custom-protocol".to_owned()));
        assert_eq!(
            manifest["package"]["name"].as_str(),
            Some("earshot-android")
        );
    }

    #[test]
    fn android_release_manifest_asks_for_no_internet() {
        let main = crate::repo_root()
            .join(r"apps\android\src-tauri\gen\android\app\src\main\AndroidManifest.xml");
        let text = std::fs::read_to_string(&main).unwrap();
        assert!(text.contains("<application"), "{}", main.display());
        assert!(
            !text.contains("<uses-permission android:name=\"android.permission.INTERNET\""),
            "{} asks for INTERNET in every build",
            main.display()
        );
        // Debug builds keep it, for the dev server.
        let debug = crate::repo_root()
            .join(r"apps\android\src-tauri\gen\android\app\src\debug\AndroidManifest.xml");
        assert!(
            std::fs::read_to_string(&debug)
                .unwrap()
                .contains("android.permission.INTERNET")
        );
    }

    const READELF: &str = "
Symbol table '.dynsym' contains 7 entries:
   Num:    Value          Size Type    Bind   Vis       Ndx Name
     0: 0000000000000000     0 NOTYPE  LOCAL  DEFAULT   UND
     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT   UND __cxa_finalize@LIBC
     2: 00000000001234a0   120 FUNC    GLOBAL DEFAULT    12 Java_a_B_kept
     3: 00000000001234f0    64 FUNC    WEAK   DEFAULT    12 Java_a_B_weak@@V1
     4: 0000000000000000     0 FUNC    GLOBAL DEFAULT   UND Java_a_B_imported
     5: 0000000000123600     8 OBJECT  GLOBAL DEFAULT    20 Java_a_B_data
     6: 0000000000123700    16 FUNC    LOCAL  DEFAULT    12 Java_a_B_local
";

    #[test]
    fn android_symbols_reads_only_defined_exported_functions() {
        let defined = defined_dynamic_symbols(READELF);
        assert_eq!(
            defined.into_iter().collect::<Vec<_>>(),
            ["Java_a_B_kept", "Java_a_B_weak"]
        );
        // Banner and header lines are not rows.
        assert!(defined_dynamic_symbols("Symbol table '.dynsym' contains 0 entries:").is_empty());
    }

    #[test]
    fn android_symbols_names_every_missing_entry_point() {
        let defined = defined_dynamic_symbols(READELF);
        let expected = [
            "Java_a_B_kept",
            "Java_a_B_imported",
            "Java_a_B_weak",
            "Java_a_B_local",
            "Java_a_B_data",
        ]
        .map(str::to_owned);
        assert_eq!(
            missing_symbols(&expected, &defined),
            ["Java_a_B_imported", "Java_a_B_local", "Java_a_B_data"]
        );
        assert!(missing_symbols(&expected[..1], &defined).is_empty());
    }

    #[test]
    fn android_jni_exports_reads_the_entry_point_names() {
        let source = "#[unsafe(no_mangle)]\n\
            pub extern \"system\" fn Java_a_B_one<'local>(env: JNIEnv<'local>) {}\n\
            \x20   pub extern \"system\" fn Java_a_B_two(env: JNIEnv) -> jboolean {\n\
            pub extern \"system\" fn not_jni() {}\n\
            // pub extern \"system\" fn Java_a_B_comment() {}\n";
        assert_eq!(jni_exports(source), ["Java_a_B_one", "Java_a_B_two"]);
    }

    #[test]
    fn android_jni_tokens_find_every_spelling_the_strict_reader_misses() {
        let source = "pub extern \"system\" fn Java_a_B_one<'l>() {}\n\
            pub extern \"C\" fn Java_a_B_c_abi() {}\n\
            pub extern \"system\"\n    fn Java_a_B_split() {}\n\
            extern \"system\" fn Java_a_B_private() {}\n\
            pub unsafe extern \"system\" fn JNI_OnLoad() {}\n\
            // fn Java_a_B_comment()\n\
            fn helper_fn_Java_not() {}\n\
            let x = cfn Java_no;\n";
        assert_eq!(
            jni_tokens(source),
            [
                "Java_a_B_one",
                "Java_a_B_c_abi",
                "Java_a_B_split",
                "Java_a_B_private",
                "JNI_OnLoad",
                "Java_a_B_comment",
            ]
        );
        // The strict reader reads only the first, so a file like this fails the check.
        assert_eq!(jni_exports(source), ["Java_a_B_one"]);
        assert_ne!(jni_tokens(source), jni_exports(source));
    }

    #[test]
    fn android_jni_sources_list_every_file_with_a_jni_entry_point() {
        let root = crate::repo_root();
        let mut found = Vec::new();
        let mut stack = vec![
            root.join("crates"),
            root.join(r"apps\android\src-tauri\src"),
        ];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if name != "target" && !path.join("CACHEDIR.TAG").exists() {
                        stack.push(path);
                    }
                } else if name.ends_with(".rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let tokens = jni_tokens(&text);
                    if !tokens.is_empty() {
                        let rel = path.strip_prefix(&root).unwrap();
                        // Every spelling the loose scan finds is one the strict reader reads.
                        assert_eq!(jni_exports(&text), tokens, "{}", rel.display());
                        found.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        found.sort();
        let mut listed = JNI_SOURCES.map(str::to_owned).to_vec();
        listed.sort();
        assert_eq!(found, listed);
        // T10.3's two entry points, T10.4e's one and T10.5bb's one.
        let count: usize = JNI_SOURCES
            .iter()
            .map(|rel| jni_exports(&std::fs::read_to_string(root.join(rel)).unwrap()).len())
            .sum();
        assert_eq!(count, 4);
    }

    #[test]
    fn android_gradle_wrapper_is_pinned_by_sha256() {
        let file = crate::repo_root()
            .join(r"apps\android\src-tauri\gen\android\gradle\wrapper\gradle-wrapper.properties");
        let text = std::fs::read_to_string(&file).unwrap();
        let sum = text
            .lines()
            .find_map(|l| l.strip_prefix("distributionSha256Sum="))
            .unwrap_or_else(|| panic!("{} has no distributionSha256Sum", file.display()));
        assert_eq!(sum.len(), 64, "{sum}");
        assert!(sum.bytes().all(|b| b.is_ascii_hexdigit()), "{sum}");
        assert!(
            text.contains("distributionUrl=https\\://services.gradle.org/distributions/"),
            "{text}"
        );
    }
}
