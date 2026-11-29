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
//!
//! `cargo xtask android clippy` (T10.4l, [`clippy`]) lints the Android-only Rust
//! ([`CLIPPY_PACKAGES`]) and the non-Windows Rust of the crates that build for Android
//! ([`NON_WINDOWS_PACKAGES`], T10.6g) through cargo-ndk with the same native environment and target folder,
//! in the dev profile, so it leaves the APK's release build as it was.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::proc::{CmdOutput, run_in_job_with_timeout, run_with_timeout};

pub mod notices;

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

/// The largest APK entry [`apk_path_findings`] reads (the app's library is the largest, about a
/// hundred megabytes); a larger one fails the scan rather than going unread.
const PATH_SCAN_MAX_BYTES: u64 = 1 << 30;

/// The name a finding in the APK file's own bytes is reported under.
pub const RAW_BYTES_FINDING: &str = "(the APK file's own bytes)";
/// The name a finding in the APK's entry names is reported under.
pub const ENTRY_NAMES_FINDING: &str = "(the APK's entry names)";

/// The APK at `apk` scanned for the build machine's paths and user names by the install's rule
/// ([`crate::bundle::paths::scan_bytes`]: UTF-8 and UTF-16, any case, Earshot's own copyright
/// line the one allowed sentence), T10.6f: every entry decompressed (native libraries, dex,
/// resources, assets, the manifest), each finding named by its entry; the entry names together
/// ([`ENTRY_NAMES_FINDING`]); and the file's own bytes as they are, which covers the zip's
/// headers, comment and anything between its entries ([`RAW_BYTES_FINDING`]; a path in a stored
/// entry is found there too). Returns how many entries were scanned and the findings.
///
/// This is the unsigned APK Gradle writes. Signing comes later and adds bytes this does not see
/// (the APK signing block, and with v1 signing `META-INF/<ALIAS>.SF`, `.RSA` and the like, which
/// can carry the certificate's names): a signed file needs its own scan before it leaves the
/// owner's devices.
///
/// # Errors
/// An archive that cannot be opened or read, or an entry [`crate::archive::each_zip_entry`]
/// refuses (one over [`PATH_SCAN_MAX_BYTES`] included): nothing goes unscanned.
pub fn apk_path_findings(
    apk: &Path,
    needles: &crate::bundle::paths::Needles,
) -> Result<(usize, Vec<crate::bundle::paths::Finding>)> {
    let raw = std::fs::read(apk).with_context(|| format!("read {}", apk.display()))?;
    let mut findings = Vec::new();
    let mut names = String::new();
    let scanned = crate::archive::each_zip_entry(
        std::io::Cursor::new(&raw),
        PATH_SCAN_MAX_BYTES,
        |name, bytes| {
            names.push_str(name);
            names.push('\n');
            findings.extend(crate::bundle::paths::scan_bytes(
                Path::new(name),
                bytes,
                needles,
            ));
            Ok(())
        },
    )
    .with_context(|| format!("scan {} for build-machine paths", apk.display()))?;
    findings.extend(crate::bundle::paths::scan_bytes(
        Path::new(ENTRY_NAMES_FINDING),
        names.as_bytes(),
        needles,
    ));
    findings.extend(crate::bundle::paths::scan_bytes(
        Path::new(RAW_BYTES_FINDING),
        &raw,
        needles,
    ));
    Ok((scanned, findings))
}

/// What to do when a finding is in one of llama.cpp's libraries: they come from a CMake build
/// that never configures again, so a flag change in [`crate::build::ANDROID_C_FLAGS`] reaches
/// them only after a clean.
pub const LLAMA_FINDING_REMEDY: &str = "llama.cpp's libraries keep the flags of their first \
    configure: run `cargo clean --release --target aarch64-linux-android -p llama-cpp-sys-2` \
    (with the APK build's target folder) and build again";

/// [`apk_path_findings`] as a verdict: the number of entries scanned, or an error naming each
/// place that names the build machine and what it named, quoted as `bundle-check` quotes it,
/// with [`LLAMA_FINDING_REMEDY`] when a llama.cpp library is among them.
///
/// # Errors
/// As [`apk_path_findings`]; an archive with no entries; any finding.
pub fn check_apk_paths(apk: &Path, needles: &crate::bundle::paths::Needles) -> Result<usize> {
    let (scanned, findings) = apk_path_findings(apk, needles)?;
    ensure!(scanned > 0, "{} holds no entries to scan", apk.display());
    if !findings.is_empty() {
        let llama = findings.iter().any(|f| {
            crate::llama_dlls::ANDROID_REQUIRED
                .iter()
                .any(|lib| f.file == Path::new(&apk_entry(lib)))
        });
        bail!(
            "{} names the build machine in {} findings over its {scanned} entries, their names \
             and its own bytes (T10.6f): {}{}",
            apk.display(),
            findings.len(),
            crate::bundle::paths::describe(&findings),
            if llama {
                format!("; {LLAMA_FINDING_REMEDY}")
            } else {
                String::new()
            }
        );
    }
    Ok(scanned)
}

/// xtask's own manifest of the APK's build inputs from outside `models/manifest.toml` (T10.4f:
/// Maven Central, never a host of the manifest the app embeds), relative to the repo root.
pub const BUILD_MANIFEST: &str = "xtask/android-build.toml";
/// The artefact of [`BUILD_MANIFEST`] holding ONNX Runtime for Android.
pub const ORT_ARTEFACT: &str = "onnxruntime-android";
/// The set, in both manifests, of what the APK carries: [`ORT_ARTEFACT`] in [`BUILD_MANIFEST`],
/// [`NOTICES_ARTEFACT`] in `models/manifest.toml`.
pub const ORT_SET: &str = "android";
/// The member of [`ORT_ARTEFACT`] the APK carries (earshot-onnx's `ORT_ANDROID_LIB` below the
/// extraction folder, both pinned to the manifest by tests).
pub const ORT_MEMBER: &str = "jni/arm64-v8a/libonnxruntime.so";
/// The artefact whose members are ONNX Runtime 1.31.0's licence and third-party notices, as
/// Microsoft's GitHub release of that version ships them (the AAR holds neither).
pub const NOTICES_ARTEFACT: &str = "onnxruntime-win-x64";
/// The members of [`NOTICES_ARTEFACT`] the APK carries, with their APK entries
/// ([`NOTICES_DIR`]).
pub const NOTICES: [(&str, &str); 2] = [
    (
        "onnxruntime-win-x64-1.31.0/LICENSE",
        "assets/licences/onnxruntime/LICENSE",
    ),
    (
        "onnxruntime-win-x64-1.31.0/ThirdPartyNotices.txt",
        "assets/licences/onnxruntime/ThirdPartyNotices.txt",
    ),
];
/// The APK folder of carried notices: everything under it is ours, and exactly [`NOTICES`] and
/// the APK's own third-party notices ([`notices::NOTICES_ENTRY`], T10.6d).
pub const NOTICES_DIR: &str = "assets/licences/";
/// The APK folder of the arm64-v8a libraries.
pub const LIB_DIR: &str = "lib/arm64-v8a/";
/// The NDK's C++ runtime, which whisper.cpp and llama.cpp link (`c++_shared`).
pub const LIBCXX: &str = "libc++_shared.so";

/// The most bytes one carried file may hold before the check refuses to read it out of the APK
/// (ONNX Runtime's library is about 34 MB).
const CARRIED_MAX_BYTES: u64 = 256 << 20;

/// Deadline of one `llvm-nm` listing.
const NM_TIMEOUT: Duration = Duration::from_secs(120);

/// The Gradle project's `src/main` folder: `jniLibs/<abi>` and `assets` below it are packed
/// into the APK as `lib/<abi>` and `assets`.
#[must_use]
pub fn gradle_main_dir(root: &Path) -> PathBuf {
    root.join(r"apps\android\src-tauri\gen\android\app\src\main")
}

/// The Gradle project's folder of prebuilt arm64-v8a libraries, packed into the APK beside the
/// app's own library (which the Tauri CLI links there). Its `.so` files are ignored by git.
#[must_use]
pub fn jni_libs_dir(root: &Path) -> PathBuf {
    gradle_main_dir(root).join(r"jniLibs\arm64-v8a")
}

/// Where the APK entry `entry` is placed below `main` ([`gradle_main_dir`]): `lib/<abi>/<n>`
/// in `jniLibs/<abi>/<n>`, anything else (`assets/...`) at its own path.
#[must_use]
pub fn placed_path(main: &Path, entry: &str) -> PathBuf {
    let rel = entry
        .strip_prefix("lib/")
        .map_or_else(|| entry.to_owned(), |rest| format!("jniLibs/{rest}"));
    rel.split('/')
        .fold(main.to_path_buf(), |p, part| p.join(part))
}

/// The APK entry of the arm64-v8a library `name`.
#[must_use]
pub fn apk_entry(name: &str) -> String {
    format!("{LIB_DIR}{name}")
}

/// One file the APK carries beside the app's own library: its APK entry, where it is copied
/// from and the SHA-256 it must have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    /// Its entry in the APK (`lib/arm64-v8a/<name>` or `assets/licences/...`).
    pub entry: String,
    /// The file it is copied from.
    pub source: PathBuf,
    /// Lower-case hex SHA-256 of its bytes.
    pub sha256: String,
}

/// The names of the libraries every APK carries beside the app's own (T10.4f), sorted: ONNX
/// Runtime, llama.cpp's `.so` set and the NDK's C++ runtime.
#[must_use]
pub fn carried_names() -> Vec<&'static str> {
    let mut names = vec!["libonnxruntime.so", LIBCXX];
    names.extend(crate::llama_dlls::ANDROID_REQUIRED);
    names.sort_unstable();
    names
}

/// Every APK entry under `lib/` and [`NOTICES_DIR`] an APK must hold, and nothing else there,
/// sorted: the app's library, [`carried_names`] in arm64-v8a only, [`NOTICES`] and the APK's
/// third-party notices ([`notices::NOTICES_ENTRY`]).
#[must_use]
pub fn expected_entries() -> Vec<String> {
    let mut out = vec![LIBRARY_ENTRY.to_owned()];
    out.extend(carried_names().into_iter().map(apk_entry));
    out.extend(NOTICES.iter().map(|(_, e)| (*e).to_owned()));
    out.push(notices::NOTICES_ENTRY.to_owned());
    out.sort();
    out
}

/// What is wrong with the APK's entries (name, zip compression method) under `lib/` and
/// [`NOTICES_DIR`]: each one [`expected_entries`] lacks, each expected one missing, a repeat, and
/// a library under `lib/` not deflated (legacy JNI packaging compresses them, so a stored one
/// means Android would map it from the APK instead of extracting it). Empty when they are exactly
/// the expected ones.
#[must_use]
pub fn entry_problems(entries: &[(String, usize)]) -> Vec<String> {
    let names: Vec<&String> = entries.iter().map(|(n, _)| n).collect();
    let ours = |n: &&&String| n.starts_with("lib/") || n.starts_with(NOTICES_DIR);
    let got: BTreeSet<&String> = names.iter().filter(ours).copied().collect();
    let want = expected_entries();
    let want: BTreeSet<&String> = want.iter().collect();
    let mut out: Vec<String> = got
        .difference(&want)
        .map(|n| format!("{n} is not expected in the APK"))
        .collect();
    out.extend(
        want.difference(&got)
            .map(|n| format!("{n} is missing from the APK")),
    );
    let mut seen = BTreeSet::new();
    out.extend(
        names
            .iter()
            .filter(ours)
            .filter(|n| !seen.insert(**n))
            .map(|n| format!("{n} appears twice in the APK")),
    );
    out.extend(
        entries
            .iter()
            .filter(|(n, method)| n.starts_with("lib/") && *method != crate::archive::ZIP_DEFLATED)
            .map(|(n, method)| {
                format!("{n} is not deflated (zip method {method}): legacy JNI packaging is off")
            }),
    );
    out
}

/// The NDK's `libc++_shared.so` for arm64-v8a.
#[must_use]
pub fn libcxx_path(ndk: &Path) -> PathBuf {
    ndk.join(r"toolchains\llvm\prebuilt\windows-x86_64\sysroot\usr\lib\aarch64-linux-android")
        .join(LIBCXX)
}

/// The files the APK carries from the two manifests, from the verified extractions in the models
/// folder (fetched first if missing, each from its own manifest's hosts and pins), each checked
/// against its member pin: ONNX Runtime's library ([`ORT_ARTEFACT`] in [`BUILD_MANIFEST`]) and
/// its notices ([`NOTICES_ARTEFACT`] in `models/manifest.toml`). [`build`] calls it once.
///
/// # Errors
/// No such artefact or member in set [`ORT_SET`] of its manifest, a failed fetch or
/// verification, or a file that does not match its pin.
fn from_manifests(root: &Path) -> Result<Vec<Carried>> {
    let cache = crate::models::cache_dir()?;
    let mut out = Vec::new();
    // (manifest, artefact, [(member, APK entry)]).
    type Source<'a> = (PathBuf, &'a str, Vec<(&'a str, String)>);
    let sources: [Source; 2] = [
        (
            root.join(BUILD_MANIFEST),
            ORT_ARTEFACT,
            vec![(ORT_MEMBER, apk_entry("libonnxruntime.so"))],
        ),
        (
            crate::models::manifest_path(root),
            NOTICES_ARTEFACT,
            NOTICES
                .iter()
                .map(|(member, entry)| (*member, (*entry).to_owned()))
                .collect(),
        ),
    ];
    for (file, id, wanted) in sources {
        let m = crate::manifest::Manifest::load(&file)?;
        let arts: Vec<&crate::manifest::Artefact> = m
            .select(&[ORT_SET.to_owned()])?
            .into_iter()
            .filter(|a| a.id == id)
            .collect();
        let [art] = arts.as_slice() else {
            bail!("{} has no {id} in set {ORT_SET}", file.display());
        };
        let reports = crate::manifest::fetch_all(&arts, root, &cache, true, &m.policy())?;
        crate::manifest::print_reports(&format!("xtask android: {id}"), &cache, &reports);
        let extract = art
            .extract
            .as_ref()
            .with_context(|| format!("{id} is not extracted"))?;
        let into = crate::download::jail_join(&cache, &extract.into)?;
        for (path, entry) in wanted {
            let member = extract
                .members
                .iter()
                .find(|mm| mm.path == path)
                .with_context(|| format!("{path} is not a pinned member of {id}"))?;
            let source = crate::download::jail_join(&into, path)?;
            crate::download::verify_file(
                &source,
                &crate::download::Expected {
                    sha256: &member.sha256,
                    size: member.size,
                },
            )?;
            out.push(Carried {
                entry,
                source,
                sha256: member.sha256.clone(),
            });
        }
    }
    Ok(out)
}

/// A library copied as it is (the NDK's C++ runtime, llama.cpp's set), with its digest now.
fn as_is(source: PathBuf) -> Result<Carried> {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("{} has no file name", source.display()))?
        .to_owned();
    let sha256 = crate::download::sha256_file(&source)?;
    Ok(Carried {
        entry: apk_entry(&name),
        source,
        sha256,
    })
}

/// Removes from `dir` every file or link whose name `keep` does not hold (nothing else may be
/// packed from there), and returns their names. A missing folder holds nothing.
///
/// # Errors
/// An unreadable folder, a sub-folder (refused: nothing of ours puts one there), or a failed
/// removal.
pub fn remove_strays(dir: &Path, keep: &[String]) -> Result<Vec<String>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut removed = Vec::new();
    for e in entries {
        let e = e.with_context(|| format!("read {}", dir.display()))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if keep.contains(&name) {
            continue;
        }
        let path = e.path();
        ensure!(
            !e.file_type()?.is_dir(),
            "{} is a folder; refusing to pack it",
            path.display()
        );
        std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
        removed.push(name);
    }
    removed.sort();
    Ok(removed)
}

/// Copies every carried file to its place below `main` ([`placed_path`]), replacing a file or
/// link whose bytes differ, and checks each copy against its digest.
///
/// # Errors
/// A failed copy, or a copy whose bytes are not the expected ones.
pub fn place(main: &Path, carried: &[Carried]) -> Result<()> {
    for c in carried {
        let dest = placed_path(main, &c.entry);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        let same = dest.is_file()
            && !dest.is_symlink()
            && crate::download::sha256_file(&dest).is_ok_and(|s| s == c.sha256);
        if same {
            continue;
        }
        if dest.symlink_metadata().is_ok() {
            std::fs::remove_file(&dest).with_context(|| format!("remove {}", dest.display()))?;
        }
        std::fs::copy(&c.source, &dest)
            .with_context(|| format!("copy {} to {}", c.source.display(), dest.display()))?;
        let got = crate::download::sha256_file(&dest)?;
        ensure!(
            got == c.sha256,
            "{} has SHA-256 {got} after the copy, expected {}",
            dest.display(),
            c.sha256
        );
    }
    Ok(())
}

/// What is wrong with the files an APK carries: for each expected file, `read` gives the SHA-256
/// of its APK entry or `None` when the APK lacks it. Empty when every one is present with its
/// bytes.
#[must_use]
pub fn carried_problems(
    carried: &[Carried],
    mut read: impl FnMut(&str) -> Option<String>,
) -> Vec<String> {
    carried
        .iter()
        .filter_map(|c| match read(&c.entry) {
            None => Some(format!("{} is missing", c.entry)),
            Some(got) if got != c.sha256 => Some(format!(
                "{} has SHA-256 {got}, expected {} ({})",
                c.entry,
                c.sha256,
                c.source.display()
            )),
            Some(_) => None,
        })
        .collect()
}

/// [`entry_problems`] then [`carried_problems`] over the APK at `apk`.
///
/// # Errors
/// An APK that cannot be opened or whose central directory cannot be read.
pub fn apk_carried_problems(apk: &Path, carried: &[Carried]) -> Result<Vec<String>> {
    let file = std::fs::File::open(apk).with_context(|| format!("open {}", apk.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let entries = crate::archive::zip_entries(&mut reader)
        .with_context(|| format!("list {}", apk.display()))?;
    let mut problems = entry_problems(&entries);
    problems.extend(carried_problems(carried, |entry| {
        crate::archive::read_zip_entry(&mut reader, entry, CARRIED_MAX_BYTES)
            .ok()
            .map(|bytes| crate::bench_meeting::sha256_hex(&bytes))
    }));
    Ok(problems)
}

/// The symbols an ELF library defines and exports, from `llvm-nm -D --defined-only` output
/// (`<address> <type> <name>` rows), each name without its `@version`.
#[must_use]
pub fn nm_exports(nm: &str) -> BTreeSet<String> {
    nm.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            match f.as_slice() {
                [_, kind, name] if kind.len() == 1 => {
                    Some(name.split('@').next().unwrap_or_default().to_owned())
                }
                _ => None,
            }
        })
        .filter(|n| !n.is_empty())
        .collect()
}

/// The exports of a library holding whisper.cpp that would bind to llama.cpp's ggml or the other
/// way round (AGENTS: no `ggml_*` or `gguf_*` export beside llama.cpp's set).
#[must_use]
pub fn ggml_exports(exports: &BTreeSet<String>) -> Vec<String> {
    exports
        .iter()
        .filter(|n| n.starts_with("ggml_") || n.starts_with("gguf_"))
        .cloned()
        .collect()
}

/// The exports of `lib` that the C++ runtime also exports: a second copy of libc++ inside it
/// (AGENTS: one libc++ per app, judged this way, not by counting `std::` names).
#[must_use]
pub fn shared_with_libcxx(lib: &BTreeSet<String>, libcxx: &BTreeSet<String>) -> Vec<String> {
    lib.intersection(libcxx).cloned().collect()
}

/// `llvm-nm -D --defined-only` of `lib`, read as [`nm_exports`].
fn exports_of(ndk: &Path, lib: &Path) -> Result<BTreeSet<String>> {
    let nm = ndk.join(r"toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-nm.exe");
    let mut cmd = std::process::Command::new(&nm);
    cmd.args(["-D", "--defined-only"]).arg(lib);
    let out = run_with_timeout(&mut cmd, NM_TIMEOUT)
        .with_context(|| format!("{} could not run", nm.display()))?;
    out.require_complete("llvm-nm")?;
    if !out.success {
        bail!("llvm-nm failed on {}: {}", lib.display(), out.describe());
    }
    let names = nm_exports(&out.stdout);
    ensure!(
        !names.is_empty(),
        "llvm-nm listed no exports of {}",
        lib.display()
    );
    Ok(names)
}

/// Checks the app's own library (read out of the APK, at `app_lib`) and every carried library:
/// none but llama.cpp's own exports a `ggml_*` or `gguf_*` symbol, and none exports a symbol the
/// C++ runtime exports.
///
/// # Errors
/// A failed listing, or either rule broken.
fn check_symbols(ndk: &Path, app_lib: &Path, carried: &[Carried]) -> Result<()> {
    let libcxx = carried
        .iter()
        .find(|c| c.entry == apk_entry(LIBCXX))
        .context("no C++ runtime among the carried libraries")?;
    let cxx = exports_of(ndk, &libcxx.source)?;
    let mut libs: Vec<(String, &Path)> = vec![(LIBRARY_ENTRY.to_owned(), app_lib)];
    libs.extend(
        carried
            .iter()
            .filter(|c| c.entry.starts_with(LIB_DIR) && c.entry != apk_entry(LIBCXX))
            .map(|c| (c.entry.clone(), c.source.as_path())),
    );
    let mut problems = Vec::new();
    for (entry, path) in libs {
        let exports = exports_of(ndk, path)?;
        let llama = crate::llama_dlls::ANDROID_REQUIRED
            .iter()
            .any(|n| entry == apk_entry(n));
        let ggml = ggml_exports(&exports);
        if !llama && !ggml.is_empty() {
            problems.push(format!(
                "{entry} exports {} ggml/gguf symbols (first {})",
                ggml.len(),
                ggml[0]
            ));
        }
        let twice = shared_with_libcxx(&exports, &cxx);
        if !twice.is_empty() {
            problems.push(format!(
                "{entry} exports {} symbols {LIBCXX} also exports (first {}): a second libc++",
                twice.len(),
                twice[0]
            ));
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    Ok(())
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
        // Passed on to cargo: llama-cpp-sys-2 a root of the app's Rust build too, so cargo keeps
        // its dep-info beside the profile (written again after `build_once` deletes it) and
        // `llama_dlls::android_libs` names the llama.cpp build the app was linked against
        // (T10.4f).
        "--",
        "-p",
        "llama-cpp-sys-2",
    ]
}

/// Where Gradle writes the release APK of the Android app (`apps/android`, unsigned).
#[must_use]
pub fn apk_path(root: &Path) -> PathBuf {
    root.join(
        r"apps\android\src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release-unsigned.apk",
    )
}

/// The target folder of the APK's Rust build: `cargo xtask build`'s Android rule
/// (`CARGO_TARGET_DIR` when set, else the short folder), so both share one warm build.
fn target_dir(root: &Path) -> PathBuf {
    crate::build::build_target_dir(
        root,
        Some(crate::build::ANDROID_ARM64),
        None,
        std::env::var_os("CARGO_TARGET_DIR"),
        std::env::var_os("SystemDrive"),
    )
}

/// Runs the Tauri CLI's APK build once.
/// The variables of the APK build beside the NDK's ([`crate::build::apply_android_native_env`]):
/// the NDK's C and C++ release flags, the target folder `dir`, and the neutral `CARGO_HOME` of
/// `cargo xtask build` (T9.1j), where the crates are unpacked: panic locations and C `__FILE__`
/// name the folder a crate's source is in, and under the user's own `CARGO_HOME` the app's
/// library named their home folder (T10.6f). `system_drive` is `SystemDrive`.
///
/// Unlike `cargo xtask build`, this build gets no `--remap-path-prefix` and no `--sysroot`
/// (T9.1j's [`crate::build::NeutralPaths`]): the Tauri CLI's cargo-mobile2 owns the target's
/// rustflags (`CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS`, its link arguments), which
/// `RUSTFLAGS` or `build.rustflags` would override or be ignored beside. Nothing rewrites a
/// repo or toolchain path rustc would embed, so the APK's path scan ([`check_apk_paths`]) is
/// the guard against one.
#[must_use]
pub fn apk_build_env(dir: &Path, system_drive: Option<OsString>) -> Vec<(String, OsString)> {
    let mut env: Vec<(String, OsString)> = crate::native_flags::release_flags_env(false, false)
        .into_iter()
        .map(|(k, v)| (k.to_owned(), OsString::from(v)))
        .collect();
    env.push(("CARGO_TARGET_DIR".to_owned(), dir.as_os_str().to_owned()));
    env.push((
        "CARGO_HOME".to_owned(),
        crate::build::neutral_cargo_home(system_drive).into_os_string(),
    ));
    env
}

fn run_apk_build(root: &Path, dir: &Path) -> Result<()> {
    let args = apk_build_args();
    let mut cmd = crate::ui::pnpm_command(root, &args);
    // whisper.cpp and llama.cpp build in Gradle's Rust task exactly as `cargo xtask build
    // --target aarch64-linux-android` builds them (T10.4f).
    crate::build::apply_android_native_env(&mut cmd)?;
    for (k, v) in apk_build_env(dir, std::env::var_os("SystemDrive")) {
        cmd.env(k, v);
    }
    eprintln!("xtask android: pnpm {}", args.join(" "));
    let out = run_in_job_with_progress(&mut cmd, APK_TIMEOUT, "the APK build")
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
    print_build_script_warnings(&out);
    let apk = apk_path(root);
    if !apk.is_file() {
        bail!("the build passed but left no APK at {}", apk.display());
    }
    Ok(())
}

/// Gradle's merged manifest of the release APK (the manifest the APK carries, in text).
#[must_use]
pub fn merged_release_manifest(root: &Path) -> PathBuf {
    root.join(
        r"apps\android\src-tauri\gen\android\app\build\intermediates\merged_manifests\universalRelease\processUniversalReleaseManifest\AndroidManifest.xml",
    )
}

/// Whether a merged manifest tells Android to extract the native libraries at install: exactly
/// one `android:extractNativeLibs` attribute, and it is `"true"` (T10.4f: ONNX Runtime must be a
/// file in the app's native library folder, hashed before it is loaded).
#[must_use]
pub fn extracts_native_libs(manifest: &str) -> bool {
    manifest.matches("android:extractNativeLibs=").count() == 1
        && manifest.contains("android:extractNativeLibs=\"true\"")
}

/// Every carried file: `pinned` (ONNX Runtime and its notices, [`from_manifests`], fetched and
/// verified once per build), the NDK's C++ runtime, and llama.cpp's set of the Rust build in
/// `profile` (`llama_dlls::android_libs`, read from the dep-info of that build); sorted by APK
/// entry.
fn carried(
    pinned: &[Carried],
    ndk: &Path,
    profile: &Path,
    clean_args: &str,
) -> Result<Vec<Carried>> {
    let mut out = pinned.to_vec();
    out.push(as_is(libcxx_path(ndk))?);
    for lib in crate::llama_dlls::android_libs(profile, clean_args)? {
        out.push(as_is(lib)?);
    }
    out.sort_by(|a, b| a.entry.cmp(&b.entry));
    Ok(out)
}

/// Refuses `path` unless it is a real folder: not a symbolic link, junction or other reparse
/// point, which could send copies elsewhere or pack another folder. Creates it when missing.
///
/// # Errors
/// A link, junction or file in its place, or a failed creation.
pub fn require_real_dir(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_err() {
        std::fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    }
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("read {}", path.display()))?;
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: links and junctions alike.
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    ensure!(
        meta.file_type().is_dir() && !meta.file_type().is_symlink() && !reparse,
        "{} must be a real folder, not a link, junction or file",
        path.display()
    );
    Ok(())
}

/// Removes the folder `path` holding only files (refusing a link, junction or sub-folder).
fn remove_flat_dir(path: &Path) -> Result<()> {
    require_real_dir(path)?;
    remove_strays(path, &[])?;
    std::fs::remove_dir(path).with_context(|| format!("remove {}", path.display()))
}

/// Places `carried` for packing. `jniLibs`, `jniLibs/arm64-v8a`, `assets` and
/// `assets/licences` must be real folders ([`require_real_dir`]); every other ABI folder under
/// `jniLibs` is removed (the APK is arm64-v8a only); strays are removed from
/// `jniLibs/arm64-v8a` (the app's library, linked there by the Tauri CLI, and the carried
/// libraries stay); the notices folder is emptied; then every file is copied.
fn prepare(root: &Path, carried: &[Carried]) -> Result<()> {
    let main = gradle_main_dir(root);
    let jni_root = main.join("jniLibs");
    let notices = placed_path(&main, NOTICES_DIR.trim_end_matches('/'));
    for dir in [
        jni_root.clone(),
        jni_libs_dir(root),
        main.join("assets"),
        notices.clone(),
    ] {
        require_real_dir(&dir)?;
    }
    for e in std::fs::read_dir(&jni_root).with_context(|| format!("read {}", jni_root.display()))? {
        let e = e?;
        if e.file_name() == "arm64-v8a" {
            continue;
        }
        remove_flat_dir(&e.path())?;
        eprintln!(
            "xtask android: removed {}, an ABI the APK does not carry",
            e.path().display()
        );
    }
    let mut keep: Vec<String> = carried_names().into_iter().map(String::from).collect();
    keep.push(
        LIBRARY_ENTRY
            .strip_prefix(LIB_DIR)
            .context("the app's library is an arm64-v8a entry")?
            .to_owned(),
    );
    for name in remove_strays(&jni_libs_dir(root), &keep)? {
        eprintln!("xtask android: removed {name}, which the APK must not carry, from jniLibs");
    }
    for e in std::fs::read_dir(&notices).with_context(|| format!("read {}", notices.display()))? {
        let e = e?;
        if e.file_type()?.is_dir() {
            remove_flat_dir(&e.path())?;
        }
    }
    remove_strays(&notices, &[])?;
    place(&main, carried)
}

/// Runs one APK build with the llama-cpp-sys-2 dep-info deleted first, and requires the build to
/// write it again. Cargo leaves that file alone when what it would write is unchanged, so its
/// time says nothing; only a file that exists after it was deleted is this build's.
fn build_once(root: &Path, dir: &Path, profile: &Path) -> Result<()> {
    let dep_info = profile.join(crate::llama_dlls::ANDROID_DEP_INFO);
    let manifest = merged_release_manifest(root);
    // Gradle's merged manifest too: an up-to-date task would leave an older build's file.
    for path in [&dep_info, &manifest] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
        }
    }
    run_apk_build(root, dir)?;
    ensure!(
        dep_info.is_file(),
        "the APK build wrote no {}, so nothing names the llama.cpp build the app was linked \
         against",
        dep_info.display()
    );
    let text = std::fs::read_to_string(&manifest).with_context(|| {
        format!(
            "the APK build wrote no {} (it was deleted before the build)",
            manifest.display()
        )
    })?;
    ensure!(
        extracts_native_libs(&text),
        "{} does not say android:extractNativeLibs=\"true\": Android would not extract \
         libonnxruntime.so into the app's native library folder (`useLegacyPackaging` in \
         app/build.gradle.kts)",
        manifest.display()
    );
    Ok(())
}

/// Builds the release APK and returns its path.
///
/// The APK carries ONNX Runtime, llama.cpp's `.so` set and the NDK's C++ runtime beside the
/// app's library, and ONNX Runtime's licence and notices under [`NOTICES_DIR`] (T10.4f), placed
/// in the Gradle project ([`prepare`]) before Gradle packs it. llama.cpp's set is known only once
/// the Rust build inside Gradle has run, so the set of the previous build is placed first; when
/// the APK then holds other bytes than the build's own set (a first build, or llama.cpp
/// rebuilt), the files are placed again and the APK built once more (its Rust build is then up
/// to date). The APK must end up holding under `lib/` and [`NOTICES_DIR`] exactly
/// [`expected_entries`], each carried file with exactly its bytes ([`apk_carried_problems`]),
/// the merged manifest must extract native libraries at install ([`extracts_native_libs`]), the
/// app's library must export every JNI entry point ([`check_jni_exports`]), and no library may
/// hold a second libc++ or a stray ggml export ([`check_symbols`]), and nothing in it may name
/// the build machine ([`check_apk_paths`], T10.6f). An APK that fails any check after Gradle
/// wrote it is moved to [`unverified_path`] ([`set_aside_unverified`]), so no unverified file is
/// left where the APK is looked for.
///
/// The APK's own third-party notices (T10.6d, [`notices`]) are written into the target folder
/// and carried like the other files, so the APK must hold exactly the bytes this checkout
/// assembles; after the first Gradle run its resolved classpath must be the one the notices
/// list ([`notices::check_gradle`]). On a first build Gradle's cache does not hold that
/// classpath yet, so the notices are placed for the second.
///
/// # Errors
/// A missing SDK, NDK or Java, a failed build or fetch, no APK where Gradle writes it, or any
/// check failing.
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
    let ndk = crate::build::android_ndk()?;
    let apk = apk_path(root);
    for old in [apk.clone(), unverified_path(&apk)] {
        if old.exists() {
            std::fs::remove_file(&old)
                .with_context(|| format!("remove the old {}", old.display()))?;
        }
    }
    match build_checked(root, &ndk, &apk) {
        Ok(()) => Ok(apk),
        Err(e) => match set_aside_unverified(&apk) {
            Ok(Some(aside)) => Err(e.context(format!(
                "the APK failed its checks and was set aside as {}",
                aside.display()
            ))),
            Ok(None) => Err(e),
            Err(rename) => Err(e.context(format!(
                "the APK failed its checks and could not be set aside: {rename:#}"
            ))),
        },
    }
}

/// Where [`set_aside_unverified`] moves an APK that failed a check.
#[must_use]
pub fn unverified_path(apk: &Path) -> PathBuf {
    let mut name = apk.as_os_str().to_owned();
    name.push(".unverified");
    PathBuf::from(name)
}

/// Moves the APK at `apk`, if there is one, to [`unverified_path`] (replacing an older one), so
/// no file that failed a check is left where an APK is looked for. Returns where it went.
///
/// # Errors
/// A rename that fails; the APK then stays where it is.
pub fn set_aside_unverified(apk: &Path) -> Result<Option<PathBuf>> {
    if !apk.exists() {
        return Ok(None);
    }
    let aside = unverified_path(apk);
    if aside.exists() {
        std::fs::remove_file(&aside).with_context(|| format!("remove {}", aside.display()))?;
    }
    std::fs::rename(apk, &aside)
        .with_context(|| format!("rename {} to {}", apk.display(), aside.display()))?;
    Ok(Some(aside))
}

/// [`build`]'s work once the old APK is gone: the build and every check of the APK at `apk`.
fn build_checked(root: &Path, ndk: &Path, apk: &Path) -> Result<()> {
    let dir = target_dir(root);
    let profile = dir.join(crate::build::ANDROID_ARM64).join("release");
    let custom_dir = (dir != root.join("target")).then_some(dir.as_path());
    let clean_args = crate::native_flags::clean_args(Some(crate::build::ANDROID_ARM64), custom_dir);
    // The previous build's llama.cpp set, read before its dep-info is deleted, when there is
    // one; the check after the build decides whether it holds.
    let mut pinned = from_manifests(root)?;
    let notices_dir = dir.join("android-notices");
    let mut first = pinned.clone();
    // The third-party notices need Gradle's cache to hold the classpath; on a first build it does
    // not yet, and the build after it places them.
    match notices::write(root, ndk, &notices_dir) {
        Ok(c) => first.push(c),
        Err(e) if notices::is_cold_gradle_cache(&e) => eprintln!(
            "xtask android: the third-party notices cannot be written before Gradle has run \
             ({e:#}); they are placed after it"
        ),
        Err(e) => return Err(e),
    }
    first.push(as_is(libcxx_path(ndk))?);
    if let Ok(libs) = crate::llama_dlls::android_libs(&profile, &clean_args) {
        for lib in libs {
            first.push(as_is(lib)?);
        }
    }
    prepare(root, &first)?;
    build_once(root, &dir, &profile)?;
    let classpath = notices::check_gradle(root)?;
    eprintln!(
        "xtask android: the APK's {classpath} Android libraries and projects are the ones its \
         notices list, \
         each under the licence its POM declares"
    );
    pinned.push(notices::write(root, ndk, &notices_dir)?);
    let mut files = carried(&pinned, ndk, &profile, &clean_args)?;
    let problems = apk_carried_problems(apk, &files)?;
    if !problems.is_empty() {
        eprintln!(
            "xtask android: the APK does not hold this build's files yet ({}); placing them \
             and building again",
            problems.join("; ")
        );
        prepare(root, &files)?;
        build_once(root, &dir, &profile)?;
        files = carried(&pinned, ndk, &profile, &clean_args)?;
        let problems = apk_carried_problems(apk, &files)?;
        if !problems.is_empty() {
            bail!(
                "{} does not carry the expected files:\n{}",
                apk.display(),
                problems.join("\n")
            );
        }
    }
    let entries: Vec<&str> = files.iter().map(|c| c.entry.as_str()).collect();
    let mut want: Vec<String> = expected_entries();
    want.retain(|e| e != LIBRARY_ENTRY);
    ensure!(
        entries == want,
        "carried files {entries:?}, expected {want:?}"
    );
    eprintln!(
        "xtask android: the APK holds exactly {} under lib/ and {NOTICES_DIR}, each carried file \
         (the third-party notices this checkout assembles included) with the expected bytes, \
         and extracts native libraries at install",
        expected_entries().join(", ")
    );
    let checked = check_jni_exports(root, ndk, apk)?;
    eprintln!("xtask android: the library exports all {checked} JNI entry points");
    check_symbols(ndk, &extracted_library_path(root), &files)?;
    eprintln!(
        "xtask android: one libc++ ({LIBCXX}) and no ggml or gguf export outside llama.cpp's set"
    );
    let scanned = check_apk_paths(apk, &crate::bundle::paths::Needles::of_this_user()?)?;
    eprintln!(
        "xtask android: none of the APK's {scanned} entries, their names or the file's own bytes \
         names the build user or their home folder (the unsigned APK; a signed one needs its \
         own scan)"
    );
    eprintln!("xtask android: ok, {}", apk.display());
    Ok(())
}

/// Deadline of one `cargo xtask android clippy`: a cold one builds whisper.cpp and llama.cpp
/// for its profile through their build scripts.
const CLIPPY_TIMEOUT: Duration = Duration::from_secs(90 * 60);

/// How often a long Android command (clippy, the APK build) says it is still running, since its
/// output is captured and shown only at the end.
const PROGRESS_EVERY: Duration = Duration::from_secs(3 * 60);

/// Calls `progress` with the time so far every `every` while `run` runs on this thread, and
/// returns what `run` returns.
pub fn with_progress<T>(
    every: Duration,
    progress: impl Fn(Duration) + Send,
    run: impl FnOnce() -> T,
) -> T {
    let (done, wait) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(move || {
            let start = std::time::Instant::now();
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(every) {
                progress(start.elapsed());
            }
        });
        let out = run();
        drop(done);
        out
    })
}

/// Runs `cmd` in a job object ([`run_in_job_with_timeout`]: cargo-ndk and the Tauri CLI start
/// cargo, rustc and CMake below them, which a plain deadline would not stop), printing a line
/// naming `what` every [`PROGRESS_EVERY`].
fn run_in_job_with_progress(cmd: &mut Command, timeout: Duration, what: &str) -> Option<CmdOutput> {
    with_progress(
        PROGRESS_EVERY,
        |t| {
            eprintln!(
                "xtask android: {what} still running ({} min)",
                t.as_secs() / 60
            )
        },
        || run_in_job_with_timeout(cmd, timeout),
    )
}

/// `text` without ANSI escape sequences (`ESC [ ... <final byte>`), so a coloured cargo line
/// reads as a plain one.
#[must_use]
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for f in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&f) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The build-script warnings (`cargo:warning=`, which cargo prints as
/// `warning: <package>@<version>: <text>`) in captured output, colour removed.
#[must_use]
pub fn build_script_warnings(output: &str) -> Vec<String> {
    strip_ansi(output)
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.strip_prefix("warning: ")
                .and_then(|rest| rest.split_once(": "))
                .is_some_and(|(pkg, _)| pkg.contains('@') && !pkg.contains(' '))
        })
        .map(str::to_owned)
        .collect()
}

/// Prints the build-script warnings of a finished command.
fn print_build_script_warnings(out: &CmdOutput) {
    for line in build_script_warnings(&out.stdout)
        .into_iter()
        .chain(build_script_warnings(&out.stderr))
    {
        eprintln!("xtask android: {line}");
    }
}

/// The packages `cargo xtask android clippy` lints (T10.4l): every workspace package with Rust
/// under an Android `cfg` attribute ([`android_cfg_mentions`]), which no host clippy ever sees.
/// Pinned by `android_clippy_packages_are_every_crate_with_android_only_code`, so a new
/// Android adapter joins it. The command also lints [`NON_WINDOWS_PACKAGES`] ([`lint_packages`]).
pub const CLIPPY_PACKAGES: [&str; 6] = [
    "earshot-android",
    "earshot-capture-android",
    "earshot-device-android",
    "earshot-hardware",
    "earshot-store",
    "earshot-vault-android",
];

/// The packages with Rust under a non-Windows `cfg` that Android compiles
/// ([`NonWindowsCfgs::android`], T10.6g): Android is a non-Windows target, so
/// `cargo xtask android clippy` lints that code, which the Windows host's clippy never compiles.
/// Pinned with [`NON_WINDOWS_NOT_LINTED`] by
/// `android_clippy_lints_every_crate_with_non_windows_code`, so a crate that gains such code
/// joins one of the two, and a crate whose only such code Android does not compile (Linux-only)
/// cannot be in this list.
pub const NON_WINDOWS_PACKAGES: [&str; 11] = [
    "earshot-capture-wasapi",
    "earshot-cli",
    "earshot-hardware",
    "earshot-llm",
    "earshot-llm-local",
    "earshot-proc",
    "earshot-runtime",
    "earshot-store",
    "earshot-sync-server",
    "earshot-worker",
    "xtask",
];

/// Packages with non-Windows code Android compiles that no check lints, each with the reason:
/// the gap is named here, never left to a quiet omission. The desktop app uses Tauri's
/// desktop-only APIs (tray, menus, the global shortcut and single-instance plugins), so it does
/// not build for Android, and a Linux build needs the WebKitGTK system libraries linux-check does
/// not install; its non-Windows code is mostly the refusals and no-ops of a Windows-only app.
pub const NON_WINDOWS_NOT_LINTED: [(&str, &str); 1] = [(
    "earshot-desktop",
    "Tauri desktop-only APIs: no Android build; no WebKitGTK on linux-check",
)];

/// Where the non-Windows code Android does not compile ([`NonWindowsCfgs::off_android`]:
/// `target_os = "linux"`, or a `not(..)` naming Windows together with Android or `unix`) is
/// linted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffAndroid {
    /// linux-check's clippy step for the package (pinned to the workflow's text).
    LinuxCheck,
    /// Nowhere, for this reason.
    Nowhere(&'static str),
}

/// Every package with non-Windows code Android does not compile, and where it is linted.
/// Pinned by `android_clippy_lints_every_crate_with_non_windows_code`.
pub const OFF_ANDROID_PACKAGES: [(&str, OffAndroid); 3] = [
    ("earshot-hardware", OffAndroid::LinuxCheck),
    ("earshot-store", OffAndroid::LinuxCheck),
    (
        "earshot-worker",
        OffAndroid::Nowhere("code for targets neither unix nor Windows: Linux and Android skip it"),
    ),
];

/// What `cargo xtask android clippy` lints: [`CLIPPY_PACKAGES`] in order, then each package of
/// [`NON_WINDOWS_PACKAGES`] not already listed.
#[must_use]
pub fn lint_packages() -> Vec<&'static str> {
    let mut all = CLIPPY_PACKAGES.to_vec();
    for p in NON_WINDOWS_PACKAGES {
        if !all.contains(&p) {
            all.push(p);
        }
    }
    all
}

/// How many non-Windows `cfg` predicates a source holds, by whether Android compiles the code
/// ([`non_windows_cfgs`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NonWindowsCfgs {
    /// Code Android compiles: a `not(..)` naming `windows` (also `target_os = "windows"` or
    /// `target_family = "windows"`) and neither Android nor `unix`; `unix` or
    /// `target_family = "unix"` outside any `not(..)`.
    pub android: usize,
    /// Code Android does not compile: a `not(..)` naming `windows` together with Android or
    /// `unix`; `target_os = "linux"` outside any `not(..)`.
    pub off_android: usize,
}

/// The non-Windows `cfg` predicates in `source` outside a `cfg!( ... )` expression and outside a
/// `//` comment line: code the Windows host never compiles. Deliberately loose, as
/// [`android_cfg_mentions`]: any `windows` word inside an unclosed `not(` counts (`not(windows)`,
/// `not(any(windows, test))`, split over lines as rustfmt writes it), so a shape not foreseen
/// fails the package pin loudly instead of passing quietly.
#[must_use]
pub fn non_windows_cfgs(source: &str) -> NonWindowsCfgs {
    let counted = |at: usize| {
        let line_start = source[..at].rfind('\n').map_or(0, |i| i + 1);
        !source[line_start..].trim_start().starts_with("//") && !inside_cfg_macro(&source[..at])
    };
    let mut found = NonWindowsCfgs::default();
    let mut nots: Vec<(usize, usize)> = Vec::new();
    for (at, _) in source.match_indices("not(") {
        if source[..at].chars().next_back().is_some_and(is_ident_char) || !counted(at) {
            continue;
        }
        let open = at + "not".len();
        let Some(close) = matching_paren(source, open) else {
            continue;
        };
        nots.push((at, close));
        let inner = &source[open + 1..close];
        if has_word(inner, "windows") {
            if has_word(inner, "android") || has_word(inner, "unix") {
                found.off_android += 1;
            } else {
                found.android += 1;
            }
        }
    }
    let outside_nots = |at: usize| !nots.iter().any(|&(a, b)| a < at && at < b);
    for (needle, android) in [
        ("target_family = \"unix\"", true),
        ("target_os = \"linux\"", false),
    ] {
        for (at, _) in source.match_indices(needle) {
            if counted(at) && outside_nots(at) {
                if android {
                    found.android += 1;
                } else {
                    found.off_android += 1;
                }
            }
        }
    }
    for (at, _) in source.match_indices("unix") {
        let before = source[..at].trim_end().chars().next_back();
        let after = source[at + 4..].trim_start().chars().next();
        if matches!(before, Some('(' | ','))
            && matches!(after, Some(')' | ','))
            && counted(at)
            && outside_nots(at)
        {
            found.android += 1;
        }
    }
    found
}

/// Whether `c` can be part of a Rust identifier.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `text` holds `word` with no identifier character on either side (a quoted
/// `"windows"` counts).
fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(is_ident_char)
            && !text[at + word.len()..]
                .chars()
                .next()
                .is_some_and(is_ident_char)
    })
}

/// The index of the `)` closing the `(` at `open`, if the source closes it.
fn matching_paren(source: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in source[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// How many times `source` names `target_os = "android"` outside a `cfg!( ... )` expression and
/// outside a `//` comment line: each one is taken as a `cfg` attribute (or `cfg_attr`, on one
/// line or split over several as rustfmt writes it), code a host build never compiles or lints.
/// Deliberately loose: a mention that is not an attribute fails the package pin loudly instead
/// of an attribute in an unexpected shape passing quietly.
#[must_use]
pub fn android_cfg_mentions(source: &str) -> usize {
    const NEEDLE: &str = "target_os = \"android\"";
    source
        .match_indices(NEEDLE)
        .filter(|&(at, _)| {
            let line_start = source[..at].rfind('\n').map_or(0, |i| i + 1);
            !source[line_start..].trim_start().starts_with("//") && !inside_cfg_macro(&source[..at])
        })
        .count()
}

/// Whether the text ending at `before` is inside an open `cfg!(` (any depth of parentheses).
fn inside_cfg_macro(before: &str) -> bool {
    let mut depth = 0usize;
    for (i, c) in before.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' if before[..i].trim_end().ends_with("cfg!") => return true,
            _ => {}
        }
    }
    false
}

/// The cargo arguments of `cargo xtask android clippy` with the target folder `dir`: cargo-ndk
/// (the linker, the NDK's compilers, `--target aarch64-linux-android` itself) running clippy over
/// [`lint_packages`] with every target and warnings denied. The dev profile, so the APK's
/// release profile in the same folder is never touched.
#[must_use]
pub fn clippy_args(dir: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "ndk",
        "-t",
        crate::build::ANDROID_ABI,
        "-P",
        &crate::build::ANDROID_API.to_string(),
        "clippy",
    ]
    .map(String::from)
    .to_vec();
    for p in lint_packages() {
        args.extend(["-p".into(), p.into()]);
    }
    args.extend(["--all-targets".into(), "--target-dir".into()]);
    args.push(dir.display().to_string());
    args.extend(["--", "-D", "warnings"].map(String::from));
    args
}

/// The environment `cargo xtask android clippy` sets beside the NDK's ([`clippy`]): the repo
/// root's neutral `clippy.toml` (as ci's workspace clippy step), plain and unquiet cargo output
/// for the verdict, and the C/C++ release flags of
/// a non-MSVC toolchain, which replace `.cargo/config.toml`'s MSVC ones for the NDK's clang as
/// `cargo xtask build` and `android build` do.
#[must_use]
pub fn clippy_env(root: &Path) -> Vec<(String, OsString)> {
    let mut env = vec![
        ("CLIPPY_CONF_DIR".to_owned(), root.as_os_str().to_owned()),
        // The verdict reads cargo's closing line: no colour codes, and never quiet (a user's
        // `term.quiet` or `term.color` in a cargo config would otherwise hide or change it).
        ("CARGO_TERM_COLOR".to_owned(), OsString::from("never")),
        ("CARGO_TERM_QUIET".to_owned(), OsString::from("false")),
    ];
    for (k, v) in crate::native_flags::release_flags_env(false, false) {
        env.push((k.to_owned(), OsString::from(v)));
    }
    env
}

/// The `cargo xtask android clippy` command before the NDK's environment is added: a child
/// cargo from [`crate::ci::cargo_command`], [`clippy_args`] and [`clippy_env`], run from `root`.
#[must_use]
pub fn clippy_command(root: &Path, dir: &Path) -> Command {
    let mut cmd = crate::ci::cargo_command();
    cmd.args(clippy_args(dir)).current_dir(root);
    for (k, v) in clippy_env(root) {
        cmd.env(k, v);
    }
    cmd
}

/// Judges a finished clippy run: a failed exit fails with its output; a clean exit counts only
/// with both streams read to their end and cargo's closing line on stderr (``Finished `<profile>` ``).
///
/// # Errors
/// A failed exit, incomplete output or no `Finished` line.
pub fn clippy_verdict(out: &CmdOutput) -> Result<()> {
    if !out.success {
        bail!("Android clippy failed: {}", out.describe());
    }
    out.require_complete("Android clippy")?;
    ensure!(
        strip_ansi(&out.stderr)
            .lines()
            .any(|l| l.trim_start().starts_with("Finished `")),
        "Android clippy exited cleanly but cargo printed no `Finished` line: {}",
        out.describe()
    );
    Ok(())
}

/// `cargo xtask android clippy` (T10.4l): lints the Android-only Rust ([`CLIPPY_PACKAGES`]) and
/// the non-Windows Rust of the crates that build for Android ([`NON_WINDOWS_PACKAGES`], T10.6g) for
/// `aarch64-linux-android` through cargo-ndk, with the native environment of `cargo xtask build`
/// and `android build` ([`crate::build::apply_android_native_env`]), in their target folder
/// ([`crate::build::build_target_dir`]: `CARGO_TARGET_DIR` when set, else the short folder) and
/// its dev profile, so the APK's release build there stays as it was.
///
/// # Errors
/// No NDK or ninja, no built front end (`tauri::generate_context!` reads it), a clippy run that
/// fails, times out or whose output is incomplete.
pub fn clippy(root: &Path) -> Result<()> {
    let dist = root.join(r"apps\android\dist");
    ensure!(
        dist.is_dir(),
        "{} is missing: earshot-android compiles the built front end in; run \
         `cmd /c pnpm install --frozen-lockfile` and `cmd /c pnpm -r build` first",
        dist.display()
    );
    let dir = target_dir(root);
    let mut cmd = clippy_command(root, &dir);
    let ndk = crate::build::apply_android_native_env(&mut cmd)?;
    eprintln!("xtask android: Android NDK {}", ndk.display());
    eprintln!("xtask android: cargo {}", clippy_args(&dir).join(" "));
    let out = run_in_job_with_progress(&mut cmd, CLIPPY_TIMEOUT, "clippy")
        .context("Android clippy could not start or did not finish within the deadline")?;
    clippy_verdict(&out)?;
    print_build_script_warnings(&out);
    eprintln!(
        "xtask android: clippy ok for {} ({})",
        lint_packages().join(", "),
        crate::build::ANDROID_ARM64
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_clippy_lints_the_android_crates_through_cargo_ndk() {
        let dir = Path::new(r"C:\eb\lane");
        let mut want: Vec<String> = ["ndk", "-t", "arm64-v8a", "-P", "26", "clippy"]
            .map(String::from)
            .to_vec();
        for p in lint_packages() {
            want.extend(["-p".to_owned(), p.to_owned()]);
        }
        want.extend(
            [
                "--all-targets",
                "--target-dir",
                r"C:\eb\lane",
                "--",
                "-D",
                "warnings",
            ]
            .map(String::from),
        );
        assert_eq!(clippy_args(dir), want);
        // The app and every Android adapter; never `--workspace` (Windows-only crates) and no
        // `--release`, so the APK's release profile is never touched.
        assert_eq!(CLIPPY_PACKAGES[0], "earshot-android");
        assert!(
            !clippy_args(dir)
                .iter()
                .any(|a| a == "--workspace" || a == "--release")
        );
    }

    /// The workspace packages (`crates/*`, both apps, and xtask when `with_xtask`) with a `.rs`
    /// file in which `counts` finds something, sorted.
    fn packages_where(with_xtask: bool, counts: impl Fn(&str) -> usize) -> Vec<String> {
        let root = crate::repo_root();
        let mut found = Vec::new();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("crates"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        dirs.push(root.join(r"apps\android\src-tauri"));
        dirs.push(root.join(r"apps\desktop\src-tauri"));
        if with_xtask {
            dirs.push(root.join("xtask"));
        }
        for dir in dirs {
            let Ok(manifest) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
                continue;
            };
            let name = manifest
                .lines()
                .find_map(|l| l.strip_prefix("name = \""))
                .and_then(|l| l.strip_suffix('"'))
                .unwrap()
                .to_owned();
            let mut stack = vec![dir.clone()];
            let mut hit = false;
            while let Some(d) = stack.pop() {
                for entry in std::fs::read_dir(&d).unwrap() {
                    let path = entry.unwrap().path();
                    let file = path.file_name().unwrap().to_string_lossy().into_owned();
                    if path.is_dir() {
                        if !["target", "gen", "node_modules"].contains(&file.as_str())
                            && !path.join("CACHEDIR.TAG").exists()
                        {
                            stack.push(path);
                        }
                    } else if file.ends_with(".rs") {
                        let text = std::fs::read_to_string(&path).unwrap();
                        hit |= counts(&text) > 0;
                    }
                }
            }
            if hit {
                found.push(name);
            }
        }
        found.sort();
        found
    }

    #[test]
    fn android_clippy_packages_are_every_crate_with_android_only_code() {
        let mut listed = CLIPPY_PACKAGES.map(str::to_owned).to_vec();
        listed.sort();
        assert_eq!(packages_where(false, android_cfg_mentions), listed);
    }

    #[test]
    fn android_clippy_lints_every_crate_with_non_windows_code() {
        let mut listed: Vec<String> = NON_WINDOWS_PACKAGES
            .iter()
            .chain(NON_WINDOWS_NOT_LINTED.iter().map(|(p, _)| p))
            .map(|p| (*p).to_owned())
            .collect();
        listed.sort();
        // Only code Android compiles can be in the Android list: a crate whose only hits are
        // Linux-only is missing from the found set and fails here.
        let android = packages_where(true, |s| non_windows_cfgs(s).android);
        assert_eq!(android, listed);
        let mut off: Vec<String> = OFF_ANDROID_PACKAGES
            .iter()
            .map(|(p, _)| (*p).to_owned())
            .collect();
        off.sort();
        assert_eq!(
            packages_where(true, |s| non_windows_cfgs(s).off_android),
            off
        );
        let workflow =
            std::fs::read_to_string(crate::repo_root().join(r".github\workflows\linux-check.yml"))
                .unwrap();
        for (p, place) in OFF_ANDROID_PACKAGES {
            match place {
                OffAndroid::LinuxCheck => assert!(
                    workflow.lines().any(|l| {
                        let l = l.trim();
                        l.strip_prefix("run: ").unwrap_or(l)
                            == format!("cargo clippy --locked -p {p} --all-targets -- -D warnings")
                    }),
                    "{p} has no clippy step in linux-check"
                ),
                OffAndroid::Nowhere(why) => assert!(!why.is_empty(), "{p}"),
            }
        }
        // Each one linted, each gap named with its reason, nothing both, nothing twice.
        let lint = lint_packages();
        for p in NON_WINDOWS_PACKAGES {
            assert!(lint.contains(&p), "{p}");
        }
        for (p, why) in NON_WINDOWS_NOT_LINTED {
            assert!(!lint.contains(&p) && !why.is_empty(), "{p}");
        }
        let mut seen = lint.clone();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), lint.len(), "a package is linted twice");
        assert_eq!(lint[..CLIPPY_PACKAGES.len()], CLIPPY_PACKAGES);
    }

    #[test]
    fn android_clippy_counts_every_non_windows_cfg_outside_cfg_macros_and_comments() {
        let count = |android, off_android| NonWindowsCfgs {
            android,
            off_android,
        };
        let source = "#[cfg(not(windows))]\nfn a() {}\n\
            #[cfg_attr(not(windows), allow(dead_code))]\n\
            #[cfg(not(any(windows, test)))]\n\
            #[cfg(not(all(windows, feature = \"x\")))]\n\
            #[cfg(unix)]\n\
            #[cfg(all(unix, test))]\n\
            #[cfg(not(target_os = \"windows\"))]\n\
            #[cfg(not(target_family = \"windows\"))]\n\
            #[cfg(target_family = \"unix\")]\n\
            let on = cfg!(not(windows));\n\
            let both = cfg!(any(unix, target_os = \"linux\"));\n\
            // #[cfg(not(windows))]\n\
            let unixy = \"unix time\";\n\
            #[cfg(not(unix))]\n\
            #[cfg(not(target_os = \"linux\"))]\n\
            #[cfg(not(windows_sys))]\n\
            #[cfg(windows)]\n";
        assert_eq!(non_windows_cfgs(source), count(9, 0));
        // rustfmt's shape of long attributes.
        let split = "#[cfg(all(\n    feature = \"x\",\n    unix\n))]\nmod a;\n\
            #[cfg(not(any(\n    windows,\n    test\n)))]\nmod b;\n";
        assert_eq!(non_windows_cfgs(split), count(2, 0));
        // Code Android does not compile, written with `WIN` for `windows` so that this file does
        // not itself hold such code for the package pin.
        let off = "#[cfg(target_os = \"linux\")]\n\
            #[cfg(not(any(WIN, target_os = \"android\")))]\n\
            #[cfg_attr(\n    not(any(WIN, target_os = \"android\")),\n    ignore = \"x\"\n)]\n\
            #[cfg(not(any(unix, WIN)))]\n"
            .replace("WIN", "windows");
        assert_eq!(non_windows_cfgs(&off), count(0, 4));
    }

    #[test]
    fn android_clippy_counts_every_android_cfg_outside_cfg_macros_and_comments() {
        let source = "#[cfg(target_os = \"android\")]\nmod android;\n\
            \x20   #![cfg(all(test, target_os = \"android\"))]\n\
            #[cfg_attr(not(any(target_os = \"android\", test)), allow(dead_code))]\n\
            let on = cfg!(target_os = \"android\");\n\
            let both = cfg!(all(unix, any(test, target_os = \"android\")));\n\
            // #[cfg(target_os = \"android\")]\n\
            \x20   /// `#[cfg(target_os = \"android\")]` in a doc comment\n\
            #[cfg(target_os = \"linux\")]\n";
        assert_eq!(android_cfg_mentions(source), 3);
        // rustfmt's shape of a long attribute, and an attribute sharing its line.
        let split = "#[cfg(all(\n    feature = \"x\",\n    target_os = \"android\"\n))]\nmod a;\n";
        assert_eq!(android_cfg_mentions(split), 1);
        let shared = "#[inline] #[cfg(target_os = \"android\")] fn f() {}\n";
        assert_eq!(android_cfg_mentions(shared), 1);
        // A `cfg!` closed before the mention does not hide it.
        let after = "let a = cfg!(test); #[cfg(target_os = \"android\")] fn g() {}\n";
        assert_eq!(android_cfg_mentions(after), 1);
    }

    #[test]
    fn android_progress_is_reported_while_the_command_runs() {
        let (seen, heard) = std::sync::mpsc::channel::<Duration>();
        let seen = std::sync::Mutex::new(seen);
        let out = with_progress(
            Duration::from_millis(5),
            move |t| {
                let _ = seen.lock().unwrap().send(t);
            },
            // The command ends only once a progress line has been given.
            || heard.recv_timeout(Duration::from_secs(60)).is_ok(),
        );
        assert!(out, "no progress while the command ran");
    }

    #[test]
    fn android_colour_is_stripped_and_build_script_warnings_are_found() {
        let coloured = "\u{1b}[1m\u{1b}[32m    Finished\u{1b}[0m `dev` profile";
        assert_eq!(strip_ansi(coloured), "    Finished `dev` profile");
        let out = "   Compiling x v1\n\
            warning: whisper-rs-sys@0.15.0: using bundled bindings\n\
            \u{1b}[33mwarning\u{1b}[0m: llama-cpp-sys-2@0.1.160: note\n\
            warning: unused variable: `x`\n\
            warning: `earshot-x` (lib) generated 1 warning\n";
        assert_eq!(
            build_script_warnings(out),
            [
                "warning: whisper-rs-sys@0.15.0: using bundled bindings",
                "warning: llama-cpp-sys-2@0.1.160: note"
            ]
        );
    }

    /// The text of the function whose signature starts with `signature` in this file.
    fn function_body(signature: &str) -> String {
        let source = include_str!("android.rs");
        let start = source.find(signature).expect(signature);
        let end = source[start..].find("\n}\n").expect("function end");
        source[start..start + end].to_owned()
    }

    #[test]
    fn android_clippy_and_apk_build_run_in_a_job_with_the_native_environment() {
        for name in ["pub fn clippy(", "fn run_apk_build("] {
            let body = function_body(name);
            assert!(
                body.contains("crate::build::apply_android_native_env(&mut cmd)?"),
                "{name}"
            );
            assert!(body.contains("run_in_job_with_progress(&mut cmd"), "{name}");
            assert!(!body.contains("run_with_timeout("), "{name}");
        }
        let runner = function_body("fn run_in_job_with_progress(");
        assert!(runner.contains("run_in_job_with_timeout(cmd, timeout)"));
    }

    #[test]
    fn android_apk_build_unpacks_crates_in_the_neutral_cargo_home() {
        // T10.6f: under the user's own CARGO_HOME the app's library named their home folder in
        // every registry crate's panic location.
        let env = apk_build_env(Path::new(r"C:\eb\lane"), Some("C:".into()));
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("{k} is not set"))
        };
        assert_eq!(
            get("CARGO_HOME"),
            crate::build::neutral_cargo_home(Some("C:".into())).into_os_string()
        );
        assert_eq!(
            get("CARGO_TARGET_DIR"),
            std::ffi::OsString::from(r"C:\eb\lane")
        );
        for (k, v) in crate::native_flags::release_flags_env(false, false) {
            assert_eq!(get(k), std::ffi::OsString::from(v), "{k}");
        }
        let body = function_body("fn run_apk_build(");
        assert!(
            body.contains("apk_build_env(dir, std::env::var_os(\"SystemDrive\"))"),
            "{body}"
        );
    }

    #[test]
    fn android_clippy_reads_the_root_clippy_toml_and_the_ndk_release_flags() {
        let root = Path::new(r"C:\repo");
        let env = clippy_env(root);
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("{k} is not set"))
        };
        assert_eq!(get("CLIPPY_CONF_DIR"), root.as_os_str());
        assert_eq!(get("CARGO_TERM_COLOR"), "never");
        assert_eq!(get("CARGO_TERM_QUIET"), "false");
        // `.cargo/config.toml`'s MSVC release flags would reach the NDK's clang otherwise.
        for (k, v) in crate::native_flags::release_flags_env(false, false) {
            assert_eq!(get(k), std::ffi::OsString::from(v), "{k}");
        }
        let cmd = clippy_command(root, Path::new(r"C:\eb\lane"));
        assert_eq!(cmd.get_current_dir(), Some(root));
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, clippy_args(Path::new(r"C:\eb\lane")));
        let envs: Vec<(String, Option<std::ffi::OsString>)> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(ToOwned::to_owned)))
            .collect();
        for (k, v) in &env {
            assert!(envs.contains(&(k.clone(), Some(v.clone()))), "{k}");
        }
    }

    fn clippy_output(success: bool, complete: bool, stderr: &str) -> crate::proc::CmdOutput {
        crate::proc::CmdOutput {
            success,
            code: Some(i32::from(!success)),
            stdout: String::new(),
            stderr: stderr.to_owned(),
            stdout_complete: true,
            stderr_complete: complete,
        }
    }

    #[test]
    fn android_clippy_verdict_fails_closed() {
        let finished = "    Checking earshot-android v0.5.0\n    Finished `dev` profile in 3.2s\n";
        assert!(clippy_verdict(&clippy_output(true, true, finished)).is_ok());
        let failed = clippy_verdict(&clippy_output(false, true, "error: unused variable\n"));
        assert!(failed.unwrap_err().to_string().contains("unused variable"));
        // A clean exit with its output cut off, or without cargo's closing line, proves nothing.
        assert!(clippy_verdict(&clippy_output(true, false, finished)).is_err());
        assert!(clippy_verdict(&clippy_output(true, true, "")).is_err());
        assert!(clippy_verdict(&clippy_output(true, true, "Finished in a comment\n")).is_err());
        let coloured = "\u{1b}[1m\u{1b}[32m    Finished\u{1b}[0m `dev` profile in 1s\n";
        assert!(clippy_verdict(&clippy_output(true, true, coloured)).is_ok());
    }

    #[test]
    fn android_build_is_a_release_apk_for_arm64_only() {
        let args = apk_build_args();
        assert_eq!(
            args[..5],
            ["--filter", "@earshot/android", "tauri", "android", "build"]
        );
        assert!(args.windows(2).any(|w| w == ["--target", "aarch64"]));
        assert!(args.contains(&"--apk"));
        // llama-cpp-sys-2 is a root of the app's cargo build (after `--`), so its dep-info names
        // the llama.cpp build the app links (T10.4f).
        assert!(args.ends_with(&["--", "-p", "llama-cpp-sys-2"]));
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
    fn android_release_manifest_asks_for_internet_and_nothing_new() {
        // Exactly the recording permissions (T10.3) plus INTERNET, used only for model
        // downloads through `earshot-net` over the manifest's hosts (T10.4g, PLAN D26).
        let main = crate::repo_root()
            .join(r"apps\android\src-tauri\gen\android\app\src\main\AndroidManifest.xml");
        let text = std::fs::read_to_string(&main).unwrap();
        assert!(text.contains("<application"), "{}", main.display());
        let mut permissions: Vec<&str> = text
            .split("<uses-permission")
            .skip(1)
            .map(|e| {
                let at = e.find("android:name=\"").expect("a named permission") + 14;
                &e[at..at + e[at..].find('"').unwrap()]
            })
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
            "{}",
            main.display()
        );
        // No other kind of permission element (a `uses-permission-sdk-23` would add one).
        assert_eq!(text.matches("uses-permission").count(), permissions.len());
        // Plain http stays off in release builds (the debug build's dev server only).
        let gradle = std::fs::read_to_string(
            crate::repo_root().join(r"apps\android\src-tauri\gen\android\app\build.gradle.kts"),
        )
        .unwrap();
        assert!(gradle.contains("manifestPlaceholders[\"usesCleartextTraffic\"] = \"false\""));
        let release = &gradle[gradle
            .find("getByName(\"release\")")
            .expect("a release block")..];
        assert!(
            !release.contains("usesCleartextTraffic\"] = \"true\""),
            "release builds allow plain http"
        );
        // Debug builds keep it, for the dev server.
        let debug = crate::repo_root()
            .join(r"apps\android\src-tauri\gen\android\app\src\debug\AndroidManifest.xml");
        let debug = std::fs::read_to_string(&debug).unwrap();
        assert!(debug.contains("android.permission.INTERNET"));
        // No raw control bytes in either manifest (a PowerShell backtick-t once ate a "t").
        for text in [&text, &debug] {
            assert!(
                !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r')),
                "a manifest holds a control character"
            );
        }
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

    #[test]
    fn android_apk_carries_onnx_runtime_llamas_set_one_libcxx_and_the_notices() {
        // T10.4f: exactly these beside the app's own library, in arm64-v8a only, and ONNX
        // Runtime's licence and notices under one fixed folder.
        assert_eq!(
            carried_names(),
            [
                "libc++_shared.so",
                "libggml-base.so",
                "libggml-cpu.so",
                "libggml.so",
                "libllama.so",
                "libonnxruntime.so",
            ]
        );
        assert_eq!(
            expected_entries(),
            [
                "assets/licences/onnxruntime/LICENSE",
                "assets/licences/onnxruntime/ThirdPartyNotices.txt",
                // T10.6d: the APK's own third-party notices.
                "assets/licences/third-party-notices.txt",
                "lib/arm64-v8a/libc++_shared.so",
                "lib/arm64-v8a/libearshot_android_lib.so",
                "lib/arm64-v8a/libggml-base.so",
                "lib/arm64-v8a/libggml-cpu.so",
                "lib/arm64-v8a/libggml.so",
                "lib/arm64-v8a/libllama.so",
                "lib/arm64-v8a/libonnxruntime.so",
            ]
        );
        assert_eq!(apk_entry(LIBCXX), "lib/arm64-v8a/libc++_shared.so");
        assert!(LIBRARY_ENTRY.starts_with(LIB_DIR));
        assert!(
            libcxx_path(Path::new(r"C:\ndk"))
                .ends_with(r"sysroot\usr\lib\aarch64-linux-android\libc++_shared.so")
        );
        let root = Path::new(r"C:\repo");
        assert!(jni_libs_dir(root).ends_with(r"app\src\main\jniLibs\arm64-v8a"));
        let main = gradle_main_dir(root);
        assert_eq!(
            placed_path(&main, "lib/arm64-v8a/libllama.so"),
            jni_libs_dir(root).join("libllama.so")
        );
        assert_eq!(
            placed_path(&main, "assets/licences/onnxruntime/LICENSE"),
            main.join(r"assets\licences\onnxruntime\LICENSE")
        );
    }

    #[test]
    fn android_apk_entries_must_be_exactly_the_expected_ones_and_deflated() {
        use crate::archive::{ZIP_DEFLATED, ZIP_STORED};
        let mut entries: Vec<(String, usize)> = expected_entries()
            .into_iter()
            .map(|n| (n, ZIP_DEFLATED))
            .collect();
        entries.push(("classes.dex".to_owned(), ZIP_DEFLATED));
        entries.push(("resources.arsc".to_owned(), ZIP_STORED));
        assert!(
            entry_problems(&entries).is_empty(),
            "{:?}",
            entry_problems(&entries)
        );
        // Another ABI, a stray library, a stray notice, a missing one and a repeat all fail.
        let mut bad = entries.clone();
        bad.retain(|(n, _)| n != "lib/arm64-v8a/libllama.so");
        for n in [
            "lib/x86_64/libonnxruntime.so",
            "lib/arm64-v8a/libextra.so",
            "assets/licences/other/LICENSE",
            "lib/arm64-v8a/libggml.so",
        ] {
            bad.push((n.to_owned(), ZIP_DEFLATED));
        }
        let problems = entry_problems(&bad);
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert!(
            problems
                .contains(&"lib/x86_64/libonnxruntime.so is not expected in the APK".to_owned())
        );
        assert!(problems.contains(&"lib/arm64-v8a/libllama.so is missing from the APK".to_owned()));
        assert!(problems.contains(&"lib/arm64-v8a/libggml.so appears twice in the APK".to_owned()));
        // A stored library means Android would not extract it.
        let mut stored = entries.clone();
        for e in &mut stored {
            if e.0 == "lib/arm64-v8a/libonnxruntime.so" {
                e.1 = ZIP_STORED;
            }
        }
        let problems = entry_problems(&stored);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("libonnxruntime.so is not deflated"),
            "{problems:?}"
        );
    }

    #[test]
    fn android_carried_files_are_the_manifests_pinned_members() {
        let root = crate::repo_root();
        // ONNX Runtime's library: xtask's own manifest, never the one the app embeds.
        let build = crate::manifest::Manifest::load(&root.join(BUILD_MANIFEST)).unwrap();
        let arts = build.select(&[ORT_SET.to_owned()]).unwrap();
        let [aar] = arts.as_slice() else {
            panic!(
                "{BUILD_MANIFEST} set {ORT_SET} holds {} artefacts",
                arts.len()
            )
        };
        assert_eq!(aar.id, ORT_ARTEFACT);
        let libs: Vec<&str> = aar
            .extract
            .as_ref()
            .unwrap()
            .members
            .iter()
            .map(|mm| mm.path.as_str())
            .filter(|p| p.ends_with(".so"))
            .collect();
        assert_eq!(libs, [ORT_MEMBER]);
        assert!(ORT_MEMBER.ends_with("/libonnxruntime.so"));
        // The notices: pinned members of models/manifest.toml's Windows zip.
        let models = crate::manifest::Manifest::load(&crate::models::manifest_path(&root)).unwrap();
        let arts = models.select(&[ORT_SET.to_owned()]).unwrap();
        let [zip] = arts.as_slice() else {
            panic!("models set {ORT_SET} holds {} artefacts", arts.len())
        };
        assert_eq!(zip.id, NOTICES_ARTEFACT);
        let members: Vec<&str> = zip
            .extract
            .as_ref()
            .unwrap()
            .members
            .iter()
            .map(|mm| mm.path.as_str())
            .collect();
        for (member, entry) in NOTICES {
            assert!(members.contains(&member), "{member}");
            assert!(entry.starts_with(NOTICES_DIR), "{entry}");
        }
    }

    #[test]
    fn android_onnx_runtime_is_microsofts_aar_from_maven_central() {
        // T10.4f (PLAN D17, the owner 2026-11-29): only from Maven Central, at the desktop's
        // version, pinned in xtask's own manifest (Maven Central its only host).
        let m = crate::manifest::Manifest::load(&crate::repo_root().join(BUILD_MANIFEST)).unwrap();
        assert_eq!(m.hosts, ["repo1.maven.org"]);
        assert!(m.redirect_hosts.is_empty());
        let a = m
            .artefacts
            .iter()
            .find(|a| a.id == ORT_ARTEFACT)
            .expect("onnxruntime-android");
        assert_eq!(
            a.url,
            "https://repo1.maven.org/maven2/com/microsoft/onnxruntime/onnxruntime-android/1.31.0/onnxruntime-android-1.31.0.aar"
        );
        assert_eq!(a.licence, "MIT");
        let sha1 = a
            .publisher_checksum
            .as_deref()
            .and_then(|c| c.strip_prefix("maven-central-sha1:"))
            .unwrap_or_else(|| panic!("{:?}", a.publisher_checksum));
        assert_eq!(sha1.len(), 40, "{sha1}");
        assert!(
            sha1.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{sha1}"
        );
        assert_eq!(a.extract.as_ref().expect("extracted").format, "zip");
        // Its paths do not collide with the models manifest's, which shares the models folder.
        let models =
            crate::manifest::Manifest::load(&crate::models::manifest_path(&crate::repo_root()))
                .unwrap();
        let into = &a.extract.as_ref().unwrap().into;
        for b in &models.artefacts {
            assert_ne!(b.path, a.path, "{}", b.id);
            assert!(
                b.extract.as_ref().is_none_or(|x| &x.into != into),
                "{}",
                b.id
            );
        }
    }

    #[test]
    fn android_build_needs_real_folders() {
        let dir = std::env::temp_dir().join(format!(
            "earshot-xtask-realdir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real = dir.join("real");
        require_real_dir(&real).unwrap();
        assert!(real.is_dir());
        require_real_dir(&real).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(require_real_dir(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "junctions are Windows folders")]
    fn android_build_refuses_a_junction_for_a_folder() {
        let dir = std::env::temp_dir().join(format!(
            "earshot-xtask-junction-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        // A junction (made without privileges) is refused although it resolves to a folder.
        let link = dir.join("junction");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(link.is_dir());
        let e = require_real_dir(&link).unwrap_err().to_string();
        assert!(e.contains("real folder"), "{e}");
        std::process::Command::new("cmd")
            .args(["/c", "rmdir"])
            .arg(&link)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn android_placed_files_are_ignored_by_git() {
        // The placed libraries and notices are build output: never committed (ground rule 9).
        let ignore = std::fs::read_to_string(
            crate::repo_root().join(r"apps\android\src-tauri\gen\android\app\.gitignore"),
        )
        .unwrap();
        assert!(ignore.lines().any(|l| l == "/src/main/jniLibs/**/*.so"));
        assert!(ignore.lines().any(|l| l == "/src/main/assets/licences/"));
    }

    #[test]
    fn android_merged_manifest_must_extract_native_libraries() {
        assert!(extracts_native_libs(
            "<application android:extractNativeLibs=\"true\" android:label=\"x\">"
        ));
        assert!(!extracts_native_libs(
            "<application android:extractNativeLibs=\"false\">"
        ));
        assert!(!extracts_native_libs("<application android:label=\"x\">"));
        assert!(!extracts_native_libs(
            "<a android:extractNativeLibs=\"true\"/><b android:extractNativeLibs=\"false\"/>"
        ));
        assert!(
            merged_release_manifest(Path::new(r"C:\repo"))
                .ends_with(r"universalRelease\processUniversalReleaseManifest\AndroidManifest.xml")
        );
    }

    fn file(entry: &str, sha: &str) -> Carried {
        Carried {
            entry: entry.to_owned(),
            source: PathBuf::from(r"C:\src\x"),
            sha256: sha.to_owned(),
        }
    }

    #[test]
    fn android_carried_problems_names_missing_and_changed_files() {
        let want = [
            file("lib/arm64-v8a/libllama.so", "aa"),
            file("lib/arm64-v8a/libonnxruntime.so", "bb"),
        ];
        let all_there = |e: &str| match e {
            "lib/arm64-v8a/libllama.so" => Some("aa".to_owned()),
            "lib/arm64-v8a/libonnxruntime.so" => Some("bb".to_owned()),
            _ => None,
        };
        assert!(carried_problems(&want, all_there).is_empty());
        let problems = carried_problems(&want, |e| {
            (e == "lib/arm64-v8a/libllama.so").then(|| "cc".to_owned())
        });
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("libllama.so has SHA-256 cc, expected aa"));
        assert_eq!(problems[1], "lib/arm64-v8a/libonnxruntime.so is missing");
    }

    #[test]
    fn android_place_copies_replaces_and_checks_and_strays_go() {
        let dir = std::env::temp_dir().join(format!(
            "earshot-xtask-place-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src = dir.join("src");
        let main = dir.join("main");
        std::fs::create_dir_all(&src).unwrap();
        let a = src.join("liba.so");
        std::fs::write(&a, b"first").unwrap();
        let carried = Carried {
            entry: "lib/arm64-v8a/liba.so".to_owned(),
            source: a.clone(),
            sha256: crate::bench_meeting::sha256_hex(b"first"),
        };
        let placed = main.join(r"jniLibs\arm64-v8a\liba.so");
        place(&main, std::slice::from_ref(&carried)).unwrap();
        assert_eq!(std::fs::read(&placed).unwrap(), b"first");
        // A stale copy is replaced.
        std::fs::write(&placed, b"stale").unwrap();
        place(&main, std::slice::from_ref(&carried)).unwrap();
        assert_eq!(std::fs::read(&placed).unwrap(), b"first");
        // A source whose bytes are not the expected ones is refused after the copy.
        let wrong = Carried {
            sha256: crate::bench_meeting::sha256_hex(b"other"),
            ..carried
        };
        let e = place(&main, &[wrong]).unwrap_err().to_string();
        assert!(e.contains("after the copy"), "{e}");
        // Strays go; what is kept stays; a folder is refused.
        let jni = main.join(r"jniLibs\arm64-v8a");
        std::fs::write(jni.join("libstray.so"), b"x").unwrap();
        assert_eq!(
            remove_strays(&jni, &["liba.so".to_owned()]).unwrap(),
            ["libstray.so"]
        );
        assert!(placed.is_file() && !jni.join("libstray.so").exists());
        std::fs::create_dir(jni.join("sub")).unwrap();
        assert!(remove_strays(&jni, &["liba.so".to_owned()]).is_err());
        assert!(remove_strays(&dir.join("absent"), &[]).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const NM: &str = "
0000000000012340 T Java_a_B_kept
0000000000012400 W weak_fn@@V1
0000000000012500 D some_data
0000000000012600 T ggml_init
0000000000012700 T gguf_get_val
0000000000012800 T _ZNSt6__ndk112basic_stringIcEC2Ev
                 U imported
";

    #[test]
    fn android_symbols_find_ggml_exports_and_a_second_libcxx() {
        let exports = nm_exports(NM);
        assert!(exports.contains("weak_fn"));
        assert!(exports.contains("some_data"));
        assert!(
            !exports.contains("imported"),
            "undefined rows are not exports"
        );
        assert_eq!(ggml_exports(&exports), ["ggml_init", "gguf_get_val"]);
        let libcxx = nm_exports("0000000000001000 T _ZNSt6__ndk112basic_stringIcEC2Ev\n");
        assert_eq!(
            shared_with_libcxx(&exports, &libcxx),
            ["_ZNSt6__ndk112basic_stringIcEC2Ev"]
        );
        let clean = nm_exports("0000000000012340 T Java_a_B_kept\n");
        assert!(ggml_exports(&clean).is_empty());
        assert!(shared_with_libcxx(&clean, &libcxx).is_empty());
    }

    #[test]
    fn android_apk_path_scan_reads_every_entry_decompressed_in_both_encodings() {
        use crate::bundle::notices::OWN_COPYRIGHT;
        use crate::bundle::paths::{NeedleKind, Needles};
        // The owner's name comes from the allowed sentence itself and the home folder is built at
        // run time, so no build path is written out in this file.
        let name = OWN_COPYRIGHT.rsplit(' ').next().unwrap();
        let home = format!(r"D:\{}\{name}", "home");
        let needles = Needles::new(name, &home).unwrap();
        let wide = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let utf8 = format!(r"panicked at {home}\.cargo\registry\src\x.rs").into_bytes();
        let utf16 = wide(&format!(r"{home}\AppData\x.pdb"));
        // Deflated, with the path only in the decompressed bytes.
        let deflated = [
            b"\x00ELF".repeat(500),
            format!("{}/.cargo/x.rs", home.replace('\\', "/")).into_bytes(),
            b"\x00ELF".repeat(500),
        ]
        .concat();
        let allowed = format!("MIT License\n\n{OWN_COPYRIGHT}\n").into_bytes();
        let dir = std::env::temp_dir().join(format!("earshot-apk-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("app.apk");
        let spec = |entry: &'static str, bytes: &'static [u8], deflate: bool| {
            (entry, bytes, deflate, 0o100_644u32, 0u16)
        };
        let leak = |v: Vec<u8>| -> &'static [u8] { Box::leak(v.into_boxed_slice()) };
        let clean = [
            spec("AndroidManifest.xml", b"<manifest/>", true),
            spec("assets/LICENSE.txt", leak(allowed.clone()), true),
            spec(
                "lib/arm64-v8a/libearshot_android.so",
                b"\x7fELF /proc/self",
                false,
            ),
        ];
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&clean)).unwrap();
        assert_eq!(check_apk_paths(&apk, &needles).unwrap(), 3);
        let planted = [
            ("lib/arm64-v8a/libggml.so", leak(utf8), false),
            ("classes.dex", leak(utf16), false),
            ("lib/arm64-v8a/libllama.so", leak(deflated.clone()), true),
        ];
        for (entry, bytes, deflate) in planted {
            let mut entries = clean.to_vec();
            entries.push(spec(entry, bytes, deflate));
            let z = crate::archive::tests::zip_bytes(&entries);
            if deflate {
                // The path is not in the archive's own bytes: only decompressing finds it.
                assert!(!z.windows(6).any(|w| w == b".cargo"), "{entry}");
            }
            std::fs::write(&apk, &z).unwrap();
            let (scanned, found) = apk_path_findings(&apk, &needles).unwrap();
            assert_eq!(scanned, 4, "{entry}");
            // A stored entry's path is in the file's own bytes as well; a deflated one's is not.
            let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
            let mut want = vec![Path::new(entry)];
            if !deflate {
                want.push(Path::new(RAW_BYTES_FINDING));
            }
            assert_eq!(files, want, "{entry}: {found:?}");
            assert!(found[0].kinds.contains(&NeedleKind::HomeFolder), "{entry}");
            let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
            assert!(err.contains(entry) && err.contains("home folder"), "{err}");
            // The clean remedy comes only with a llama.cpp library among the findings.
            let llama = entry.starts_with("lib/");
            assert_eq!(err.contains(LLAMA_FINDING_REMEDY), llama, "{entry}: {err}");
        }
        // A path in an entry's name, and one in the zip's comment (in no entry at all).
        let mut entries = clean.to_vec();
        let named: &'static str =
            Box::leak(format!("assets/{}/x.txt", home.replace('\\', "/")).into_boxed_str());
        entries.push(spec(named, b"clean", true));
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&entries)).unwrap();
        let (_, found) = apk_path_findings(&apk, &needles).unwrap();
        let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
        assert_eq!(
            files,
            [Path::new(ENTRY_NAMES_FINDING), Path::new(RAW_BYTES_FINDING)],
            "{found:?}"
        );
        let mut z = crate::archive::tests::zip_bytes(&clean);
        let comment = format!(r"built in {home}\src").into_bytes();
        z.truncate(z.len() - 2);
        z.extend_from_slice(&u16::try_from(comment.len()).unwrap().to_le_bytes());
        z.extend_from_slice(&comment);
        std::fs::write(&apk, &z).unwrap();
        let (scanned, found) = apk_path_findings(&apk, &needles).unwrap();
        assert_eq!(scanned, 3);
        let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
        assert_eq!(files, [Path::new(RAW_BYTES_FINDING)], "{found:?}");
        let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
        assert!(!err.contains(LLAMA_FINDING_REMEDY), "{err}");
        // A valid zip with no entries is refused: it proves nothing.
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&[])).unwrap();
        assert_eq!(apk_path_findings(&apk, &needles).unwrap().0, 0);
        let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
        assert!(err.contains("holds no entries"), "{err}");
        // The name alone, outside the allowed sentence, is found too.
        let mut entries = clean.to_vec();
        let lower = leak(format!("by {}", name.to_lowercase()).into_bytes());
        entries.push(spec("res/raw/x.bin", lower, true));
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&entries)).unwrap();
        let (_, found) = apk_path_findings(&apk, &needles).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kinds, [NeedleKind::UserName]);
        // An unreadable or missing archive fails; nothing goes unscanned.
        std::fs::write(&apk, b"not a zip").unwrap();
        assert!(check_apk_paths(&apk, &needles).is_err());
        assert!(check_apk_paths(&dir.join("missing.apk"), &needles).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn android_apk_build_runs_the_path_scan_and_sets_a_failed_apk_aside() {
        let checked = function_body("fn build_checked(");
        assert!(
            checked
                .contains("check_apk_paths(apk, &crate::bundle::paths::Needles::of_this_user()?)?"),
            "{checked}"
        );
        let build = function_body("pub fn build(");
        assert!(
            build.contains("match build_checked(root, &ndk, &apk)"),
            "{build}"
        );
        assert!(build.contains("set_aside_unverified(&apk)"), "{build}");
        assert!(build.contains("unverified_path(&apk)"), "{build}");
        // The setting aside itself.
        let dir = std::env::temp_dir().join(format!("earshot-apk-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("app.apk");
        assert_eq!(set_aside_unverified(&apk).unwrap(), None);
        std::fs::write(unverified_path(&apk), b"older").unwrap();
        std::fs::write(&apk, b"failed").unwrap();
        let aside = set_aside_unverified(&apk).unwrap().unwrap();
        assert_eq!(aside, dir.join("app.apk.unverified"));
        assert!(!apk.exists());
        assert_eq!(std::fs::read(&aside).unwrap(), b"failed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
