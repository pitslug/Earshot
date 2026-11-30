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

pub mod icon;
pub mod notices;

/// Deadline of one APK build: a cold one downloads Gradle and its plugins and compiles Tauri.
const APK_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Deadline of the symbol listing of the built library.
const READELF_TIMEOUT: Duration = Duration::from_secs(120);

/// The Rust sources (repo-relative) holding every JNI entry point the phone's library must
/// export: each `pub extern "system" fn Java_*` in them. A new Android adapter with JNI entry
/// points joins this list (`android_jni_sources_list_every_file_with_a_jni_entry_point`).
pub const JNI_SOURCES: [&str; 5] = [
    "apps/android/src-tauri/src/background_jni.rs",
    "crates/earshot-capture-android/src/android.rs",
    "crates/earshot-device-android/src/android.rs",
    "crates/earshot-keystore-android/src/android.rs",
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
/// The build runs it on the unsigned APK Gradle writes. Signing comes later and adds bytes that
/// scan never saw (the APK signing block, and with v1 signing `META-INF/<ALIAS>.SF`, `.RSA` and
/// the like, which can carry the certificate's names): [`scan`] runs the same scan on the signed
/// file before it leaves the owner's devices (T10.6h).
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

/// Whether the private names list (`public_guard`'s, [`crate::public_guard::LIST_ENV`] or its
/// place under the home folder) took part in a [`scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamesList {
    /// The list was read and every place was checked against its `entries`.
    Checked { entries: usize },
    /// No list, or an empty one: only the running account's name and home folder were checked.
    Absent { reason: String },
}

impl std::fmt::Display for NamesList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checked { entries } => {
                write!(
                    f,
                    "the private names list was present and checked ({entries} entries)"
                )
            }
            Self::Absent { reason } => write!(
                f,
                "the private names list was NOT present ({reason}): only the running account's \
                 name and home folder were checked"
            ),
        }
    }
}

/// What a passing [`scan`] covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanReport {
    /// Entries scanned.
    pub entries: usize,
    /// Whether the private names list took part.
    pub names_list: NamesList,
    /// Each pinned notice whose names-list hits were allowed ([`ListFindings::allowed`]).
    pub allowed: Vec<(String, usize)>,
}

impl ScanReport {
    /// What [`ScanReport::allowed`] says, in counts and file names only (never a list entry).
    #[must_use]
    pub fn allowed_text(&self) -> String {
        if self.allowed.is_empty() {
            return "no names-list hit was allowed".to_owned();
        }
        let total: usize = self.allowed.iter().map(|(_, n)| n).sum();
        let files: Vec<String> = self
            .allowed
            .iter()
            .map(|(entry, n)| format!("{entry} ({n})"))
            .collect();
        format!(
            "{total} names-list hits allowed, only inside third-party notices whose bytes match \
             their pins in models/manifest.toml: {}",
            files.join(", ")
        )
    }
}

/// The SHA-256 pin of each notice the APK carries ([`NOTICES`]), as `(APK entry, sha256)` in
/// [`NOTICES`] order, read from the members of [`NOTICES_ARTEFACT`] in set [`ORT_SET`] of
/// `models/manifest.toml`: the same pins the build checks the carried files against, never a
/// second copy. Nothing is fetched.
///
/// # Errors
/// An unreadable manifest, no such artefact in the set, or a notice that is not a pinned member.
pub fn notice_pins(root: &Path) -> Result<Vec<(String, String)>> {
    let file = crate::models::manifest_path(root);
    let m = crate::manifest::Manifest::load(&file)?;
    let arts: Vec<&crate::manifest::Artefact> = m
        .select(&[ORT_SET.to_owned()])?
        .into_iter()
        .filter(|a| a.id == NOTICES_ARTEFACT)
        .collect();
    let [art] = arts.as_slice() else {
        bail!(
            "{} has no {NOTICES_ARTEFACT} in set {ORT_SET}",
            file.display()
        );
    };
    let extract = art
        .extract
        .as_ref()
        .with_context(|| format!("{NOTICES_ARTEFACT} is not extracted"))?;
    NOTICES
        .iter()
        .map(|(member, entry)| {
            let mm = extract
                .members
                .iter()
                .find(|mm| mm.path == *member)
                .with_context(|| {
                    format!("{member} is not a pinned member of {NOTICES_ARTEFACT}")
                })?;
            Ok(((*entry).to_owned(), mm.sha256.clone()))
        })
        .collect()
}

/// What [`apk_list_findings`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFindings {
    /// Each place holding an entry of the list, as `names list line <n> in <place>`.
    pub hits: Vec<String>,
    /// Each pinned notice that held entries of the list and was allowed, with how many list
    /// lines it held: counts and APK entry names only.
    pub allowed: Vec<(String, usize)>,
}

/// The places in the APK at `apk` that hold an entry of `list` by `public_guard`'s rule
/// ([`crate::public_guard::hits_in_bytes`]: whole words, any case, UTF-8 and UTF-16), as
/// `names list line <n> in <place>`: each entry decompressed, the entry names
/// ([`ENTRY_NAMES_FINDING`]) and the file's own bytes ([`RAW_BYTES_FINDING`]). A place whose
/// name holds an entry is shown as [`crate::public_guard::safe_label`] shows it, so no list text
/// is ever printed.
///
/// The one allowance (T10.6h, the owner 2026-11-29): an entry named in `notices` (`(APK entry,
/// sha256)`, [`notice_pins`]) whose decompressed bytes match its pin is a third-party notice
/// carried byte for byte from its pinned upstream source, so its hits are counted in
/// [`ListFindings::allowed`] instead, and its stored data is masked with zeros in the raw view
/// (only that entry's own byte range: its local header, every other entry and everything
/// between entries are still read; a zero can only end a word, never join two). Entry names are
/// never allowed, and a notice whose bytes differ from its pin, or the same text in any other
/// entry, is a hit like any other.
///
/// # Errors
/// As [`apk_path_findings`].
pub fn apk_list_findings(
    apk: &Path,
    list: &[crate::public_guard::Entry],
    notices: &[(String, String)],
) -> Result<ListFindings> {
    use crate::public_guard::{hits_in_bytes, safe_label};
    let raw = std::fs::read(apk).with_context(|| format!("read {}", apk.display()))?;
    let mut out = ListFindings::default();
    let mut names = String::new();
    let mut masked: Vec<std::ops::Range<usize>> = Vec::new();
    let at = |found: &mut Vec<String>, place: &str, bytes: &[u8]| {
        for line in hits_in_bytes(bytes, list) {
            found.push(format!(
                "names list line {line} in {}",
                safe_label(place, list)
            ));
        }
    };
    crate::archive::each_zip_entry_at(
        std::io::Cursor::new(&raw),
        PATH_SCAN_MAX_BYTES,
        |name, bytes, data| {
            names.push_str(name);
            names.push('\n');
            let range = usize::try_from(data.range.start)?..usize::try_from(data.range.end)?;
            // The reader read exactly this range (a deflate stream ending at its end), and a
            // stored entry's range must hold exactly the hashed bytes: only then is the masked
            // range the pinned notice and nothing else. The stored comparison is redundant
            // today (the reader refuses a stored entry whose compressed size is not its size,
            // so its range is the bytes it returned) and stays as a defensive check.
            let whole = match data.method {
                crate::archive::ZIP_STORED => raw.get(range.clone()) == Some(bytes),
                crate::archive::ZIP_DEFLATED => raw.get(range.clone()).is_some(),
                _ => false,
            };
            let pinned = whole
                && notices.iter().any(|(entry, sha)| {
                    entry == name
                        && crate::download::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes))
                            .eq_ignore_ascii_case(sha)
                });
            if pinned {
                let lines = hits_in_bytes(bytes, list).len();
                if lines > 0 {
                    out.allowed.push((name.to_owned(), lines));
                }
                masked.push(range);
            } else {
                at(&mut out.hits, name, bytes);
            }
            Ok(())
        },
    )
    .with_context(|| format!("scan {} against the private names list", apk.display()))?;
    at(&mut out.hits, ENTRY_NAMES_FINDING, names.as_bytes());
    let mut view = raw.clone();
    for range in &masked {
        view[range.clone()].fill(0);
    }
    let mut lines = hits_in_bytes(&view, list);
    lines.extend(edge_hits(&raw, &masked, list));
    lines.sort_unstable();
    lines.dedup();
    for line in lines {
        out.hits.push(format!(
            "names list line {line} in {}",
            safe_label(RAW_BYTES_FINDING, list)
        ));
    }
    Ok(out)
}

/// The list lines found across an edge of a masked range in the unmasked `raw` bytes and in
/// neither side alone: a word made of bytes just outside a pinned notice's data and its first
/// or last bytes (T10.6h's review). The window reaches [`crate::public_guard::longest_entry_bytes`]
/// either side of each edge. A line that straddles an edge while the same line also lies whole
/// inside that edge's notice side is not found again here; the outside side is always scanned
/// in the masked view.
fn edge_hits(
    raw: &[u8],
    masked: &[std::ops::Range<usize>],
    list: &[crate::public_guard::Entry],
) -> Vec<usize> {
    use crate::public_guard::hits_in_bytes;
    let reach = crate::public_guard::longest_entry_bytes(list);
    let mut found = Vec::new();
    for range in masked {
        for edge in [range.start, range.end] {
            let lo = edge.saturating_sub(reach);
            let hi = edge.saturating_add(reach).min(raw.len());
            let (before, after) = (&raw[lo..edge], &raw[edge..hi]);
            let mut alone = hits_in_bytes(before, list);
            alone.extend(hits_in_bytes(after, list));
            found.extend(
                hits_in_bytes(&raw[lo..hi], list)
                    .into_iter()
                    .filter(|line| !alone.contains(line)),
            );
        }
    }
    found
}

/// [`scan`] with its needles, names list and notice pins given: [`check_apk_paths`] (with no
/// allowance: the account's name and home folder fail in any file) and [`apk_list_findings`]
/// when `list` holds entries. Both run whatever the other finds, and an error says whether the
/// list took part.
///
/// # Errors
/// As [`check_apk_paths`] and [`apk_list_findings`]; any finding of either.
pub fn scan_with(
    apk: &Path,
    needles: &crate::bundle::paths::Needles,
    list: std::result::Result<Vec<crate::public_guard::Entry>, String>,
    notices: &[(String, String)],
) -> Result<ScanReport> {
    let paths = check_apk_paths(apk, needles);
    let (names_list, found) = match list {
        Ok(list) => (
            NamesList::Checked {
                entries: list.len(),
            },
            apk_list_findings(apk, &list, notices)?,
        ),
        Err(reason) => (NamesList::Absent { reason }, ListFindings::default()),
    };
    let hits = found.hits;
    let listed = if hits.is_empty() {
        String::new()
    } else {
        format!(
            "{} holds entries of the private names list in {} places: {}",
            apk.display(),
            hits.len(),
            hits.join("; ")
        )
    };
    match (paths, listed.is_empty()) {
        (Ok(entries), true) => Ok(ScanReport {
            entries,
            names_list,
            allowed: found.allowed,
        }),
        (Ok(_), false) => bail!("{listed} ({names_list})"),
        (Err(e), true) => Err(e.context(format!("{names_list}"))),
        (Err(e), false) => Err(e.context(format!("{listed} ({names_list})"))),
    }
}

/// `cargo xtask android scan <apk>` (T10.6h): the build's scan ([`check_apk_paths`]) with the
/// running account's name and home folder, plus `public_guard`'s private names list when it is
/// present ([`apk_list_findings`]), on any APK file as given, signed or not. A signed APK
/// carries bytes the build's own scan never saw (the APK signing block, and with v1 signing
/// `META-INF/<ALIAS>.SF`, `.RSA` and the like, which can hold a certificate's subject or key
/// alias), so the signed file is scanned this way before it leaves the owner's devices. No
/// certificate line is allowed: a name there fails like any other, and allowing exact
/// certificate bytes is the owner's decision. The file is never moved.
///
/// # Errors
/// As [`scan_with`]; this user's name or home folder unreadable; a names list that exists but
/// cannot be read.
pub fn scan(apk: &Path) -> Result<ScanReport> {
    let config = crate::public_guard::Config::from_env(false);
    let list = crate::public_guard::read_list(config.list_path.as_deref())?;
    let pins = notice_pins(&crate::repo_root())?;
    scan_with(
        apk,
        &crate::bundle::paths::Needles::of_this_user()?,
        list,
        &pins,
    )
}

/// The whole `cargo xtask android scan <apk>`: prints the APK's signing certificates' subject
/// and issuer to the terminal ([`signing_certificates`]; why not, when they cannot be read),
/// then runs [`scan`] and prints what it covered. The names are printed so the person signing
/// sees what the certificate says: the scan judges them only by its own needles and list.
///
/// # Errors
/// As [`scan`].
pub fn scan_command(apk: &Path) -> Result<()> {
    match signing_certificates(apk) {
        Ok(certs) => {
            for (i, (subject, issuer)) in certs.iter().enumerate() {
                eprintln!("xtask android scan: signer #{} subject: {subject}", i + 1);
                eprintln!("xtask android scan: signer #{} issuer:  {issuer}", i + 1);
            }
        }
        Err(e) => eprintln!("xtask android scan: no signing certificate read: {e:#}"),
    }
    let report = scan(apk)?;
    eprintln!(
        "xtask android scan: none of the {} entries of {}, their names or the file's own bytes \
         names the account running this scan or its home folder; {}",
        report.entries,
        apk.display(),
        report.names_list
    );
    eprintln!("xtask android scan: {}", report.allowed_text());
    Ok(())
}

/// Deadline of one `apksigner verify`.
const APKSIGNER_TIMEOUT: Duration = Duration::from_secs(120);

/// The SDK's `apksigner` under the newest `build-tools` version of `sdk`.
#[must_use]
pub fn find_apksigner(sdk: &Path) -> Option<PathBuf> {
    let tools = sdk.join("build-tools");
    let names = std::fs::read_dir(&tools)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok());
    let dir = tools.join(crate::doctor::latest_version(names)?);
    let exe = dir.join(if cfg!(windows) {
        "apksigner.bat"
    } else {
        "apksigner"
    });
    exe.is_file().then_some(exe)
}

/// Every certificate in PEM text (`-----BEGIN CERTIFICATE-----` blocks), decoded; a block that
/// is not base64 is left out.
#[must_use]
pub fn pem_certificates(text: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
        let body = &rest[start + "-----BEGIN CERTIFICATE-----".len()..];
        let Some(end) = body.find("-----END CERTIFICATE-----") else {
            break;
        };
        if let Some(der) = base64_decode(&body[..end]) {
            out.push(der);
        }
        rest = &body[end..];
    }
    out
}

/// Standard base64 with padding, white space ignored.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// One DER element of `bytes` at `at`: its tag, where its content starts and where it ends.
fn der_element(bytes: &[u8], at: usize) -> Option<(u8, usize, usize)> {
    let tag = *bytes.get(at)?;
    let first = *bytes.get(at + 1)?;
    let (len, start) = if first < 0x80 {
        (usize::from(first), at + 2)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | usize::from(*bytes.get(at + 2 + i)?);
        }
        (len, at + 2 + n)
    };
    let end = start.checked_add(len)?;
    (end <= bytes.len()).then_some((tag, start, end))
}

/// The DER elements directly inside `bytes[start..end]`, as (tag, content start, end).
fn der_children(bytes: &[u8], start: usize, end: usize) -> Option<Vec<(u8, usize, usize)>> {
    let mut out = Vec::new();
    let mut at = start;
    while at < end {
        let element = der_element(&bytes[..end], at)?;
        at = element.2;
        out.push(element);
    }
    Some(out)
}

/// A DER object identifier's content as dotted numbers (`2.5.4.3`).
fn dotted_oid(oid: &[u8]) -> String {
    let mut arcs: Vec<u64> = Vec::new();
    let mut value = 0u64;
    for &b in oid {
        value = (value << 7) | u64::from(b & 0x7f);
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let first = (value / 40).min(2);
                arcs.extend([first, value - first * 40]);
            } else {
                arcs.push(value);
            }
            value = 0;
        }
    }
    arcs.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

/// An X.501 name as a distinguished name, last stored attribute first (RFC 4514's order, as
/// `apksigner verify --print-certs` shows it), common attribute types by their short names,
/// others by their dotted object identifier.
fn der_name(bytes: &[u8], start: usize, end: usize) -> Option<String> {
    let mut parts = Vec::new();
    for (_, set_start, set_end) in der_children(bytes, start, end)? {
        for (_, seq_start, seq_end) in der_children(bytes, set_start, set_end)? {
            let inner = der_children(bytes, seq_start, seq_end)?;
            let [
                (0x06, oid_start, oid_end),
                (tag, value_start, value_end),
                ..,
            ] = inner[..]
            else {
                return None;
            };
            let oid = &bytes[oid_start..oid_end];
            let key = match oid {
                [0x55, 0x04, 0x03] => "CN".to_owned(),
                [0x55, 0x04, 0x06] => "C".to_owned(),
                [0x55, 0x04, 0x07] => "L".to_owned(),
                [0x55, 0x04, 0x08] => "ST".to_owned(),
                [0x55, 0x04, 0x0a] => "O".to_owned(),
                [0x55, 0x04, 0x0b] => "OU".to_owned(),
                _ => dotted_oid(oid),
            };
            let value = &bytes[value_start..value_end];
            let text = if tag == 0x1e {
                let (units, _) = value.as_chunks::<2>();
                char::decode_utf16(units.iter().map(|&u| u16::from_be_bytes(u)))
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect()
            } else {
                String::from_utf8_lossy(value).into_owned()
            };
            parts.push(format!("{key}={text}"));
        }
    }
    parts.reverse();
    Some(parts.join(", "))
}

/// The subject and issuer distinguished names of an X.509 certificate in DER.
#[must_use]
pub fn certificate_names(der: &[u8]) -> Option<(String, String)> {
    let (_, cert_start, cert_end) = der_element(der, 0)?;
    let (_, tbs_start, tbs_end) = *der_children(der, cert_start, cert_end)?.first()?;
    let fields = der_children(der, tbs_start, tbs_end)?;
    // An explicit version ([0]) comes first when present; then serial, signature algorithm,
    // issuer, validity, subject.
    let skip = usize::from(fields.first()?.0 == 0xa0);
    let issuer = fields.get(skip + 2)?;
    let subject = fields.get(skip + 4)?;
    Some((
        der_name(der, subject.1, subject.2)?,
        der_name(der, issuer.1, issuer.2)?,
    ))
}

/// The signing certificates of the APK at `apk`, as `apksigner verify --print-certs-pem` (the
/// SDK's newest build-tools under `ANDROID_HOME` / `ANDROID_SDK_ROOT`, with `JAVA_HOME`'s `bin`
/// first on PATH) gives them, each as (subject, issuer); for the terminal only, never a file.
///
/// # Errors
/// No SDK or `apksigner`, a run that fails, times out or is cut off (an unsigned APK does not
/// verify), or no certificate that reads.
pub fn signing_certificates(apk: &Path) -> Result<Vec<(String, String)>> {
    let sdk = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .context("ANDROID_HOME is not set")?;
    let apksigner =
        find_apksigner(Path::new(&sdk)).context("no apksigner in the SDK's build-tools")?;
    let mut cmd = Command::new(&apksigner);
    cmd.args(["verify", "--print-certs-pem"]).arg(apk);
    if let Some(java) = std::env::var_os("JAVA_HOME") {
        let old = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(Path::new(&java).join("bin")).chain(std::env::split_paths(&old));
        cmd.env("PATH", std::env::join_paths(dirs)?);
    }
    let out = run_with_timeout(&mut cmd, APKSIGNER_TIMEOUT).context("apksigner did not finish")?;
    out.require_complete("apksigner verify")?;
    ensure!(
        out.success,
        "apksigner verify failed ({}): the APK is not signed, or does not verify",
        out.status_text()
    );
    let names: Vec<(String, String)> = pem_certificates(&out.stdout)
        .iter()
        .filter_map(|der| certificate_names(der))
        .collect();
    ensure!(
        !names.is_empty(),
        "apksigner printed no certificate that reads"
    );
    Ok(names)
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
    // And the merged resources and the linked resource package, which the backup check reads.
    let resources = merged_release_resources(root);
    match std::fs::remove_dir_all(&resources) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", resources.display())),
    }
    let linked = linked_release_resources(root);
    match std::fs::remove_file(&linked) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", linked.display())),
    }
    run_apk_build(root, dir)?;
    for (path, exists) in [
        (&resources, resources.is_dir()),
        (&linked, linked.is_file()),
    ] {
        ensure!(
            exists,
            "the APK build wrote no {} (it was deleted before the build)",
            path.display()
        );
    }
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

/// The app's two backup rule files (T10.8j, PLAN 3.9), as resource names: `fullBackupContent`
/// up to Android 11 and `dataExtractionRules` from 12. Their names are ones no library uses, so
/// no library's qualified copy (`res/xml-v31/..`) can replace them without
/// [`linked_rule_problems`] seeing it. Pinned in earshot-android's `android_pins::backup`.
pub const BACKUP_RULES: &str = "earshot_no_backup_rules";
/// See [`BACKUP_RULES`].
pub const EXTRACTION_RULES: &str = "earshot_no_backup_extraction";

/// What the merged release manifest's application element must say about backup: backup off,
/// and the app's two rule files.
pub const BACKUP_ATTRIBUTES: [(&str, &str); 3] = [
    ("android:allowBackup", "false"),
    ("android:fullBackupContent", "@xml/earshot_no_backup_rules"),
    (
        "android:dataExtractionRules",
        "@xml/earshot_no_backup_extraction",
    ),
];

/// Application attributes that would bring backup back whatever [`BACKUP_ATTRIBUTES`] say.
pub const BACKUP_REFUSED: [&str; 2] = ["android:backupAgent", "android:fullBackupOnly"];

/// Attributes that would hand the app's data to something other than the app, as (element,
/// attribute): on the application `android:debuggable` (anything but absent or `"false"`:
/// `run-as` reads the data folder), and on the manifest `android:sharedUserId` (another app with
/// the same signature shares the data).
pub const DATA_REFUSED: [(&str, &str); 2] = [
    ("application", "android:debuggable"),
    ("manifest", "android:sharedUserId"),
];

/// Every storage domain of Android's backup rules
/// (developer.android.com/identity/data/autobackup).
pub const BACKUP_DOMAINS: [&str; 9] = [
    "root",
    "file",
    "database",
    "sharedpref",
    "external",
    "device_root",
    "device_file",
    "device_database",
    "device_sharedpref",
];

/// The sections of [`EXTRACTION_RULES`]: cloud backup, device transfer and the transfer to iOS
/// (Android 16 QPR2), since a mode with no rules is fully enabled.
pub const EXTRACTION_SECTIONS: [(&str, &[(&str, &str)]); 3] = [
    ("cloud-backup", &[]),
    ("device-transfer", &[]),
    ("cross-platform-transfer", &[("platform", "ios")]),
];

/// One tag of an XML text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlTag {
    /// The element's name.
    pub name: String,
    /// `</name>`.
    pub closing: bool,
    /// `<name ... />`.
    pub empty: bool,
    /// The attributes as (name, value), in order.
    pub attrs: Vec<(String, String)>,
}

/// Every tag of `xml` in order, comments and declarations left out. Attribute values are
/// single- or double-quoted, with any spacing around `=`, and may hold `>`.
///
/// # Errors
/// Text between tags, an unterminated tag, comment or value, or an attribute without a quoted
/// value, in words.
pub fn xml_tags(xml: &str) -> Result<Vec<XmlTag>, String> {
    let mut out = Vec::new();
    let mut rest = xml;
    loop {
        let Some(open) = rest.find('<') else {
            if rest.trim().is_empty() {
                return Ok(out);
            }
            return Err("text outside a tag".into());
        };
        if !rest[..open].trim().is_empty() {
            return Err("text outside a tag".into());
        }
        rest = &rest[open..];
        if let Some(c) = rest.strip_prefix("<!--") {
            let end = c.find("-->").ok_or("an unterminated comment")?;
            rest = &c[end + 3..];
            continue;
        }
        if let Some(d) = rest.strip_prefix("<?") {
            let end = d.find("?>").ok_or("an unterminated declaration")?;
            rest = &d[end + 2..];
            continue;
        }
        let closing = rest.starts_with("</");
        let body = &rest[if closing { 2 } else { 1 }..];
        let name_end = body
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .ok_or("an unterminated tag")?;
        let name = body[..name_end].to_owned();
        if name.is_empty() {
            return Err("a tag without a name".into());
        }
        let mut attrs = Vec::new();
        let mut a = &body[name_end..];
        let empty;
        loop {
            a = a.trim_start();
            if let Some(r) = a.strip_prefix("/>") {
                empty = true;
                rest = r;
                break;
            }
            if let Some(r) = a.strip_prefix('>') {
                empty = false;
                rest = r;
                break;
            }
            let eq = a
                .find('=')
                .ok_or_else(|| format!("<{name}> has an attribute without a value"))?;
            let key = a[..eq].trim();
            if key.is_empty() || key.contains(|c: char| c.is_whitespace() || "<>/\"'".contains(c)) {
                return Err(format!("<{name}> has a malformed attribute"));
            }
            let value = a[eq + 1..].trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'')
                .ok_or_else(|| format!("{key} has no quoted value"))?;
            let close = value[1..]
                .find(quote)
                .ok_or_else(|| format!("{key} has an unterminated value"))?;
            attrs.push((key.to_owned(), value[1..=close].to_owned()));
            a = &value[close + 2..];
        }
        if closing && (empty || !attrs.is_empty()) {
            return Err(format!("a malformed closing tag </{name}>"));
        }
        out.push(XmlTag {
            name,
            closing,
            empty,
            attrs,
        });
    }
}

/// The start tags named `name` in `tags`.
fn starts<'a>(tags: &'a [XmlTag], name: &str) -> Vec<&'a XmlTag> {
    tags.iter()
        .filter(|t| t.name == name && !t.closing)
        .collect()
}

/// What is wrong with a merged manifest's backup settings, empty when nothing (T10.8j):
/// exactly one manifest and one application element, each of [`BACKUP_ATTRIBUTES`] given once
/// with its value, none of [`BACKUP_REFUSED`], none of [`DATA_REFUSED`] (a debuggable of
/// `"false"` aside), and no `tools:` attribute left by a merger instruction such as
/// `tools:replace`.
#[must_use]
pub fn backup_problems(manifest: &str) -> Vec<String> {
    let tags = match xml_tags(manifest) {
        Ok(t) => t,
        Err(e) => return vec![format!("the manifest does not read: {e}")],
    };
    let (manifests, apps) = (starts(&tags, "manifest"), starts(&tags, "application"));
    let ([top], [app]) = (manifests.as_slice(), apps.as_slice()) else {
        return vec![format!(
            "{} manifest and {} application elements, expected exactly one of each",
            manifests.len(),
            apps.len()
        )];
    };
    let mut problems = Vec::new();
    for (name, want) in BACKUP_ATTRIBUTES {
        let given: Vec<&str> = app
            .attrs
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect();
        match given.as_slice() {
            [v] if *v == want => {}
            [] => problems.push(format!("{name} is missing (expected \"{want}\")")),
            _ => problems.push(format!("{name} is {given:?}, expected \"{want}\"")),
        }
    }
    for name in BACKUP_REFUSED {
        if app.attrs.iter().any(|(k, _)| k == name) {
            problems.push(format!("{name} is set: the app has no backup agent"));
        }
    }
    for (element, name) in DATA_REFUSED {
        let tag = if element == "manifest" { top } else { app };
        for (k, v) in &tag.attrs {
            if k == name && !(name == "android:debuggable" && v == "false") {
                problems.push(format!("{name}=\"{v}\" is set on the {element}"));
            }
        }
    }
    for (k, _) in &app.attrs {
        if k.starts_with("tools:") {
            problems.push(format!("{k} is left on the application by the merger"));
        }
    }
    problems
}

/// The tags a backup rule file must hold, given its root element and its sections (each a name
/// and its attributes; none for `full-backup-content`, whose excludes sit in the root): every
/// domain of [`BACKUP_DOMAINS`] excluded whole, and nothing else.
fn expected_rule_tags(root: &str, sections: &[(&str, &[(&str, &str)])]) -> Vec<XmlTag> {
    let tag = |name: &str, closing, attrs: &[(&str, &str)]| XmlTag {
        name: name.to_owned(),
        closing,
        empty: false,
        attrs: attrs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    };
    let excludes = || {
        BACKUP_DOMAINS.iter().map(|d| XmlTag {
            empty: true,
            ..tag("exclude", false, &[("domain", d), ("path", ".")])
        })
    };
    let mut out = vec![tag(root, false, &[])];
    if sections.is_empty() {
        out.extend(excludes());
    }
    for (name, attrs) in sections {
        out.push(tag(name, false, attrs));
        out.extend(excludes());
        out.push(tag(name, true, &[]));
    }
    out.push(tag(root, true, &[]));
    out
}

/// What is wrong with the text of rule file `name` ([`BACKUP_RULES`] or [`EXTRACTION_RULES`]),
/// empty when it excludes every domain from every section and holds nothing else.
#[must_use]
pub fn rule_file_problems(name: &str, text: &str) -> Vec<String> {
    let want = if name == BACKUP_RULES {
        expected_rule_tags("full-backup-content", &[])
    } else if name == EXTRACTION_RULES {
        expected_rule_tags("data-extraction-rules", &EXTRACTION_SECTIONS)
    } else {
        return vec![format!("{name} is not a backup rule file")];
    };
    match xml_tags(text) {
        Ok(tags) if tags == want => Vec::new(),
        Ok(_) => vec![format!(
            "{name} does not hold exactly the excludes of every domain from every section"
        )],
        Err(e) => vec![format!("{name} does not read: {e}")],
    }
}

/// Gradle's merged (not yet compiled) file resources of the release APK. It holds the app's own
/// and its project modules' file resources plus merged `values*`, never a library AAR's file
/// resources (those come precompiled and are only linked), so it serves only to read the text
/// of the app's rule files as the build merged them; which rule files the APK holds is read
/// from [`linked_release_resources`].
#[must_use]
pub fn merged_release_resources(root: &Path) -> PathBuf {
    root.join(
        r"apps\android\src-tauri\gen\android\app\build\intermediates\merged-not-compiled-resources\universal\release",
    )
}

/// The linked resource package of the release APK (`processUniversalReleaseResources`): every
/// resource of the app and its libraries, compiled to proto, under its full `res/<config>/`
/// path (R8 shortens the names only later, in the APK).
#[must_use]
pub fn linked_release_resources(root: &Path) -> PathBuf {
    root.join(
        r"apps\android\src-tauri\gen\android\app\build\intermediates\linked_resources_proto_format\universalRelease\processUniversalReleaseResources\linked-resources-proto-format-universalRelease.ap_",
    )
}

/// The app's own resource folder.
fn app_resources(root: &Path) -> PathBuf {
    root.join(r"apps\android\src-tauri\gen\android\app\src\main\res")
}

/// The prefix both rule files' names share, which no library's resource may use.
const RULES_PREFIX: &str = "earshot_no_backup";

/// What is wrong with the entry names of a linked resource package (T10.8j), empty when
/// nothing: among `res/<config>/<file>` entries whose file name starts with
/// [`RULES_PREFIX`], exactly `res/xml/` [`BACKUP_RULES`] and [`EXTRACTION_RULES`], so no
/// library's qualified copy (`res/xml-v31/..`) or other copy replaces one on any device.
#[must_use]
pub fn linked_rule_problems(names: &[String]) -> Vec<String> {
    let mut found: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|n| {
            n.strip_prefix("res/")
                .and_then(|r| r.rsplit_once('/'))
                .is_some_and(|(_, file)| file.starts_with(RULES_PREFIX))
        })
        .collect();
    found.sort_unstable();
    let mut want = [
        format!("res/xml/{BACKUP_RULES}.xml"),
        format!("res/xml/{EXTRACTION_RULES}.xml"),
    ];
    want.sort_unstable();
    let mut problems = Vec::new();
    for w in &want {
        if !found.contains(&w.as_str()) {
            problems.push(format!("the linked resources hold no {w}"));
        }
    }
    for f in &found {
        if !want.iter().any(|w| w == f) {
            problems.push(format!(
                "the linked resources hold {f}, a copy that replaces the app's rule file"
            ));
        }
    }
    problems
}

/// What is wrong with the merged copies of the rule files at `merged` (T10.8j), empty when
/// nothing: each in `xml/`, with the bytes of the app's own file below `app_res`, and that text
/// passes [`rule_file_problems`].
///
/// # Errors
/// A file that cannot be read.
pub fn backup_resource_problems(merged: &Path, app_res: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for name in [BACKUP_RULES, EXTRACTION_RULES] {
        let path = merged.join("xml").join(format!("{name}.xml"));
        if !path.exists() {
            problems.push(format!("the merged xml/{name}.xml is missing"));
            continue;
        }
        let merged_bytes =
            std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let own = app_res.join("xml").join(format!("{name}.xml"));
        let own_bytes = std::fs::read(&own).with_context(|| format!("read {}", own.display()))?;
        if merged_bytes != own_bytes {
            problems.push(format!(
                "the merged xml/{name}.xml is not the app's own file"
            ));
        }
        problems.extend(rule_file_problems(
            name,
            &String::from_utf8_lossy(&merged_bytes),
        ));
    }
    Ok(problems)
}

/// Fails unless the merged release manifest has nothing [`backup_problems`] finds, the linked
/// resource package nothing [`linked_rule_problems`] finds and the merged rule files nothing
/// [`backup_resource_problems`] finds.
///
/// # Errors
/// An unreadable manifest, package or rule file, or any problem.
pub fn check_backup_off(root: &Path) -> Result<()> {
    let path = merged_release_manifest(root);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let mut problems = backup_problems(&text);
    let linked = linked_release_resources(root);
    let file =
        std::fs::File::open(&linked).with_context(|| format!("open {}", linked.display()))?;
    let names: Vec<String> = crate::archive::zip_entries(std::io::BufReader::new(file))
        .with_context(|| format!("read {}", linked.display()))?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    problems.extend(linked_rule_problems(&names));
    problems.extend(backup_resource_problems(
        &merged_release_resources(root),
        &app_resources(root),
    )?);
    ensure!(
        problems.is_empty(),
        "the release build would let Android back up or transfer the app's data (PLAN 3.9, \
         T10.8j):\n{}",
        problems.join("\n")
    );
    Ok(())
}

/// The elements of a merged manifest that hold what is inside them in their own entry
/// ([`manifest_entries`]): permissions and components.
pub const MANIFEST_KINDS: [&str; 9] = [
    "uses-permission",
    "uses-permission-sdk-23",
    "permission",
    "activity",
    "activity-alias",
    "service",
    "receiver",
    "provider",
    "uses-library",
];

/// `text` with `%`, white space, `>`, `=` and control characters written as `%XX`, so a value
/// can never read as a separator of [`manifest_entries`].
fn manifest_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '%' || c == '>' || c == '=' || c.is_whitespace() || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// One element as [`manifest_entries`] writes it: its name, its escaped `android:name`, then its
/// other attributes sorted by name as `name=value`, every value escaped.
fn manifest_element(t: &XmlTag) -> String {
    let mut attrs: Vec<String> = t
        .attrs
        .iter()
        .filter(|(k, _)| k != "android:name")
        .map(|(k, v)| format!("{}={}", manifest_escape(k), manifest_escape(v)))
        .collect();
    attrs.sort();
    let mut line = manifest_escape(&t.name);
    if let Some((_, name)) = t.attrs.iter().find(|(k, _)| k == "android:name") {
        line.push(' ');
        line.push_str(&manifest_escape(name));
    }
    for a in attrs {
        line.push(' ');
        line.push_str(&a);
    }
    line
}

/// Every element of a merged manifest but the root `manifest`, one line each, sorted
/// (T10.8vb): each permission and component ([`MANIFEST_KINDS`]) with everything inside it
/// (intent filters, their actions, categories and data, meta-data) appended in order as
/// ` >N element`, `N` its depth inside the component, so a nested element and a sibling never
/// read alike; every other element (`application`, `uses-sdk`, `queries`, application-level
/// `meta-data`, ...) on a line of its own with its attributes ([`manifest_element`]). Values are
/// escaped ([`manifest_escape`]).
///
/// # Errors
/// A manifest that does not read ([`xml_tags`]), a component inside a component, an unclosed
/// element or a closing tag that closes nothing open.
pub fn manifest_entries(manifest: &str) -> Result<Vec<String>, String> {
    let tags = xml_tags(manifest)?;
    let mut out: Vec<String> = Vec::new();
    // The open elements, each with the entry (an index into `out`) it belongs to and its depth
    // inside that entry's component (the component itself 0).
    let mut open: Vec<(String, Option<(usize, usize)>)> = Vec::new();
    for t in &tags {
        if t.closing {
            let (name, _) = open
                .pop()
                .ok_or_else(|| format!("</{}> closes nothing", t.name))?;
            if name != t.name {
                return Err(format!("</{}> closes <{name}>", t.name));
            }
            continue;
        }
        let within = open.iter().rev().find_map(|(_, e)| *e);
        let entry = if MANIFEST_KINDS.contains(&t.name.as_str()) {
            if within.is_some() {
                return Err(format!("<{}> inside a component", t.name));
            }
            out.push(manifest_element(t));
            Some((out.len() - 1, 0))
        } else if let Some((e, depth)) = within {
            out[e].push_str(&format!(" >{} ", depth + 1));
            out[e].push_str(&manifest_element(t));
            Some((e, depth + 1))
        } else {
            if t.name != "manifest" {
                out.push(manifest_element(t));
            }
            None
        };
        if !t.empty {
            open.push((t.name.clone(), entry));
        }
    }
    if let Some((name, _)) = open.last() {
        return Err(format!("<{name}> is never closed"));
    }
    out.sort();
    Ok(out)
}

/// The merged release manifest, exactly ([`manifest_entries`]): the application's and `uses-sdk`'s
/// attributes, and every permission and component with what it holds. The app's own (INTERNET,
/// the recording's five, the activity, the capture service and the share sheet's file
/// provider), what Tauri's Android library and the AndroidX libraries add, and WorkManager's
/// (T10.8vb) less its foreground service and its diagnostics receiver, which the app's manifest
/// removes. WorkManager keeps `RECEIVE_BOOT_COMPLETED`, `WAKE_LOCK` and `ACCESS_NETWORK_STATE`
/// (the coordinator, 2026-11-30). On API 23 and later WorkManager runs work through JobScheduler
/// (`SystemJobService`). Its `RescheduleReceiver` is declared `enabled=false`; androidx.work
/// 2.12.0 turns it on while it holds unfinished work (`UnfinishedWorkListenerKt`, read from the
/// AAR), and at boot it only hands WorkManager the broadcast to reschedule the work WorkManager
/// holds, the app's one unique work (earshot-android's `android_pins::background`).
/// ProfileInstaller's receiver, exported under `android.permission.DUMP`, answers only the shell
/// or the system. Read from the build's merged manifest on 2026-11-30 (androidx.work 2.12.0). A
/// library that adds, drops or changes any of these fails the build until this list says so.
pub const MANIFEST_ALLOWED: &[&str] = &[
    "activity io.github.pitslug.earshot.MainActivity android:configChanges=orientation|keyboardHidden|keyboard|screenSize|locale|smallestScreenSize|screenLayout|uiMode android:exported=true android:label=@string/main_activity_title android:launchMode=singleTask >1 intent-filter >2 action android.intent.action.MAIN >2 category android.intent.category.LAUNCHER",
    "application android:allowBackup=false android:appComponentFactory=androidx.core.app.CoreComponentFactory android:dataExtractionRules=@xml/earshot_no_backup_extraction android:extractNativeLibs=true android:fullBackupContent=@xml/earshot_no_backup_rules android:icon=@mipmap/ic_launcher android:label=@string/app_name android:theme=@style/Theme.earshot_android android:usesCleartextTraffic=false",
    "permission io.github.pitslug.earshot.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION android:protectionLevel=signature",
    "provider androidx.core.content.FileProvider android:authorities=io.github.pitslug.earshot.fileprovider android:exported=false android:grantUriPermissions=true >1 meta-data android.support.FILE_PROVIDER_PATHS android:resource=@xml/file_paths",
    "provider androidx.startup.InitializationProvider android:authorities=io.github.pitslug.earshot.androidx-startup android:exported=false >1 meta-data androidx.emoji2.text.EmojiCompatInitializer android:value=androidx.startup >1 meta-data androidx.work.WorkManagerInitializer android:value=androidx.startup >1 meta-data androidx.lifecycle.ProcessLifecycleInitializer android:value=androidx.startup >1 meta-data androidx.profileinstaller.ProfileInstallerInitializer android:value=androidx.startup",
    "receiver androidx.profileinstaller.ProfileInstallReceiver android:directBootAware=false android:enabled=true android:exported=true android:permission=android.permission.DUMP >1 intent-filter >2 action androidx.profileinstaller.action.INSTALL_PROFILE >1 intent-filter >2 action androidx.profileinstaller.action.SKIP_FILE >1 intent-filter >2 action androidx.profileinstaller.action.SAVE_PROFILE >1 intent-filter >2 action androidx.profileinstaller.action.BENCHMARK_OPERATION",
    "receiver androidx.work.impl.background.systemalarm.RescheduleReceiver android:directBootAware=false android:enabled=false android:exported=false >1 intent-filter >2 action android.intent.action.BOOT_COMPLETED",
    "receiver androidx.work.impl.utils.ForceStopRunnable$BroadcastReceiver android:directBootAware=false android:enabled=true android:exported=false",
    "service androidx.room.MultiInstanceInvalidationService android:directBootAware=true android:exported=false",
    "service androidx.work.impl.background.systemjob.SystemJobService android:directBootAware=false android:enabled=@bool/enable_system_job_service_default android:exported=true android:permission=android.permission.BIND_JOB_SERVICE",
    "service io.github.pitslug.earshot.CaptureService android:exported=false android:foregroundServiceType=microphone",
    "uses-permission android.permission.ACCESS_NETWORK_STATE",
    "uses-permission android.permission.FOREGROUND_SERVICE",
    "uses-permission android.permission.FOREGROUND_SERVICE_MICROPHONE",
    "uses-permission android.permission.INTERNET",
    "uses-permission android.permission.POST_NOTIFICATIONS",
    "uses-permission android.permission.RECEIVE_BOOT_COMPLETED",
    "uses-permission android.permission.RECORD_AUDIO",
    "uses-permission android.permission.WAKE_LOCK",
    "uses-permission io.github.pitslug.earshot.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION",
    "uses-sdk android:minSdkVersion=26 android:targetSdkVersion=37",
];

/// What differs between a merged manifest and `allowed` (each line one side only), plus every
/// `tools:` attribute the merger left anywhere; empty when they agree exactly.
#[must_use]
pub fn manifest_allow_problems(manifest: &str, allowed: &[&str]) -> Vec<String> {
    let found = match manifest_entries(manifest) {
        Ok(f) => f,
        Err(e) => return vec![format!("the manifest does not read: {e}")],
    };
    let mut problems = Vec::new();
    if let Ok(tags) = xml_tags(manifest) {
        for t in &tags {
            for (k, _) in &t.attrs {
                if k.starts_with("tools:") {
                    problems.push(format!("{k} is left on <{}> by the merger", t.name));
                }
            }
        }
    }
    for f in &found {
        if !allowed.contains(&f.as_str()) {
            problems.push(format!("not allowed: {f}"));
        }
    }
    for a in allowed {
        if !found.iter().any(|f| f == a) {
            problems.push(format!("missing: {a}"));
        }
    }
    let mut seen = BTreeSet::new();
    for f in &found {
        if !seen.insert(f) {
            problems.push(format!("twice: {f}"));
        }
    }
    problems
}

/// Fails unless the merged release manifest holds exactly [`MANIFEST_ALLOWED`] and no `tools:`
/// attribute ([`manifest_allow_problems`]); returns how many entries it holds.
///
/// # Errors
/// An unreadable manifest, or any problem.
pub fn check_manifest_allowed(root: &Path) -> Result<usize> {
    let path = merged_release_manifest(root);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let problems = manifest_allow_problems(&text, MANIFEST_ALLOWED);
    ensure!(
        problems.is_empty(),
        "the merged release manifest asks for or declares something not on \
         android::MANIFEST_ALLOWED, or lacks something on it (T10.8vb):\n{}",
        problems.join("\n")
    );
    Ok(MANIFEST_ALLOWED.len())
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
/// the merged manifest must extract native libraries at install ([`extracts_native_libs`]) and
/// turn backup off, with the linked resources holding only the app's rule files
/// ([`check_backup_off`], T10.8j), and hold exactly the permissions and components of
/// [`MANIFEST_ALLOWED`] with no `tools:` attribute ([`check_manifest_allowed`], T10.8vb), the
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
    check_backup_off(root)?;
    eprintln!(
        "xtask android: the merged manifest turns backup off (allowBackup=\"false\", \
         fullBackupContent and dataExtractionRules on the app's rule files; no backupAgent, \
         fullBackupOnly, debuggable, sharedUserId or tools: attribute); the linked resource \
         package holds the rule files only as res/xml/{BACKUP_RULES}.xml and \
         res/xml/{EXTRACTION_RULES}.xml, with no other copy; and their merged text is the app's \
         own, excluding every domain from cloud backup, device transfer and the transfer to iOS"
    );
    let allowed = check_manifest_allowed(root)?;
    eprintln!(
        "xtask android: the merged manifest holds exactly the {allowed} permissions and \
         components of android::MANIFEST_ALLOWED (WorkManager's foreground service and diagnostics \
         receiver removed) and no tools: attribute"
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
         names the build user or their home folder (the unsigned APK; scan a signed one with \
         `cargo xtask android scan`)"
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
pub const CLIPPY_PACKAGES: [&str; 9] = [
    "earshot-android",
    "earshot-asr-whisper",
    "earshot-capture-android",
    "earshot-device-android",
    "earshot-hardware",
    "earshot-keystore-android",
    "earshot-proc",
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
pub const OFF_ANDROID_PACKAGES: [(&str, OffAndroid); 4] = [
    ("earshot-hardware", OffAndroid::LinuxCheck),
    (
        "earshot-proc",
        OffAndroid::Nowhere(
            "the zone reader's None off Windows and Android: built and tested by linux-check",
        ),
    ),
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

    /// What the source scans of this file read: its text with every `#[cfg(test)]` item
    /// blanked, everything else as it was (T10.8k).
    fn shipped(source: &str) -> String {
        crate::source_scan::without_test_items(source)
    }

    /// The text of the one function whose signature starts with `signature` in this file's
    /// shipped code.
    fn function_body(signature: &str) -> String {
        let code = shipped(include_str!("android.rs"));
        let found = function_bodies(&code, signature);
        assert_eq!(found.len(), 1, "{signature} once");
        found[0].to_owned()
    }

    /// Every stretch of `code` from an occurrence of `signature` to its closing `}` at column 0.
    fn function_bodies<'a>(code: &'a str, signature: &str) -> Vec<&'a str> {
        code.match_indices(signature)
            .map(|(at, _)| {
                let rest = &code[at..];
                &rest[..rest.find("\n}\n").unwrap_or(rest.len())]
            })
            .collect()
    }

    /// The function scan, through its own matcher on what it reads, sees a call placed in a
    /// function after each kind of test-only item, once (T10.8k).
    #[test]
    fn android_function_scan_finds_shipped_code_after_test_items() {
        let line = "run_in_job_with_progress(&mut cmd, t);";
        for planted in crate::source_scan::after_test_items(line) {
            let code = shipped(&planted);
            let calls: usize = ["fn t(", "fn shipped("]
                .iter()
                .flat_map(|s| function_bodies(&code, s))
                .map(|b| b.matches("run_in_job_with_progress(").count())
                .sum();
            assert_eq!(calls, 1, "{planted}");
        }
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
        // T10.3's two entry points, T10.4e's one, T10.5bb's one, T10.8c's one, T10.8va's one and
        // T10.8vb's one.
        let count: usize = JNI_SOURCES
            .iter()
            .map(|rel| jni_exports(&std::fs::read_to_string(root.join(rel)).unwrap()).len())
            .sum();
        assert_eq!(count, 7);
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

    /// A merged release manifest as Gradle writes it (T10.8j: the build's own merged manifest,
    /// its activity, service and provider left out).
    const MERGED_MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="io.github.pitslug.earshot"
    android:versionCode="1000"
    android:versionName="0.1.0" >

    <uses-sdk
        android:minSdkVersion="26"
        android:targetSdkVersion="37" />

    <uses-permission android:name="android.permission.INTERNET" />

    <application
        android:allowBackup="false"
        android:appComponentFactory="androidx.core.app.CoreComponentFactory"
        android:dataExtractionRules="@xml/earshot_no_backup_extraction"
        android:extractNativeLibs="true"
        android:fullBackupContent="@xml/earshot_no_backup_rules"
        android:icon="@mipmap/ic_launcher"
        android:label="@string/app_name"
        android:theme="@style/Theme.earshot_android"
        android:usesCleartextTraffic="false" >
        <activity
            android:name="io.github.pitslug.earshot.MainActivity"
            android:exported="true" />
    </application>

</manifest>"#;

    /// A merged manifest with a permission, a service and a receiver with an intent filter.
    const COMPONENTS_MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="io.github.pitslug.earshot" >
    <uses-permission android:name="android.permission.INTERNET" />
    <uses-permission android:name="android.permission.RECEIVE_BOOT_COMPLETED" />
    <application android:allowBackup="false" >
        <service
            android:name="androidx.work.impl.background.systemjob.SystemJobService"
            android:exported="true"
            android:permission="android.permission.BIND_JOB_SERVICE" />
        <receiver
            android:name="androidx.work.impl.background.systemalarm.RescheduleReceiver"
            android:enabled="false"
            android:exported="false" >
            <intent-filter>
                <action android:name="android.intent.action.BOOT_COMPLETED" />
            </intent-filter>
        </receiver>
        <provider
            android:name="androidx.startup.InitializationProvider"
            android:authorities="io.github.pitslug.earshot.androidx-startup"
            android:exported="false" >
            <meta-data
                android:name="androidx.work.WorkManagerInitializer"
                android:value="androidx.startup" />
        </provider>
    </application>
</manifest>"#;

    /// [`COMPONENTS_MANIFEST`]'s entries, as [`manifest_entries`] lists them.
    const COMPONENTS_ALLOWED: [&str; 6] = [
        "application android:allowBackup=false",
        "provider androidx.startup.InitializationProvider android:authorities=io.github.pitslug.earshot.androidx-startup android:exported=false >1 meta-data androidx.work.WorkManagerInitializer android:value=androidx.startup",
        "receiver androidx.work.impl.background.systemalarm.RescheduleReceiver android:enabled=false android:exported=false >1 intent-filter >2 action android.intent.action.BOOT_COMPLETED",
        "service androidx.work.impl.background.systemjob.SystemJobService android:exported=true android:permission=android.permission.BIND_JOB_SERVICE",
        "uses-permission android.permission.INTERNET",
        "uses-permission android.permission.RECEIVE_BOOT_COMPLETED",
    ];

    #[test]
    fn android_merged_manifest_lists_every_permission_and_component() {
        assert_eq!(
            manifest_entries(COMPONENTS_MANIFEST).unwrap(),
            COMPONENTS_ALLOWED
        );
        assert_eq!(
            manifest_allow_problems(COMPONENTS_MANIFEST, &COMPONENTS_ALLOWED),
            Vec::<String>::new()
        );
        // A component inside a component, an unclosed element and a stray closing tag do not
        // read.
        assert!(manifest_entries("<receiver a=\"b\"><service a=\"c\"/></receiver>").is_err());
        assert!(manifest_entries("<application>").is_err());
        assert!(manifest_entries("</application>").is_err());
    }

    #[test]
    fn android_merged_manifest_entries_tell_nesting_and_values_apart() {
        // An action inside the intent filter and one beside it read differently.
        let nested = manifest_entries(
            "<receiver android:name=\"r\"><intent-filter><action android:name=\"a\"/>\
             </intent-filter></receiver>",
        )
        .unwrap();
        let sibling = manifest_entries(
            "<receiver android:name=\"r\"><intent-filter></intent-filter>\
             <action android:name=\"a\"/></receiver>",
        )
        .unwrap();
        assert_eq!(nested, ["receiver r >1 intent-filter >2 action a"]);
        assert_eq!(sibling, ["receiver r >1 intent-filter >1 action a"]);
        assert_ne!(nested, sibling);
        // A value holding a space, `>` or `=` cannot pose as another attribute or element.
        let spaced = manifest_entries(
            "<receiver android:name=\"r\" android:label=\"x >1 action a\"></receiver>",
        )
        .unwrap();
        assert_eq!(spaced, ["receiver r android:label=x%20%3E1%20action%20a"]);
        let with_attr = manifest_entries(
            "<receiver android:name=\"r\" android:label=\"x\" android:exported=\"true\"></receiver>",
        )
        .unwrap();
        let in_value = manifest_entries(
            "<receiver android:name=\"r\" android:label=\"x android:exported=true\"></receiver>",
        )
        .unwrap();
        assert_ne!(with_attr, in_value);
        assert_eq!(manifest_escape("a%b"), "a%25b");
    }

    #[test]
    fn android_merged_manifest_allow_list_is_exact_both_ways() {
        let problems = |text: &str, allowed: &[&str]| manifest_allow_problems(text, allowed);
        // An entry missing from the manifest fails.
        let without_receiver = format!(
            "{}{}",
            &COMPONENTS_MANIFEST[..COMPONENTS_MANIFEST.find("        <receiver").unwrap()],
            &COMPONENTS_MANIFEST[COMPONENTS_MANIFEST.find("        <provider").unwrap()..]
        );
        assert_eq!(
            problems(&without_receiver, &COMPONENTS_ALLOWED),
            [format!("missing: {}", COMPONENTS_ALLOWED[2])]
        );
        // An extra permission fails.
        let extra = COMPONENTS_MANIFEST.replace(
            "    <application",
            "    <uses-permission android:name=\"android.permission.CAMERA\" />\n    <application",
        );
        assert_eq!(
            problems(&extra, &COMPONENTS_ALLOWED),
            ["not allowed: uses-permission android.permission.CAMERA"]
        );
        // An element of a kind the list does not name fails, outside the application and inside.
        let queries = COMPONENTS_MANIFEST.replace(
            "    <application",
            "    <queries><package android:name=\"com.example.other\" /></queries>\n    <application",
        );
        assert_eq!(
            problems(&queries, &COMPONENTS_ALLOWED),
            [
                "not allowed: package com.example.other",
                "not allowed: queries"
            ]
        );
        let meta = COMPONENTS_MANIFEST.replace(
            "        <service",
            "        <meta-data android:name=\"x\" android:value=\"y\" />\n        <service",
        );
        assert_eq!(
            problems(&meta, &COMPONENTS_ALLOWED),
            ["not allowed: meta-data x android:value=y"]
        );
        // A changed or added application attribute fails both ways.
        let debuggable = COMPONENTS_MANIFEST.replace(
            "<application android:allowBackup=\"false\" >",
            "<application android:allowBackup=\"false\" android:debuggable=\"true\" >",
        );
        assert_eq!(
            problems(&debuggable, &COMPONENTS_ALLOWED),
            [
                "not allowed: application android:allowBackup=false android:debuggable=true",
                "missing: application android:allowBackup=false"
            ]
        );
        // WorkManager's foreground service left in fails.
        let foreground = COMPONENTS_MANIFEST.replace(
            "        <receiver",
            "        <service android:name=\"androidx.work.impl.foreground.SystemForegroundService\" android:exported=\"false\" />\n        <receiver",
        );
        assert_eq!(
            problems(&foreground, &COMPONENTS_ALLOWED),
            [
                "not allowed: service androidx.work.impl.foreground.SystemForegroundService android:exported=false"
            ]
        );
        // A changed attribute or intent-filter action fails both ways.
        let exported = COMPONENTS_MANIFEST.replacen(
            "android:exported=\"false\" >\n            <intent-filter>",
            "android:exported=\"true\" >\n            <intent-filter>",
            1,
        );
        assert_ne!(exported, COMPONENTS_MANIFEST);
        assert_eq!(problems(&exported, &COMPONENTS_ALLOWED).len(), 2);
        let action = COMPONENTS_MANIFEST.replace(
            "android.intent.action.BOOT_COMPLETED",
            "android.intent.action.PACKAGE_ADDED",
        );
        assert_eq!(problems(&action, &COMPONENTS_ALLOWED).len(), 2);
        // A stray tools: attribute anywhere fails, even with the entries otherwise equal.
        let tools =
            COMPONENTS_MANIFEST.replace("<intent-filter>", "<intent-filter tools:ignore=\"x\">");
        let found = problems(&tools, &COMPONENTS_ALLOWED);
        assert!(
            found.contains(&"tools:ignore is left on <intent-filter> by the merger".to_owned()),
            "{found:?}"
        );
        let removal = COMPONENTS_MANIFEST.replace(
            "android.permission.BIND_JOB_SERVICE\" />",
            "android.permission.BIND_JOB_SERVICE\" tools:node=\"remove\" />",
        );
        assert!(
            problems(&removal, &COMPONENTS_ALLOWED)
                .contains(&"tools:node is left on <service> by the merger".to_owned())
        );
        // A line given twice in the manifest fails.
        let twice = COMPONENTS_MANIFEST.replace(
            "    <application",
            "    <uses-permission android:name=\"android.permission.INTERNET\" />\n    <application",
        );
        assert_eq!(
            problems(&twice, &COMPONENTS_ALLOWED),
            ["twice: uses-permission android.permission.INTERNET"]
        );
        // A manifest that does not read fails.
        assert_eq!(problems("<manifest", &COMPONENTS_ALLOWED).len(), 1);
    }

    #[test]
    fn android_manifest_allowed_is_sorted_and_keeps_work_managers_boot_receiver_only() {
        let mut sorted = MANIFEST_ALLOWED.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, MANIFEST_ALLOWED);
        // The coordinator's rulings (2026-11-30): WorkManager's three permissions stay, its
        // foreground service and diagnostics receiver do not, and no foreground service type
        // but the microphone's.
        for permission in [
            "android.permission.RECEIVE_BOOT_COMPLETED",
            "android.permission.WAKE_LOCK",
            "android.permission.ACCESS_NETWORK_STATE",
        ] {
            assert!(
                MANIFEST_ALLOWED.contains(&format!("uses-permission {permission}").as_str()),
                "{permission}"
            );
        }
        for removed in ["SystemForegroundService", "DiagnosticsReceiver"] {
            assert!(
                !MANIFEST_ALLOWED.iter().any(|l| l.contains(removed)),
                "{removed}"
            );
        }
        let typed: Vec<&&str> = MANIFEST_ALLOWED
            .iter()
            .filter(|l| l.contains("foregroundServiceType"))
            .collect();
        assert_eq!(typed.len(), 1, "{typed:?}");
        assert!(typed[0].starts_with("service io.github.pitslug.earshot.CaptureService "));
        // The application's attributes are pinned whole: backup off, no debuggable.
        let apps: Vec<&&str> = MANIFEST_ALLOWED
            .iter()
            .filter(|l| l.starts_with("application "))
            .collect();
        assert_eq!(apps.len(), 1, "{apps:?}");
        assert!(
            apps[0].contains(" android:allowBackup=false "),
            "{}",
            apps[0]
        );
        assert!(!apps[0].contains("debuggable"), "{}", apps[0]);
        // The one receiver that hears the boot is WorkManager's reschedule receiver, declared off
        // (WorkManager turns it on while it holds work) and not exported.
        let boot: Vec<&&str> = MANIFEST_ALLOWED
            .iter()
            .filter(|l| l.contains("BOOT_COMPLETED") && l.starts_with("receiver "))
            .collect();
        assert_eq!(boot.len(), 1, "{boot:?}");
        assert_eq!(
            *boot[0],
            "receiver androidx.work.impl.background.systemalarm.RescheduleReceiver \
             android:directBootAware=false android:enabled=false android:exported=false >1 \
             intent-filter >2 action android.intent.action.BOOT_COMPLETED"
        );
    }

    #[test]
    fn android_merged_manifest_must_turn_backup_off() {
        assert_eq!(backup_problems(MERGED_MANIFEST), Vec::<String>::new());
        // Each change is a failure that names what is wrong.
        let planted = [
            (
                "android:allowBackup=\"false\"",
                "android:allowBackup=\"true\"",
                "allowBackup",
            ),
            (
                "android:dataExtractionRules=\"@xml/earshot_no_backup_extraction\"",
                "",
                "dataExtractionRules",
            ),
            (
                "android:fullBackupContent=\"@xml/earshot_no_backup_rules\"",
                "",
                "fullBackupContent",
            ),
            (
                "android:fullBackupContent=\"@xml/earshot_no_backup_rules\"",
                "android:fullBackupContent=\"@xml/library_rules\"",
                "fullBackupContent",
            ),
            ("android:allowBackup=\"false\"", "", "allowBackup"),
            (
                "android:icon=",
                "android:backupAgent=\"androidx.work.BackupAgent\"\n        android:icon=",
                "backupAgent",
            ),
            (
                "android:icon=",
                "android:fullBackupOnly=\"true\"\n        android:icon=",
                "fullBackupOnly",
            ),
            (
                "android:icon=",
                "tools:replace=\"android:allowBackup\"\n        android:icon=",
                "tools:replace",
            ),
            (
                "android:icon=",
                "android:debuggable=\"true\"\n        android:icon=",
                "debuggable",
            ),
            (
                "android:icon=",
                "android:debuggable=\"\"\n        android:icon=",
                "debuggable",
            ),
            (
                "package=",
                "android:sharedUserId=\"io.github.pitslug.shared\"\n    package=",
                "sharedUserId",
            ),
        ];
        for (from, to, named) in planted {
            assert!(MERGED_MANIFEST.contains(from));
            let manifest = MERGED_MANIFEST.replacen(from, to, 1);
            let problems = backup_problems(&manifest);
            assert!(
                problems.iter().any(|p| p.contains(named)),
                "{from} -> {to}: {problems:?}"
            );
        }
        // A second application element (a library's, left by a broken merge), a value in a
        // comment that hides the real one, and a value given twice.
        let two = MERGED_MANIFEST.replacen(
            "</manifest>",
            "<application android:allowBackup=\"true\" /></manifest>",
            1,
        );
        assert!(!backup_problems(&two).is_empty());
        let commented = MERGED_MANIFEST.replacen(
            "android:allowBackup=\"false\"",
            "<!-- android:allowBackup=\"false\" -->",
            1,
        );
        assert!(!backup_problems(&commented).is_empty());
        let twice = MERGED_MANIFEST.replacen(
            "android:icon=",
            "android:allowBackup=\"true\"\n        android:icon=",
            1,
        );
        assert!(!backup_problems(&twice).is_empty());
        // What changes nothing: a comment that only mentions the attributes, debuggable false,
        // single quotes, spacing around `=`, another order and a `>` inside an earlier value.
        let unchanged = [
            MERGED_MANIFEST.replacen(
                "<uses-permission",
                "<!-- android:backupAgent android:allowBackup=\"true\" --><uses-permission",
                1,
            ),
            MERGED_MANIFEST.replacen(
                "android:icon=",
                "android:debuggable=\"false\"\n        android:icon=",
                1,
            ),
            MERGED_MANIFEST.replacen(
                "android:allowBackup=\"false\"",
                "android:allowBackup='false'",
                1,
            ),
            MERGED_MANIFEST.replacen(
                "android:allowBackup=\"false\"",
                "android:allowBackup = \"false\"",
                1,
            ),
            MERGED_MANIFEST
                .replacen("        android:allowBackup=\"false\"\n", "", 1)
                .replacen(
                    "android:usesCleartextTraffic=\"false\" >",
                    "android:usesCleartextTraffic=\"false\"\n        android:allowBackup=\"false\" >",
                    1,
                ),
            MERGED_MANIFEST.replacen(
                "android:appComponentFactory=\"androidx.core.app.CoreComponentFactory\"",
                "android:appComponentFactory=\"a>b\"",
                1,
            ),
        ];
        for manifest in unchanged {
            assert_eq!(
                backup_problems(&manifest),
                Vec::<String>::new(),
                "{manifest}"
            );
        }
    }

    #[test]
    fn android_backup_rule_files_must_exclude_every_domain_from_every_section() {
        let res = crate::repo_root().join(r"apps\android\src-tauri\gen\android\app\src\main\res");
        let read = |name: &str| std::fs::read_to_string(res.join(format!("xml\\{name}.xml")));
        let backup = read(BACKUP_RULES).unwrap();
        let extraction = read(EXTRACTION_RULES).unwrap();
        assert_eq!(
            rule_file_problems(BACKUP_RULES, &backup),
            Vec::<String>::new()
        );
        assert_eq!(
            rule_file_problems(EXTRACTION_RULES, &extraction),
            Vec::<String>::new()
        );
        // A rule taken out, a rule let back in, a section left out, a file for the wrong slot.
        let broken = [
            (
                BACKUP_RULES,
                backup.replacen("<exclude domain=\"database\" path=\".\" />", "", 1),
            ),
            (
                BACKUP_RULES,
                backup.replacen(
                    "<full-backup-content>",
                    "<full-backup-content><include domain=\"file\" path=\".\" />",
                    1,
                ),
            ),
            (
                EXTRACTION_RULES,
                extraction.replacen("platform=\"ios\"", "platform=\"other\"", 1),
            ),
            (
                EXTRACTION_RULES,
                extraction.replacen("<exclude domain=\"root\" path=\".\" />", "", 1),
            ),
            (BACKUP_RULES, extraction.clone()),
        ];
        for (name, text) in broken {
            assert!(!rule_file_problems(name, &text).is_empty(), "{text}");
        }
        let at = extraction.find("    <cross-platform-transfer").unwrap();
        let end = extraction.find("</cross-platform-transfer>").unwrap();
        let without_ios = format!(
            "{}{}",
            &extraction[..at],
            &extraction[end + "</cross-platform-transfer>".len()..]
        );
        assert!(!rule_file_problems(EXTRACTION_RULES, &without_ios).is_empty());
    }

    #[test]
    fn android_linked_resources_must_hold_only_the_apps_rule_files() {
        let names = |extra: &[&str]| -> Vec<String> {
            [
                "AndroidManifest.xml",
                "resources.pb",
                "res/layout/abc_action_bar_title_item.xml",
                "res/xml/file_paths.xml",
                "res/xml/earshot_no_backup_rules.xml",
                "res/xml/earshot_no_backup_extraction.xml",
            ]
            .iter()
            .chain(extra)
            .map(|s| (*s).to_owned())
            .collect()
        };
        assert_eq!(linked_rule_problems(&names(&[])), Vec::<String>::new());
        // A library's qualified copy wins on its API levels; a copy elsewhere is as bad.
        for copy in [
            "res/xml-v31/earshot_no_backup_extraction.xml",
            "res/xml-v26/earshot_no_backup_rules.xml",
            "res/raw/earshot_no_backup_rules.xml",
        ] {
            let problems = linked_rule_problems(&names(&[copy]));
            assert!(problems.iter().any(|p| p.contains(copy)), "{problems:?}");
        }
        // A rule file the package does not hold.
        let without: Vec<String> = names(&[])
            .into_iter()
            .filter(|n| !n.ends_with("earshot_no_backup_rules.xml"))
            .collect();
        let problems = linked_rule_problems(&without);
        assert!(
            problems.iter().any(|p| p.contains("hold no")),
            "{problems:?}"
        );
    }

    #[test]
    fn android_merged_rule_files_must_be_the_apps_own() {
        let own = crate::repo_root().join(r"apps\android\src-tauri\gen\android\app\src\main\res");
        let dir = std::env::temp_dir().join(format!(
            "earshot-backup-res-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let put = |name: &str, bytes: &[u8]| {
            std::fs::create_dir_all(dir.join("xml")).unwrap();
            std::fs::write(dir.join("xml").join(format!("{name}.xml")), bytes).unwrap();
        };
        let bytes =
            |name: &str| std::fs::read(own.join("xml").join(format!("{name}.xml"))).unwrap();
        put(BACKUP_RULES, &bytes(BACKUP_RULES));
        put(EXTRACTION_RULES, &bytes(EXTRACTION_RULES));
        assert_eq!(
            backup_resource_problems(&dir, &own).unwrap(),
            Vec::<String>::new()
        );
        // Other bytes than the app's own, and a missing file.
        put(BACKUP_RULES, b"<full-backup-content />");
        let problems = backup_resource_problems(&dir, &own).unwrap();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("not the app's own file")),
            "{problems:?}"
        );
        std::fs::remove_file(dir.join("xml").join(format!("{BACKUP_RULES}.xml"))).unwrap();
        let problems = backup_resource_problems(&dir, &own).unwrap();
        assert!(
            problems.iter().any(|p| p.contains("missing")),
            "{problems:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn android_apk_build_checks_the_merged_manifest_turns_backup_off() {
        let checked = function_body("fn build_checked(");
        assert!(checked.contains("check_backup_off(root)?"), "{checked}");
        let once = function_body("fn build_once(");
        assert!(
            once.contains("std::fs::remove_dir_all(&resources)"),
            "{once}"
        );
        assert!(once.contains("linked_release_resources(root)"), "{once}");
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

    /// `zip` with `block` inserted between its last entry and its central directory, where APK
    /// signature scheme v2 and v3 put the signing block, and the end record's directory offset
    /// moved past it: a zip that still reads, with bytes in no entry.
    fn with_signing_block(mut zip: Vec<u8>, block: &[u8]) -> Vec<u8> {
        let eocd = zip.len() - 22;
        assert_eq!(&zip[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        let cd_offset = u32::from_le_bytes(zip[eocd + 16..eocd + 20].try_into().unwrap());
        let moved = cd_offset + u32::try_from(block.len()).unwrap();
        zip[eocd + 16..eocd + 20].copy_from_slice(&moved.to_le_bytes());
        let at = usize::try_from(cd_offset).unwrap();
        zip.splice(at..at, block.iter().copied());
        zip
    }

    /// The shape of a signing block (APK signature scheme v2): its size, an id-value pair, its
    /// size again and the magic, with `value` as the signer's data.
    fn signing_block(value: &[u8]) -> Vec<u8> {
        let pair_len = 4 + value.len();
        let size = u64::try_from(8 + pair_len + 8 + 16).unwrap();
        [
            size.to_le_bytes().as_slice(),
            &u64::try_from(pair_len).unwrap().to_le_bytes(),
            &0x7109_871au32.to_le_bytes(),
            value,
            &size.to_le_bytes(),
            b"APK Sig Block 42",
        ]
        .concat()
    }

    #[test]
    fn android_apk_scan_of_a_signed_apk_finds_names_in_v1_files_and_the_signing_block() {
        use crate::bundle::notices::OWN_COPYRIGHT;
        use crate::bundle::paths::{NeedleKind, Needles};
        // As above: the name from the allowed sentence, the home folder built at run time.
        let name = OWN_COPYRIGHT.rsplit(' ').next().unwrap();
        let home = format!(r"D:\{}\{name}", "home");
        let needles = Needles::new(name, &home).unwrap();
        let dir = std::env::temp_dir().join(format!("earshot-apk-signed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("app-signed.apk");
        let leak = |v: Vec<u8>| -> &'static [u8] { Box::leak(v.into_boxed_slice()) };
        let spec = |entry: &'static str, bytes: &'static [u8], deflate: bool| {
            (entry, bytes, deflate, 0o100_644u32, 0u16)
        };
        let base = [
            spec("AndroidManifest.xml", b"<manifest/>", true),
            spec("classes.dex", b"dex\n035\x00", false),
            spec("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n", true),
        ];
        let clean_sf = b"Signature-Version: 1.0\r\nCreated-By: 1.0 (Android)\r\n";
        let clean_rsa = b"\x30\x82\x01\x00 CN=Earshot release, O=Earshot";
        let signed = |sf: &'static [u8], rsa: &'static [u8]| {
            let mut entries = base.to_vec();
            entries.push(spec("META-INF/RELEASE.SF", sf, true));
            entries.push(spec("META-INF/RELEASE.RSA", rsa, false));
            crate::archive::tests::zip_bytes(&entries)
        };
        // The control: a signed-shaped APK naming nobody passes, block and all, so the spliced
        // zip still reads and every entry is scanned.
        let clean_block = signing_block(b"\x30\x82 CN=Earshot release");
        let z = with_signing_block(signed(clean_sf, clean_rsa), &clean_block);
        std::fs::write(&apk, &z).unwrap();
        assert_eq!(check_apk_paths(&apk, &needles).unwrap(), 5);
        // A v1 signature file naming the signer: found in that entry, and not allowed.
        let sf = leak(format!("Signature-Version: 1.0\r\nCreated-By: {name}\r\n").into_bytes());
        std::fs::write(&apk, signed(sf, clean_rsa)).unwrap();
        let (scanned, found) = apk_path_findings(&apk, &needles).unwrap();
        assert_eq!(scanned, 5);
        let sf_finding = found
            .iter()
            .find(|f| f.file == Path::new("META-INF/RELEASE.SF"))
            .unwrap_or_else(|| panic!("{found:?}"));
        assert_eq!(sf_finding.kinds, [NeedleKind::UserName]);
        let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
        assert!(err.contains("META-INF/RELEASE.SF"), "{err}");
        // A certificate whose subject names a person: found in the stored `.RSA` entry.
        let rsa = leak(
            [
                b"\x30\x82\x01\x00 CN=".as_slice(),
                name.as_bytes(),
                b", O=Home",
            ]
            .concat(),
        );
        std::fs::write(&apk, signed(clean_sf, rsa)).unwrap();
        let (_, found) = apk_path_findings(&apk, &needles).unwrap();
        let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
        assert_eq!(
            files,
            [
                Path::new("META-INF/RELEASE.RSA"),
                Path::new(RAW_BYTES_FINDING)
            ],
            "{found:?}"
        );
        assert!(check_apk_paths(&apk, &needles).is_err());
        // A signing block, in no entry at all, carrying a path: found in the file's own bytes.
        let block = signing_block(format!(r"{home}\.android\release.jks").as_bytes());
        let z = with_signing_block(signed(clean_sf, clean_rsa), &block);
        std::fs::write(&apk, &z).unwrap();
        let (scanned, found) = apk_path_findings(&apk, &needles).unwrap();
        assert_eq!(scanned, 5, "the block leaves every entry readable");
        let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
        assert_eq!(files, [Path::new(RAW_BYTES_FINDING)], "{found:?}");
        assert!(
            found[0].kinds.contains(&NeedleKind::HomeFolder),
            "{found:?}"
        );
        let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
        assert!(err.contains(RAW_BYTES_FINDING), "{err}");
        // A v1 key alias naming a person names the signature files themselves. Their contents
        // are deflated filler, so the name is only in the entry names: found there, and in the
        // file's own bytes (local headers and central directory).
        let alias: &'static str =
            Box::leak(format!("META-INF/{}.SF", name.to_uppercase()).into_boxed_str());
        let alias_rsa: &'static str =
            Box::leak(format!("META-INF/{}.RSA", name.to_uppercase()).into_boxed_str());
        let mut entries = base.to_vec();
        entries.push(spec(alias, clean_sf, true));
        entries.push(spec(alias_rsa, clean_rsa, true));
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&entries)).unwrap();
        let (scanned, found) = apk_path_findings(&apk, &needles).unwrap();
        assert_eq!(scanned, 5);
        let files: Vec<&Path> = found.iter().map(|f| f.file.as_path()).collect();
        assert_eq!(
            files,
            [Path::new(ENTRY_NAMES_FINDING), Path::new(RAW_BYTES_FINDING)],
            "{found:?}"
        );
        assert_eq!(found[0].kinds, [NeedleKind::UserName]);
        let err = format!("{:#}", check_apk_paths(&apk, &needles).unwrap_err());
        assert!(err.contains(ENTRY_NAMES_FINDING), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A DER element: `tag`, its length, `content`.
    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let len = content.len();
        let mut out = vec![tag];
        if len < 0x80 {
            out.push(u8::try_from(len).unwrap());
        } else {
            let bytes = u16::try_from(len).unwrap().to_be_bytes();
            out.extend([0x82, bytes[0], bytes[1]]);
        }
        out.extend_from_slice(content);
        out
    }

    /// A DER name of (OID content, string tag, value) attributes, one per set.
    fn der_name_of(attrs: &[(&[u8], u8, &[u8])]) -> Vec<u8> {
        let sets: Vec<u8> = attrs
            .iter()
            .flat_map(|(oid, tag, value)| {
                tlv(
                    0x31,
                    &tlv(0x30, &[tlv(0x06, oid), tlv(*tag, value)].concat()),
                )
            })
            .collect();
        tlv(0x30, &sets)
    }

    /// An invented certificate with the X.509 field order, `version` optional.
    fn der_certificate(version: bool, subject: &[u8], issuer: &[u8]) -> Vec<u8> {
        let mut tbs = Vec::new();
        if version {
            tbs.extend(tlv(0xa0, &tlv(0x02, &[2])));
        }
        tbs.extend(tlv(0x02, &[0x01, 0x23]));
        tbs.extend(tlv(
            0x30,
            &tlv(
                0x06,
                &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b],
            ),
        ));
        tbs.extend_from_slice(issuer);
        tbs.extend(tlv(
            0x30,
            &[tlv(0x17, b"260101000000Z"), tlv(0x17, b"560101000000Z")].concat(),
        ));
        tbs.extend_from_slice(subject);
        tbs.extend(tlv(0x30, &[0u8; 140]));
        tlv(
            0x30,
            &[tlv(0x30, &tbs), tlv(0x30, &[]), tlv(0x03, &[0u8; 20])].concat(),
        )
    }

    fn base64_encode(bytes: &[u8]) -> String {
        const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(
                        ABC[usize::try_from((n >> (18 - 6 * i)) & 63).unwrap()],
                    ));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn android_apk_scan_reads_certificate_subject_and_issuer_from_apksigners_pem() {
        let subject = der_name_of(&[
            (&[0x55, 0x04, 0x06], 0x13, b"US"),
            (&[0x55, 0x04, 0x0a], 0x0c, b"Earshot"),
            (&[0x55, 0x04, 0x03], 0x0c, "Ünsigned Test".as_bytes()),
        ]);
        let bmp: Vec<u8> = "Test CA"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let issuer = der_name_of(&[
            (&[0x55, 0x04, 0x0b], 0x1e, &bmp),
            (
                &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01],
                0x16,
                b"x@example.invalid",
            ),
        ]);
        for version in [true, false] {
            let der = der_certificate(version, &subject, &issuer);
            let b64 = base64_encode(&der);
            let wrapped: Vec<&str> = b64
                .as_bytes()
                .chunks(64)
                .map(|c| std::str::from_utf8(c).unwrap())
                .collect();
            let pem = format!(
                "Signer #1 certificate DN: ...\n-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n\
                 -----BEGIN CERTIFICATE-----\n!!not base64!!\n-----END CERTIFICATE-----\n",
                wrapped.join("\n")
            );
            let certs = pem_certificates(&pem);
            assert_eq!(certs, std::slice::from_ref(&der), "version {version}");
            assert_eq!(
                certificate_names(&certs[0]).unwrap(),
                (
                    "CN=Ünsigned Test, O=Earshot, C=US".to_owned(),
                    "1.2.840.113549.1.9.1=x@example.invalid, OU=Test CA".to_owned()
                ),
                "version {version}"
            );
        }
        // Damaged input reads as nothing, never a panic.
        assert!(certificate_names(b"\x30\x84\xff\xff\xff\xff").is_none());
        assert!(certificate_names(&[]).is_none());
        let der = der_certificate(true, &subject, &issuer);
        for cut in [1, 10, der.len() / 2, der.len() - 1] {
            assert!(certificate_names(&der[..cut]).is_none(), "cut at {cut}");
        }
        assert!(pem_certificates("-----BEGIN CERTIFICATE-----\nAAAA").is_empty());
    }

    #[test]
    fn android_apk_scan_checks_the_private_names_list_and_never_prints_its_text() {
        use crate::bundle::paths::Needles;
        use crate::public_guard::parse_list;
        // Invented needles that appear nowhere, and an invented list.
        let needles = Needles::new("qxzuser", r"D:\home\qxzuser").unwrap();
        let list = parse_list("# invented\nzorblat quinn\n\nvexmor\n");
        let dir =
            std::env::temp_dir().join(format!("earshot-apk-scan-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("app.apk");
        let spec = |entry: &'static str, bytes: &'static [u8], deflate: bool| {
            (entry, bytes, deflate, 0o100_644u32, 0u16)
        };
        let clean = [
            spec("AndroidManifest.xml", b"<manifest/>", true),
            spec(
                "META-INF/RELEASE.SF",
                b"Created-By: 1.0 (Android)\r\n",
                true,
            ),
        ];
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&clean)).unwrap();
        let report = scan_with(&apk, &needles, Ok(list.clone()), &[]).unwrap();
        assert_eq!(report.entries, 2);
        assert_eq!(report.names_list, NamesList::Checked { entries: 2 });
        assert!(
            report
                .names_list
                .to_string()
                .contains("present and checked")
        );
        // No list: still a pass, and it says plainly what was not checked.
        let absent = scan_with(&apk, &needles, Err("no names list".to_owned()), &[]).unwrap();
        assert!(
            absent
                .names_list
                .to_string()
                .contains("NOT present (no names list)"),
            "{}",
            absent.names_list
        );
        // A certificate subject holding a listed name (in UTF-16, as a BMPString would), and a
        // listed name in an entry's name: each found by line, the text never in the error. The
        // entry whose name holds a listed name is labelled by a hash when its content hits.
        let cn: Vec<u8> = "CN=Vexmor, O=X"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let mut entries = clean.to_vec();
        entries.push(spec(
            "META-INF/RELEASE.RSA",
            Box::leak(cn.into_boxed_slice()),
            false,
        ));
        entries.push(spec(
            "META-INF/ZORBLAT QUINN.SF",
            b"Created-By: vexmor
",
            true,
        ));
        std::fs::write(&apk, crate::archive::tests::zip_bytes(&entries)).unwrap();
        let hits = apk_list_findings(&apk, &list, &[]).unwrap().hits;
        assert!(
            hits.contains(&"names list line 4 in META-INF/RELEASE.RSA".to_owned()),
            "{hits:?}"
        );
        assert!(
            hits.iter().any(
                |h| h.starts_with("names list line 4 in <path hidden, sha256 ")
                    && h.ends_with(", .sf>")
            ),
            "{hits:?}"
        );
        assert!(
            hits.contains(&format!("names list line 2 in {ENTRY_NAMES_FINDING}")),
            "{hits:?}"
        );
        assert!(
            hits.contains(&format!("names list line 4 in {RAW_BYTES_FINDING}")),
            "{hits:?}"
        );
        let err = format!(
            "{:#}",
            scan_with(&apk, &needles, Ok(list.clone()), &[]).unwrap_err()
        );
        assert!(
            err.contains("private names list") && err.contains("line 4"),
            "{err}"
        );
        assert!(err.contains("present and checked"), "{err}");
        let lower = err.to_lowercase();
        assert!(
            !lower.contains("vexmor") && !lower.contains("zorblat"),
            "{err}"
        );
        // The same file passes without the list, so the list is what caught it.
        assert!(scan_with(&apk, &needles, Err("no names list".to_owned()), &[]).is_ok());
        // A path finding with no list hit says the list's state too.
        let needles = Needles::new("vexmor", r"D:\home\vexmor").unwrap();
        let err = format!(
            "{:#}",
            scan_with(&apk, &needles, Err("no names list".to_owned()), &[]).unwrap_err()
        );
        assert!(
            err.contains("NOT present") && err.contains("names the build machine"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn android_apk_scan_allows_names_list_hits_only_in_pinned_notice_bytes() {
        use crate::bundle::paths::Needles;
        use crate::public_guard::parse_list;
        // T10.6h, the owner 2026-11-29: invented needles, an invented list, invented notices.
        let needles = Needles::new("qxzuser", r"D:\home\qxzuser").unwrap();
        let list = parse_list("# invented\nvexmor\n");
        let dir =
            std::env::temp_dir().join(format!("earshot-apk-scan-notice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("app.apk");
        let leak = |v: Vec<u8>| -> &'static [u8] { Box::leak(v.into_boxed_slice()) };
        let spec = |entry: &'static str, bytes: &'static [u8], deflate: bool| {
            (entry, bytes, deflate, 0o100_644u32, 0u16)
        };
        let notice: &'static [u8] = b"Copyright (c) Vexmor and contributors\nMIT License\n";
        let (license, notices) = (NOTICES[0].1, NOTICES[1].1);
        let pins = vec![
            (license.to_owned(), crate::download::hex(&sha256(notice))),
            (notices.to_owned(), crate::download::hex(&sha256(b"other"))),
        ];
        let base = [
            spec("AndroidManifest.xml", b"<manifest/>", true),
            spec("classes.dex", b"dex\n035\x00", false),
        ];
        let write = |extra: &[(&'static str, &'static [u8], bool, u32, u16)]| {
            let mut entries = base.to_vec();
            entries.extend_from_slice(extra);
            std::fs::write(&apk, crate::archive::tests::zip_bytes(&entries)).unwrap();
        };
        let no_text = |s: &str| assert!(!s.to_lowercase().contains("vexmor"), "{s}");
        // Positive: the pinned notice's own bytes, stored so they also sit in the raw file, and
        // deflated: allowed, counted by file, the name never printed.
        for deflate in [false, true] {
            write(&[spec(license, notice, deflate)]);
            let found = apk_list_findings(&apk, &list, &pins).unwrap();
            assert_eq!(found.hits, Vec::<String>::new(), "deflate {deflate}");
            assert_eq!(
                found.allowed,
                [(license.to_owned(), 1)],
                "deflate {deflate}"
            );
            let report = scan_with(&apk, &needles, Ok(list.clone()), &pins).unwrap();
            assert_eq!(report.allowed, [(license.to_owned(), 1)]);
            let shown = report.allowed_text();
            assert!(shown.contains(license) && shown.contains('1'), "{shown}");
            no_text(&shown);
        }
        // A clean notice is not counted as allowing anything.
        let clean = leak(b"MIT License\n".to_vec());
        let clean_pins = vec![(license.to_owned(), crate::download::hex(&sha256(clean)))];
        write(&[spec(license, clean, false)]);
        let found = apk_list_findings(&apk, &list, &clean_pins).unwrap();
        assert!(
            found.hits.is_empty() && found.allowed.is_empty(),
            "{found:?}"
        );
        let fails = |extra: &[(&'static str, &'static [u8], bool, u32, u16)], why: &str| {
            write(extra);
            let found = apk_list_findings(&apk, &list, &pins).unwrap();
            assert!(!found.hits.is_empty(), "{why}");
            let err = format!(
                "{:#}",
                scan_with(&apk, &needles, Ok(list.clone()), &pins).unwrap_err()
            );
            assert!(err.contains("line 2"), "{why}: {err}");
            no_text(&err);
            found.hits
        };
        // The same hit in any other entry fails, there and in the raw bytes (it is stored).
        let hits = fails(
            &[
                spec(license, notice, false),
                spec("assets/about.txt", notice, false),
            ],
            "another entry",
        );
        assert!(
            hits.contains(&"names list line 2 in assets/about.txt".to_owned()),
            "{hits:?}"
        );
        assert!(
            hits.contains(&format!("names list line 2 in {RAW_BYTES_FINDING}")),
            "{hits:?}"
        );
        // The hit in a notice whose bytes do not match its pin fails: one byte changed, and a
        // pinned notice under the other notice's name.
        let changed = leak(b"Copyright (c) Vexmor and contributors\nMIT Licence\n".to_vec());
        let hits = fails(&[spec(license, changed, false)], "changed bytes");
        assert!(
            hits.contains(&format!("names list line 2 in {license}")),
            "{hits:?}"
        );
        assert!(
            hits.contains(&format!("names list line 2 in {RAW_BYTES_FINDING}")),
            "{hits:?}"
        );
        let hits = fails(&[spec(notices, notice, true)], "pinned to other bytes");
        assert!(
            hits.contains(&format!("names list line 2 in {notices}")),
            "{hits:?}"
        );
        // With no pins at all nothing is allowed.
        write(&[spec(license, notice, false)]);
        assert!(!apk_list_findings(&apk, &list, &[]).unwrap().hits.is_empty());
        // The hit in an entry name fails, beside a pinned notice that is allowed.
        let hits = fails(
            &[
                spec(license, notice, true),
                spec("assets/vexmor.txt", b"x", true),
            ],
            "entry name",
        );
        assert!(
            hits.contains(&format!("names list line 2 in {ENTRY_NAMES_FINDING}")),
            "{hits:?}"
        );
        // The hit outside every entry (a signing block spliced before the central directory)
        // fails in the raw bytes, beside a stored pinned notice whose range is masked.
        let mut entries = base.to_vec();
        entries.push(spec(license, notice, false));
        let z = with_signing_block(
            crate::archive::tests::zip_bytes(&entries),
            &signing_block(b"\x30\x82 CN=Vexmor"),
        );
        std::fs::write(&apk, &z).unwrap();
        let found = apk_list_findings(&apk, &list, &pins).unwrap();
        assert_eq!(
            found.hits,
            [format!("names list line 2 in {RAW_BYTES_FINDING}")],
            "{found:?}"
        );
        assert_eq!(found.allowed, [(license.to_owned(), 1)]);
        let err = format!(
            "{:#}",
            scan_with(&apk, &needles, Ok(list.clone()), &pins).unwrap_err()
        );
        no_text(&err);
        // T10.6h's review, B1: a deflated pinned notice whose declared compressed size is bumped
        // to run on over the signing block after it. The reader refuses it, so the block's name
        // is never masked away: the scan fails.
        let block = signing_block(b"\x30\x82 CN=Vexmor");
        let mut entries = base.to_vec();
        entries.push(spec(license, notice, true));
        let mut z = with_signing_block(crate::archive::tests::zip_bytes(&entries), &block);
        let by = u32::try_from(block.len()).unwrap();
        let cd = u32::from_le_bytes(z[z.len() - 6..z.len() - 2].try_into().unwrap()) as usize;
        let mut at = cd;
        loop {
            let n = u16::from_le_bytes(z[at + 28..at + 30].try_into().unwrap()) as usize;
            let e = u16::from_le_bytes(z[at + 30..at + 32].try_into().unwrap()) as usize;
            let c = u16::from_le_bytes(z[at + 32..at + 34].try_into().unwrap()) as usize;
            if &z[at + 46..at + 46 + n] == license.as_bytes() {
                let size = u32::from_le_bytes(z[at + 20..at + 24].try_into().unwrap()) + by;
                z[at + 20..at + 24].copy_from_slice(&size.to_le_bytes());
                break;
            }
            at += 46 + n + e + c;
        }
        std::fs::write(&apk, &z).unwrap();
        assert!(apk_list_findings(&apk, &list, &pins).is_err());
        let err = format!(
            "{:#}",
            scan_with(&apk, &needles, Ok(list.clone()), &pins).unwrap_err()
        );
        no_text(&err);
        // A1: a name split across a mask edge is found in the raw bytes. End to end: a stored
        // notice's data follows its local header's entry name ("...LICENSE"), so an invented
        // list word made of that name's end and the notice's first letters straddles the edge.
        let straddle = parse_list("# invented\nvexmor\nlicensequix\n");
        let quix: &'static [u8] = b"quix notes\n";
        let quix_pins = vec![(license.to_owned(), crate::download::hex(&sha256(quix)))];
        write(&[spec(license, quix, false)]);
        let found = apk_list_findings(&apk, &straddle, &quix_pins).unwrap();
        assert_eq!(
            found.hits,
            [format!("names list line 3 in {RAW_BYTES_FINDING}")],
            "{found:?}"
        );
        assert!(found.allowed.is_empty(), "{found:?}");
        no_text(&format!("{found:?}"));
        // And `edge_hits` on raw bytes, at the start and at the end edge.
        let raw = b"header bytes Vexmor and contributors\nVex".to_vec();
        let masked = std::slice::from_ref(&(16..37));
        assert_eq!(edge_hits(&raw, masked, &list), [2]);
        let raw = b"MIT Licence, Vexmor then zip".to_vec();
        let masked = std::slice::from_ref(&(0..16));
        assert_eq!(edge_hits(&raw, masked, &list), [2]);
        // Whole on the notice side, or whole outside it: not an edge hit (the outside one is
        // found by the masked view).
        let raw = b"header: Vexmor\nnotice Vexmor".to_vec();
        assert!(edge_hits(&raw, std::slice::from_ref(&(15..raw.len())), &list).is_empty());
        assert!(edge_hits(&raw, std::slice::from_ref(&(14..raw.len())), &list).is_empty());
        // The allowance is for the names list only: the same notice naming the account fails
        // the path scan whatever its pin.
        let needles = Needles::new("vexmor", r"D:\home\vexmor").unwrap();
        write(&[spec(license, notice, false)]);
        assert!(scan_with(&apk, &needles, Ok(list.clone()), &pins).is_err());
        assert!(scan_with(&apk, &needles, Err("no list".to_owned()), &pins).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sha256(bytes: &[u8]) -> Vec<u8> {
        <sha2::Sha256 as sha2::Digest>::digest(bytes).to_vec()
    }

    #[test]
    fn android_notice_pins_are_the_manifests_members_of_the_carried_notices() {
        // Read from models/manifest.toml, never a second copy: one pin per NOTICES entry, each
        // the member's own SHA-256.
        let root = crate::repo_root();
        let pins = notice_pins(&root).unwrap();
        let m = crate::manifest::Manifest::load(&crate::models::manifest_path(&root)).unwrap();
        let art = m
            .artefacts
            .iter()
            .find(|a| a.id == NOTICES_ARTEFACT)
            .unwrap();
        let members = &art.extract.as_ref().unwrap().members;
        assert_eq!(pins.len(), NOTICES.len());
        for ((member, entry), (pinned_entry, sha)) in NOTICES.iter().zip(&pins) {
            assert_eq!(entry, pinned_entry);
            let mm = members.iter().find(|mm| mm.path == *member).unwrap();
            assert_eq!(&mm.sha256, sha);
            assert_eq!(sha.len(), 64);
        }
        let body = function_body("pub fn scan(");
        assert!(body.contains("notice_pins(&crate::repo_root())?"), "{body}");
    }

    #[test]
    fn android_apk_scan_command_runs_the_build_scan_on_any_file() {
        let body = function_body("pub fn scan(");
        // Compared without white space: rustfmt decides where the call breaks.
        let flat: String = body.split_whitespace().collect();
        assert!(
            flat.contains(
                "scan_with(apk,&crate::bundle::paths::Needles::of_this_user()?,list,&pins,)"
            ) || flat.contains(
                "scan_with(apk,&crate::bundle::paths::Needles::of_this_user()?,list,&pins)"
            ),
            "{body}"
        );
        assert!(body.contains("crate::public_guard::read_list("), "{body}");
        let with = function_body("pub fn scan_with(");
        assert!(with.contains("check_apk_paths(apk, needles)"), "{with}");
        assert!(
            with.contains("apk_list_findings(apk, &list, notices)"),
            "{with}"
        );
        let command = function_body("pub fn scan_command(");
        assert!(command.contains("signing_certificates(apk)"), "{command}");
        assert!(command.contains("scan(apk)?"), "{command}");
        // Any file is scanned as given: nothing is set aside or moved, signed or not.
        for b in [&body, &with, &command] {
            assert!(!b.contains("set_aside_unverified"), "{b}");
        }
        let dir = std::env::temp_dir().join(format!("earshot-apk-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let apk = dir.join("missing.apk");
        assert!(scan(&apk).is_err());
        std::fs::write(&apk, b"not a zip").unwrap();
        assert!(scan(&apk).is_err());
        assert!(apk.exists(), "a failed scan leaves the file where it is");
        // A real finding: the running account's name, read at run time, in a signature file.
        let user = std::env::var("USERNAME").unwrap();
        let sf: &'static [u8] = Box::leak(
            format!("Created-By: {user}\r\n")
                .into_bytes()
                .into_boxed_slice(),
        );
        let entries = [
            (
                "AndroidManifest.xml",
                &b"<manifest/>"[..],
                true,
                0o100_644u32,
                0u16,
            ),
            ("META-INF/RELEASE.SF", sf, false, 0o100_644, 0),
        ];
        let bytes = crate::archive::tests::zip_bytes(&entries);
        std::fs::write(&apk, &bytes).unwrap();
        let err = format!("{:#}", scan(&apk).unwrap_err());
        assert!(err.contains("META-INF/RELEASE.SF"), "{err}");
        assert!(
            err.contains("private names list"),
            "the error says the list's state: {err}"
        );
        assert_eq!(
            std::fs::read(&apk).unwrap(),
            bytes,
            "a failed scan leaves the file where it is, unchanged"
        );
        assert!(!unverified_path(&apk).exists());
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
