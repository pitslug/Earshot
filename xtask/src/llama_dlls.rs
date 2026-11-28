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

/// llama-cpp-sys-2's `<out_dir>` directories named in cargo's JSON build messages, in order,
/// without repeats.
fn out_dirs(messages: &str) -> Vec<PathBuf> {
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
            let dir = PathBuf::from(out);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// The one llama-cpp-sys-2 `<out_dir>` of the build in `messages`.
///
/// # Errors
/// None, or more than one (two llama.cpp builds cannot both be beside one binary).
fn one_out_dir(messages: &str) -> Result<PathBuf> {
    let dirs = out_dirs(messages);
    match dirs.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("cargo reported no llama-cpp-sys-2 build output (no llama.cpp libraries)"),
        many => bail!("cargo reported several llama-cpp-sys-2 builds: {many:?}"),
    }
}

/// llama-cpp-sys-2's `<out_dir>/bin` directories named in cargo's JSON build messages, in
/// order, without repeats.
#[must_use]
pub fn bin_dirs(messages: &str) -> Vec<PathBuf> {
    out_dirs(messages)
        .into_iter()
        .map(|d| d.join("bin"))
        .collect()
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

/// llama.cpp's Android shared libraries of the Android build in `profile`
/// (`<target-dir>\aarch64-linux-android\release`, T10.4d), sorted by name.
///
/// cargo-ndk 4.1.2 reads cargo's JSON messages itself and passes on only compiler messages,
/// so the build's `out_dir` is not in what xtask captures: the set is found on disk instead.
/// Exactly one `build/llama-cpp-sys-2-*/out/lib` holding `libllama.so` must exist (the
/// Android build always has one package set and no features, so a second is another build's
/// output), its `.so` set is checked by [`so_set`], and each library's link in `profile`
/// itself (written by llama-cpp-sys-2's build script, which never replaces one that exists)
/// must have the same bytes.
///
/// # Errors
/// No llama-cpp-sys-2 build, more than one, an unreadable folder, a missing required
/// library, or a link in `profile` that is missing or differs from the build's library.
pub fn android_libs(profile: &Path) -> Result<Vec<PathBuf>> {
    let build = profile.join("build");
    let mut libs = Vec::new();
    for e in
        std::fs::read_dir(&build).with_context(|| format!("cannot read {}", build.display()))?
    {
        let e = e?;
        let lib = e.path().join("out").join("lib");
        if e.file_name()
            .to_string_lossy()
            .starts_with("llama-cpp-sys-2-")
            && lib.join("libllama.so").is_file()
        {
            libs.push(lib);
        }
    }
    libs.sort();
    let lib = match libs.as_slice() {
        [one] => one,
        [] => bail!("no llama-cpp-sys-2 Android build under {}", build.display()),
        many => bail!(
            "several llama-cpp-sys-2 Android builds: {many:?}; run `cargo clean --release \
             --target aarch64-linux-android -p llama-cpp-sys-2` with the same target folder"
        ),
    };
    let mut names = Vec::new();
    for e in std::fs::read_dir(lib).with_context(|| format!("cannot read {}", lib.display()))? {
        let e = e?;
        if e.file_type()?.is_file() {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let set = so_set(&names).map_err(|e| anyhow!("{e} ({})", lib.display()))?;
    for n in &set {
        ensure!(
            same_bytes(&lib.join(n), &profile.join(n))?,
            "{} is missing or differs from llama-cpp-sys-2's build ({}): llama-cpp-sys-2 never \
             replaces a link that exists, so delete {n} from {} and build again",
            profile.join(n).display(),
            lib.display(),
            profile.display()
        );
    }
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
    let src = &one_out_dir(messages)?.join("bin");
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
    fn build_llama_android_libs_come_from_one_build() {
        // A profile folder as cargo leaves it: llama-cpp-sys-2's out dir under `build`, and
        // its build script's links to the libraries in the profile itself.
        let root = tmp("android");
        let profile = root.join("release");
        let lib = profile
            .join("build")
            .join("llama-cpp-sys-2-abc")
            .join("out")
            .join("lib");
        std::fs::create_dir_all(lib.join("cmake")).unwrap();
        for n in ANDROID_REQUIRED {
            std::fs::write(lib.join(n), n).unwrap();
            std::fs::write(profile.join(n), n).unwrap();
        }
        std::fs::write(lib.join("libggml.a"), "a").unwrap();
        // The build script's own folder (no `out/lib`) and other packages never count.
        std::fs::create_dir_all(profile.join("build").join("llama-cpp-sys-2-0f0f")).unwrap();
        std::fs::create_dir_all(
            profile
                .join("build")
                .join("whisper-rs-sys-1")
                .join("out")
                .join("lib"),
        )
        .unwrap();
        let libs = android_libs(&profile).unwrap();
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

        // A link in the profile left from an earlier build (llama-cpp-sys-2 never replaces
        // one that exists): refused, by name.
        std::fs::write(profile.join("libggml.so"), "older").unwrap();
        let e = android_libs(&profile).unwrap_err();
        assert!(format!("{e}").contains("libggml.so"), "{e}");
        std::fs::remove_file(profile.join("libggml.so")).unwrap();
        let e = android_libs(&profile).unwrap_err();
        assert!(format!("{e}").contains("libggml.so"), "{e}");
        std::fs::write(profile.join("libggml.so"), "libggml.so").unwrap();
        android_libs(&profile).unwrap();

        // Two llama.cpp builds, no build, or a build missing a library: errors.
        let other = profile
            .join("build")
            .join("llama-cpp-sys-2-def")
            .join("out")
            .join("lib");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("libllama.so"), "x").unwrap();
        let e = android_libs(&profile).unwrap_err();
        assert!(format!("{e}").contains("several"), "{e}");
        std::fs::remove_dir_all(profile.join("build").join("llama-cpp-sys-2-def")).unwrap();
        assert!(android_libs(&root.join("nothing")).is_err());
        std::fs::remove_file(lib.join("libggml-cpu.so")).unwrap();
        let e = android_libs(&profile).unwrap_err();
        assert!(format!("{e}").contains("libggml-cpu.so"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
