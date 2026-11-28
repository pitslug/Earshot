//! llama.cpp's DLLs next to a built `earshot-cli.exe` (T6.21b).
//!
//! `earshot-llm-local` links llama.cpp and its ggml as DLLs (`dynamic-link`; whisper.cpp's
//! ggml stays static, AGENTS.md), and `earshot-cli.exe` delay-loads `llama.dll` for a local
//! summary. Under `cargo test` / `cargo run` cargo puts llama-cpp-sys-2's `<OUT_DIR>/bin` on
//! PATH; an exe that xtask builds and spawns directly, or that is copied elsewhere, needs
//! them beside it. [`install_beside`] copies `llama.dll` and llama.cpp's own `ggml*.dll`
//! from that directory, found from cargo's `--message-format=json` build messages, next to
//! the built exe. Nothing else is copied: whisper.cpp builds no DLL, and only llama.cpp's
//! build output is read, so its ggml and whisper's never mix.
//!
//! The Android build (T10.4d) has the same set as `.so` files: [`android_libs`] names and
//! checks it after `cargo xtask build --target aarch64-linux-android`, and copies nothing.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;

/// The DLLs every llama.cpp build has (a GPU build adds its backend's `ggml-<gpu>.dll`).
pub const REQUIRED: &[&str] = &["llama.dll", "ggml.dll", "ggml-base.dll", "ggml-cpu.dll"];

/// The shared libraries every Android llama.cpp build has (T10.4d): the `.so` names of
/// [`REQUIRED`]. llama-cpp-sys-2 installs them in `<out_dir>/lib`.
pub const ANDROID_REQUIRED: &[&str] = &[
    "libllama.so",
    "libggml.so",
    "libggml-base.so",
    "libggml-cpu.so",
];

/// The dep-info file cargo keeps beside the Android profile for `llama-cpp-sys-2`, a root of
/// the Android build (`build_args` passes `-p llama-cpp-sys-2`). Cargo writes it on a build
/// only when its contents would change (or it is missing), so its time proves nothing; what it
/// names is the build's. `cargo xtask android build` deletes it first and requires it back.
pub const ANDROID_DEP_INFO: &str = "libllama_cpp_sys_2.d";

/// llama-cpp-sys-2's `<out_dir>/bin` directories named in cargo's JSON build messages, in
/// order, without repeats.
#[must_use]
pub fn bin_dirs(messages: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for m in messages
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let is_llama = m["reason"] == "build-script-executed"
            && m["package_id"]
                .as_str()
                .is_some_and(|p| p.contains("llama-cpp-sys-2"));
        if let (true, Some(out)) = (is_llama, m["out_dir"].as_str()) {
            let dir = PathBuf::from(out).join("bin");
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// The paths of a Makefile-style dep-info text (`<target>: <dep> <dep> ...`), read with
/// Make's escapes, which cargo and rustc follow (they escape a space in a path as `\ `):
/// - a run of backslashes followed by a space or the end of a line: each `\\` pair is one
///   backslash, and an odd last backslash escapes the space (`\ ` is a space in the path) or,
///   at the end of a line, continues the line;
/// - any other backslash is itself (Windows path separators are written as they are).
///
/// So a path ending in a backslash (written `dir\\` before the separator) stays apart from
/// the next path.
fn dep_info_paths(text: &str) -> Vec<String> {
    // Join continued lines: an odd run of backslashes ends the line.
    let mut lines: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for line in text.lines() {
        let mut l = pending.take().unwrap_or_default();
        l.push_str(line);
        if l.chars().rev().take_while(|&c| c == '\\').count() % 2 == 1 {
            l.pop();
            l.push(' ');
            pending = Some(l);
        } else {
            lines.push(l);
        }
    }
    lines.extend(pending);

    let mut paths = Vec::new();
    for line in &lines {
        // Only the dependency side; a Windows target path holds a drive colon itself.
        let Some((_, deps)) = line.split_once(": ") else {
            continue;
        };
        let chars: Vec<char> = deps.chars().collect();
        let mut cur = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                let run = chars[i..].iter().take_while(|&&c| c == '\\').count();
                let next = chars.get(i + run).copied();
                if next.is_none_or(|n| n == ' ') {
                    cur.extend(std::iter::repeat_n('\\', run / 2));
                    if run % 2 == 1 && next == Some(' ') {
                        cur.push(' ');
                        i += 1;
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', run));
                }
                i += run;
            } else if c.is_whitespace() {
                if !cur.is_empty() {
                    paths.push(std::mem::take(&mut cur));
                }
                i += 1;
            } else {
                cur.push(c);
                i += 1;
            }
        }
        if !cur.is_empty() {
            paths.push(cur);
        }
    }
    paths
}

/// The `<out_dir>` of this run's llama-cpp-sys-2 build, from its dep-info `text`
/// ([`ANDROID_DEP_INFO`]): the folder of the `out/bindings.rs` the crate was compiled from
/// (llama-cpp-sys-2 writes its bindings into `OUT_DIR` and includes them), under a
/// `llama-cpp-sys-2-<hash>` build folder (cargo 1.99's layout, `build\<pkg>-<hash>\out`;
/// later cargo writes `build\<pkg>\<hash>\out`, so a toolchain bump re-checks this).
///
/// # Errors
/// No such path, or two different ones.
pub fn out_dir_from_dep_info(text: &str) -> Result<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for p in dep_info_paths(text) {
        let p = PathBuf::from(p);
        let out = p
            .parent()
            .filter(|_| p.file_name().is_some_and(|n| n == "bindings.rs"));
        let Some(out) = out.filter(|o| o.file_name().is_some_and(|n| n == "out")) else {
            continue;
        };
        let in_llama = out
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n.to_string_lossy().starts_with("llama-cpp-sys-2-"));
        if in_llama && !found.iter().any(|f| f == out) {
            found.push(out.to_path_buf());
        }
    }
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!(
            "the dep-info names no llama-cpp-sys-2 out/bindings.rs under a \
             `build\\llama-cpp-sys-2-<hash>\\out` folder (cargo 1.99's layout); after a \
             toolchain bump, check cargo's build-folder layout (later cargo writes \
             `build\\<pkg>\\<hash>\\out`) and update `out_dir_from_dep_info`"
        ),
        many => bail!("the dep-info names several llama-cpp-sys-2 builds: {many:?}"),
    }
}

/// Whether `name` is one of llama.cpp's Android shared libraries (`libllama.so`,
/// `libggml*.so`; case-sensitive, as on Linux). CMake writes no versioned names on Android.
#[must_use]
pub fn is_llama_so(name: &str) -> bool {
    name == "libllama.so"
        || name
            .strip_prefix("libggml")
            .is_some_and(|rest| rest.ends_with(".so"))
}

/// llama.cpp's Android libraries among `names`, sorted.
///
/// # Errors
/// A [`ANDROID_REQUIRED`] library missing from `names`.
pub fn so_set(names: &[&str]) -> Result<Vec<String>> {
    let mut found: Vec<String> = names
        .iter()
        .filter(|n| is_llama_so(n))
        .map(|n| (*n).to_owned())
        .collect();
    found.sort();
    found.dedup();
    for want in ANDROID_REQUIRED {
        ensure!(
            found.iter().any(|n| n == want),
            "no {want} in llama-cpp-sys-2's Android build output"
        );
    }
    Ok(found)
}

/// What to run when this run's llama.cpp build output is unusable: the exact clean of
/// llama-cpp-sys-2 for the build's `clean_args` (`native_flags::clean_args`: profile, target
/// and target folder), then the build again.
#[must_use]
pub fn android_remedy(clean_args: &str) -> String {
    format!(
        "run `cargo clean {clean_args} -p llama-cpp-sys-2`, then \
         `cargo xtask build --target aarch64-linux-android` again"
    )
}

/// llama.cpp's Android shared libraries of this run's build in `profile`
/// (`<target-dir>\aarch64-linux-android\release`, T10.4d), sorted by name: the `.so` set in
/// llama-cpp-sys-2's `<out_dir>/lib`, checked by [`so_set`].
///
/// cargo-ndk 4.1.2 reads cargo's JSON messages itself and passes on only compiler messages,
/// so the build's `out_dir` is not in what xtask captures, and a shared target folder holds
/// older `llama-cpp-sys-2-<hash>` folders (another package set, other features). This run's
/// folder is the one named in [`ANDROID_DEP_INFO`], which cargo keeps up to date for a root
/// package, writing it only when what it names changes ([`out_dir_from_dep_info`]).
///
/// The copies of these libraries that llama-cpp-sys-2's build script links into `profile`
/// itself are not checked and may be stale: it links them only when its build script runs,
/// and only where no file of that name exists, and `cargo clean -p` leaves them. Anything that
/// takes the libraries (T10.4a) copies them from `<out_dir>/lib`.
///
/// # Errors
/// No readable dep-info, a dep-info naming no build or several, an unreadable `lib` folder,
/// or a missing required library (with [`android_remedy`] for `clean_args`).
pub fn android_libs(profile: &Path, clean_args: &str) -> Result<Vec<PathBuf>> {
    let dep_info = profile.join(ANDROID_DEP_INFO);
    let text = std::fs::read_to_string(&dep_info).with_context(|| {
        format!(
            "cannot read {} (cargo writes it when llama-cpp-sys-2 is a root of the build)",
            dep_info.display()
        )
    })?;
    let lib = out_dir_from_dep_info(&text)
        .with_context(|| format!("in {}", dep_info.display()))?
        .join("lib");
    let mut names = Vec::new();
    let entries = std::fs::read_dir(&lib).map_err(|e| {
        anyhow!(
            "cannot read {} ({e}): {}",
            lib.display(),
            android_remedy(clean_args)
        )
    })?;
    for e in entries {
        let e = e?;
        if e.file_type()?.is_file() {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let set = so_set(&names)
        .map_err(|e| anyhow!("{e} ({}): {}", lib.display(), android_remedy(clean_args)))?;
    Ok(set.into_iter().map(|n| lib.join(n)).collect())
}

/// Whether `name` is one of llama.cpp's DLLs (`llama.dll`, `ggml*.dll`; ASCII case is
/// ignored, as Windows does).
#[must_use]
pub fn is_llama_dll(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "llama.dll" || (n.starts_with("ggml") && n.ends_with(".dll"))
}

/// llama.cpp's DLLs in `dir`, sorted by name.
///
/// # Errors
/// An unreadable directory, or one without every [`REQUIRED`] DLL.
pub fn dlls_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type()?.is_file() && is_llama_dll(&name) {
            found.push(e.path());
        }
    }
    found.sort();
    for want in REQUIRED {
        ensure!(
            found
                .iter()
                .any(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(*want))),
            "{} has no {want} (llama-cpp-sys-2's build output)",
            dir.display()
        );
    }
    Ok(found)
}

/// Copies llama.cpp's DLLs of the build in `messages` into the directory of `exe`; a DLL
/// already there with the same bytes is left alone (it may be loaded by a running exe).
/// Returns the file names.
///
/// # Errors
/// No llama-cpp-sys-2 build in `messages`, more than one (two llama.cpp builds cannot both
/// be beside one exe), a build without its DLLs, or a failed copy.
pub fn install_beside(messages: &str, exe: &Path) -> Result<Vec<String>> {
    let dirs = bin_dirs(messages);
    let src = match dirs.as_slice() {
        [one] => one,
        [] => bail!("cargo reported no llama-cpp-sys-2 build output (no llama.cpp DLLs to copy)"),
        many => bail!("cargo reported several llama-cpp-sys-2 builds: {many:?}"),
    };
    let dest = exe
        .parent()
        .with_context(|| format!("{} has no directory", exe.display()))?;
    let mut names = Vec::new();
    for dll in dlls_in(src)? {
        let name = dll
            .file_name()
            .context("a DLL without a name")?
            .to_os_string();
        let to = dest.join(&name);
        if !same_bytes(&dll, &to)? {
            std::fs::copy(&dll, &to)
                .with_context(|| format!("copy {} to {}", dll.display(), to.display()))?;
        }
        names.push(name.to_string_lossy().into_owned());
    }
    Ok(names)
}

/// Whether `to` is a file with the same bytes as `from`: lengths first, then SHA-256 read
/// in blocks (`ggml-cuda.dll` is about 56 MB, so neither file is read whole into memory).
pub(crate) fn same_bytes(from: &Path, to: &Path) -> Result<bool> {
    if !to.is_file() {
        return Ok(false);
    }
    let len = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.len())
            .with_context(|| format!("cannot read {}", p.display()))
    };
    if len(from)? != len(to)? {
        return Ok(false);
    }
    Ok(crate::download::sha256_file(from)? == crate::download::sha256_file(to)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_llama_dlls_compare_by_length_then_content() {
        let root = tmp("same");
        let (a, b) = (root.join("a.dll"), root.join("b.dll"));
        std::fs::write(&a, "abcd").unwrap();
        assert!(!same_bytes(&a, &b).unwrap(), "missing destination");
        std::fs::write(&b, "abc").unwrap();
        assert!(!same_bytes(&a, &b).unwrap(), "other length");
        std::fs::write(&b, "abce").unwrap();
        assert!(!same_bytes(&a, &b).unwrap(), "same length, other bytes");
        std::fs::write(&b, "abcd").unwrap();
        assert!(same_bytes(&a, &b).unwrap(), "same bytes");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "earshot-xtask-llama-dlls-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn message(out_dir: &Path) -> String {
        serde_json::json!({
            "reason": "build-script-executed",
            "package_id": "registry+https://github.com/rust-lang/crates.io-index#llama-cpp-sys-2@0.1.160",
            "out_dir": out_dir,
        })
        .to_string()
    }

    #[test]
    fn build_llama_dlls_are_found_from_the_build_messages() {
        let a = Path::new("C:/t/build/llama-cpp-sys-2-abc/out");
        let whisper = serde_json::json!({
            "reason": "build-script-executed",
            "package_id": "registry+https://github.com/rust-lang/crates.io-index#whisper-rs-sys@0.15.0",
            "out_dir": "C:/t/build/whisper-rs-sys-1/out",
        })
        .to_string();
        let msgs = format!("{whisper}\nnot json\n{}\n{}\n", message(a), message(a));
        assert_eq!(bin_dirs(&msgs), [a.join("bin")], "repeats count once");
        assert!(bin_dirs(&whisper).is_empty(), "never whisper's build");
        for yes in [
            "llama.dll",
            "LLAMA.DLL",
            "ggml.dll",
            "ggml-base.dll",
            "ggml-cuda.dll",
        ] {
            assert!(is_llama_dll(yes), "{yes}");
        }
        for no in [
            "llama.lib",
            "ggml.lib",
            "llama.pdb",
            "whisper.dll",
            "onnxruntime.dll",
            "xggml.dll",
        ] {
            assert!(!is_llama_dll(no), "{no}");
        }
    }

    #[test]
    fn build_llama_dlls_are_copied_beside_the_exe() {
        let root = tmp("copy");
        let out = root.join("build").join("llama-cpp-sys-2-abc").join("out");
        let bin = out.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for n in [
            "llama.dll",
            "ggml.dll",
            "ggml-base.dll",
            "ggml-cpu.dll",
            "ggml-cuda.dll",
        ] {
            std::fs::write(bin.join(n), n).unwrap();
        }
        // Not llama.cpp's runtime files: never copied.
        std::fs::write(bin.join("llama.lib"), "lib").unwrap();
        std::fs::write(bin.join("notes.txt"), "x").unwrap();
        let release = root.join("release");
        std::fs::create_dir_all(&release).unwrap();
        let exe = release.join("earshot-cli.exe");
        std::fs::write(&exe, "exe").unwrap();

        let msgs = message(&out);
        let names = install_beside(&msgs, &exe).unwrap();
        assert_eq!(
            names,
            [
                "ggml-base.dll",
                "ggml-cpu.dll",
                "ggml-cuda.dll",
                "ggml.dll",
                "llama.dll"
            ]
        );
        for n in &names {
            assert_eq!(std::fs::read_to_string(release.join(n)).unwrap(), *n);
        }
        assert!(!release.join("llama.lib").exists());
        assert!(!release.join("notes.txt").exists());

        // A rebuild replaces a changed DLL; an identical one is left as it is.
        std::fs::write(bin.join("llama.dll"), "llama v2").unwrap();
        install_beside(&msgs, &exe).unwrap();
        assert_eq!(
            std::fs::read_to_string(release.join("llama.dll")).unwrap(),
            "llama v2"
        );
        // Same length, other bytes: replaced too.
        std::fs::write(bin.join("llama.dll"), "llama v3").unwrap();
        install_beside(&msgs, &exe).unwrap();
        assert_eq!(
            std::fs::read_to_string(release.join("llama.dll")).unwrap(),
            "llama v3"
        );

        // No llama.cpp build, two of them, or a build without its DLLs: errors.
        assert!(install_beside("", &exe).is_err());
        let other = root.join("build").join("llama-cpp-sys-2-def").join("out");
        assert!(install_beside(&format!("{}\n{}", msgs, message(&other)), &exe).is_err());
        std::fs::remove_file(bin.join("ggml-base.dll")).unwrap();
        let e = install_beside(&msgs, &exe).unwrap_err();
        assert!(format!("{e}").contains("ggml-base.dll"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_llama_android_so_names_are_llamas_own() {
        for yes in [
            "libllama.so",
            "libggml.so",
            "libggml-base.so",
            "libggml-cpu.so",
        ] {
            assert!(is_llama_so(yes), "{yes}");
        }
        // Linux names are case-sensitive; static archives, Windows DLLs and other libraries
        // are not llama.cpp's shared set.
        for no in [
            "LIBLLAMA.SO",
            "libllama.a",
            "libggml.a",
            "llama.dll",
            "libwhisper.so",
            "libc++_shared.so",
            "libxggml.so",
            "libllama.so.1",
        ] {
            assert!(!is_llama_so(no), "{no}");
        }
    }

    #[test]
    fn build_llama_android_so_set_needs_every_required_library() {
        let names = [
            "libggml-cpu.so",
            "libllama.so",
            "libggml.a",
            "libggml.so",
            "libggml-base.so",
            "libwhisper.so",
        ];
        assert_eq!(
            so_set(&names).unwrap(),
            [
                "libggml-base.so",
                "libggml-cpu.so",
                "libggml.so",
                "libllama.so"
            ]
        );
        for gone in ANDROID_REQUIRED {
            let short: Vec<&str> = names.iter().copied().filter(|n| n != gone).collect();
            let e = so_set(&short).unwrap_err();
            assert!(format!("{e}").contains(gone), "{gone}: {e}");
        }
    }

    #[test]
    fn build_llama_android_out_dir_is_the_one_the_dep_info_names() {
        let text = concat!(
            r"C:\t\release\libllama_cpp_sys_2.rlib: C:\reg\llama-cpp-sys-2-0.1.160\src\lib.rs ",
            r"C:\t\release\build\llama-cpp-sys-2-abc\out\bindings.rs ",
            r"C:\t\release\build\whisper-rs-sys-1\out\bindings.rs",
            "\n\n",
            r"C:\t\release\libllama_cpp_sys_2.d: C:\reg\llama-cpp-sys-2-0.1.160\src\lib.rs",
            "\n# env-dep:OUT_DIR=C:\\t\\release\\build\\llama-cpp-sys-2-abc\\out\n",
        );
        assert_eq!(
            out_dir_from_dep_info(text).unwrap(),
            PathBuf::from(r"C:\t\release\build\llama-cpp-sys-2-abc\out")
        );
        // A path with a space is written with `\ ` (rustc and cargo dep-info).
        let spaced = r"x.rlib: C:\my\ dir\build\llama-cpp-sys-2-abc\out\bindings.rs";
        assert_eq!(
            out_dir_from_dep_info(spaced).unwrap(),
            PathBuf::from(r"C:\my dir\build\llama-cpp-sys-2-abc\out")
        );
        // Not llama-cpp-sys-2's bindings, none at all, or two builds: errors. The none case
        // names the build-folder layout to check after a toolchain bump.
        let e = out_dir_from_dep_info(r"x.rlib: C:\b\whisper-rs-sys-1\out\bindings.rs")
            .unwrap_err()
            .to_string();
        assert!(e.contains("cargo's build-folder layout"), "{e}");
        assert!(e.contains("toolchain bump"), "{e}");
        assert!(out_dir_from_dep_info("").is_err());
        let two = concat!(
            r"x.rlib: C:\b\llama-cpp-sys-2-abc\out\bindings.rs ",
            r"C:\b\llama-cpp-sys-2-def\out\bindings.rs"
        );
        let e = out_dir_from_dep_info(two).unwrap_err();
        assert!(format!("{e}").contains("several"), "{e}");
    }

    #[test]
    fn build_llama_dep_info_escapes_are_read_as_make_writes_them() {
        // Windows separators stay; `\ ` is a space inside a path.
        assert_eq!(
            dep_info_paths(r"t: C:\a\b.rs C:\my\ dir\c.rs"),
            [r"C:\a\b.rs", r"C:\my dir\c.rs"]
        );
        // A path ending in a backslash (`\\` before the separator) stays apart from the next
        // path, and `\\\ ` is a backslash then an escaped space.
        assert_eq!(
            dep_info_paths(r"t: C:\dir\\ C:\next.rs C:\x\\\ y.rs"),
            [r"C:\dir\", r"C:\next.rs", r"C:\x\ y.rs"]
        );
        // A path ending in a backslash at the end of a line, and a continued line.
        assert_eq!(dep_info_paths("t: C:\\dir\\\\\n"), [r"C:\dir\"]);
        assert_eq!(
            dep_info_paths("t: C:\\a.rs \\\n  C:\\b.rs\n"),
            [r"C:\a.rs", r"C:\b.rs"]
        );
        // A UNC-style leading run is literal; lines without a dependency side are skipped.
        assert_eq!(
            dep_info_paths("t: \\\\?\\C:\\a.rs\n# env-dep:OUT_DIR=C:\\o\n"),
            [r"\\?\C:\a.rs"]
        );
    }

    #[test]
    fn build_llama_android_remedy_is_the_exact_clean_of_llama() {
        let args = crate::native_flags::clean_args(
            Some("aarch64-linux-android"),
            Some(Path::new(r"C:\eb")),
        );
        assert_eq!(
            android_remedy(&args),
            r"run `cargo clean --release --target aarch64-linux-android --target-dir C:\eb -p llama-cpp-sys-2`, then `cargo xtask build --target aarch64-linux-android` again"
        );
    }

    #[test]
    fn build_llama_android_libs_come_from_this_runs_build() {
        // A shared target folder as cargo leaves it: this run's llama-cpp-sys-2 out dir, an
        // older build's (another package set) with a full set too, and the dep-info cargo
        // writes for the root `llama-cpp-sys-2`, naming this run's.
        let root = tmp("android");
        let profile = root.join("release");
        let build = profile.join("build");
        let out = build.join("llama-cpp-sys-2-abc").join("out");
        let lib = out.join("lib");
        let older = build.join("llama-cpp-sys-2-old").join("out").join("lib");
        for dir in [&lib, &older] {
            std::fs::create_dir_all(dir.join("cmake")).unwrap();
            for n in ANDROID_REQUIRED {
                std::fs::write(dir.join(n), n).unwrap();
            }
        }
        std::fs::write(lib.join("libggml.a"), "a").unwrap();
        let dep_info = format!(
            "{}: {} {}\n",
            profile.join("libllama_cpp_sys_2.rlib").display(),
            root.join("src").join("lib.rs").display(),
            out.join("bindings.rs").display()
        );
        std::fs::write(profile.join(ANDROID_DEP_INFO), &dep_info).unwrap();
        // The copies the build script links into the profile are neither needed nor read:
        // here one is stale and the rest are missing.
        std::fs::write(profile.join("libggml.so"), "older").unwrap();
        let args = "--release --target aarch64-linux-android --target-dir C:\\eb";
        let libs = android_libs(&profile, args).unwrap();
        let names: Vec<String> = libs
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "libggml-base.so",
                "libggml-cpu.so",
                "libggml.so",
                "libllama.so"
            ]
        );
        assert!(libs.iter().all(|p| p.parent() == Some(lib.as_path())));

        // This run's build missing a library: refused by name with the exact clean, even
        // though the older build holds it.
        std::fs::remove_file(lib.join("libggml-cpu.so")).unwrap();
        let e = format!("{}", android_libs(&profile, args).unwrap_err());
        assert!(e.contains("libggml-cpu.so"), "{e}");
        assert!(e.contains(&android_remedy(args)), "{e}");
        // No dep-info: refused.
        std::fs::remove_file(profile.join(ANDROID_DEP_INFO)).unwrap();
        assert!(android_libs(&profile, args).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
