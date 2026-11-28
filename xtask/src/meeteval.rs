//! `cargo xtask meeteval-cases` (T10.6a): runs meeteval's own tcORC-WER on the invented cases
//! of `fixtures/meeteval/tcorc_inputs.json` and writes its counts to
//! `fixtures/meeteval/tcorc_expected.json`, which the Rust port in earshot-runtime's
//! `m2_prod` example (`tcorc.rs`) is tested against. Developer tooling only: nothing here is
//! shipped or runs in the app.
//!
//! 1. A throwaway virtual environment in `target/meeteval/venv`, created with CPython 3.14 from
//!    PATH ([`crate::qnn_convert::PYTHON`]).
//! 2. meeteval's build dependencies and its run-time dependency on the tcORC path from
//!    `xtask/python/requirements-meeteval-build.txt`: wheels only, every one hash-pinned
//!    (`pip install --require-hashes --no-deps --only-binary :all:`).
//! 3. meeteval itself from `xtask/python/requirements-meeteval.txt`: its source archive pinned
//!    by SHA-256 (PyPI publishes no wheel of any meeteval release), built in the venv with the
//!    host's MSVC (`--require-hashes --no-deps --no-build-isolation --no-binary meeteval`,
//!    with [`MSVC_BUILD_ENV`]), so
//!    pip fetches nothing that is not pinned. This is the owner's exception of 2026-11-29 to
//!    the wheels-only rule, for this tool only.
//! 4. `xtask/python/meeteval_cases.py` (run with `python -I`) writes the expected counts.
//!
//! pip runs with [`crate::qnn_convert::PIP_ENV`] (no version check, no prompt) and reaches only
//! PyPI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::proc::run_with_timeout;
use crate::qnn_convert::{PIP_ENV, PYTHON, needs_install, pip_args, python_matches, venv_python};

/// Deadline for creating the virtual environment.
const VENV_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Deadline for one pip install (the meeteval build compiles six C++ extensions).
const PIP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Deadline for running the cases.
const RUN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Extra environment for meeteval's build: `cl.exe` reads compiler options from `CL`.
/// meeteval's setup.py passes gcc's `-std=c++11`, which MSVC ignores (warning D9002), and its
/// time-constrained MIMO extension uses designated initialisers, which MSVC accepts only from
/// C++20 (error C7555); C++20 compiles the rest unchanged. setuptools finds the host's MSVC by
/// itself (vswhere), so no Visual Studio environment is set.
pub const MSVC_BUILD_ENV: [(&str, &str); 1] = [("CL", "/std:c++20")];
/// The file in the venv that records the SHA-256 of both requirements files it was installed
/// from.
pub const REQUIREMENTS_MARKER: &str = "earshot-meeteval-requirements.sha256";
/// The wheels installed first (build and run dependencies), relative to the repo root.
pub const BUILD_REQUIREMENTS: &str = "xtask/python/requirements-meeteval-build.txt";
/// meeteval's pinned source archive, relative to the repo root.
pub const MEETEVAL_REQUIREMENTS: &str = "xtask/python/requirements-meeteval.txt";
/// The case inputs, relative to the repo root.
pub const INPUTS: &str = "fixtures/meeteval/tcorc_inputs.json";
/// The expected counts this tool writes, relative to the repo root.
pub const EXPECTED: &str = "fixtures/meeteval/tcorc_expected.json";
/// The runner, relative to the repo root.
pub const SCRIPT: &str = "xtask/python/meeteval_cases.py";

/// The tool's virtual environment, `target/meeteval/venv` below `root`.
#[must_use]
pub fn venv_dir(root: &Path) -> PathBuf {
    root.join("target").join("meeteval").join("venv")
}

/// `pip` arguments building meeteval from its hash-pinned source archive with the build
/// dependencies already in the venv: no isolated build environment (which would fetch
/// unpinned build requirements), no dependencies, and the archive only for meeteval.
#[must_use]
pub fn source_pip_args(requirements: &Path) -> Vec<String> {
    [
        "-m",
        "pip",
        "install",
        "--require-hashes",
        "--no-deps",
        "--no-build-isolation",
        "--no-binary",
        "meeteval",
        "-r",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain(std::iter::once(requirements.display().to_string()))
    .collect()
}

fn run_step(cmd: &mut Command, what: &str, timeout: Duration) -> Result<()> {
    let done = run_with_timeout(cmd, timeout)
        .with_context(|| format!("{what} did not finish within {} s", timeout.as_secs()))?;
    eprint!("{}{}", done.stdout, done.stderr);
    ensure!(done.success, "{what} failed: {}", done.describe());
    Ok(())
}

/// Creates the venv ([`venv_dir`]) and installs the pinned wheels, then meeteval from its
/// pinned source archive, unless both are already installed (the SHA-256 of both requirements
/// files is recorded after a successful install). Returns the venv's interpreter.
///
/// # Errors
/// No or another Python on PATH, or a failed venv creation, install or build.
pub fn ensure_venv(root: &Path) -> Result<PathBuf> {
    let venv = venv_dir(root);
    if let Some(parent) = venv.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let python = venv_python(&venv);
    let build = root.join(BUILD_REQUIREMENTS);
    let source = root.join(MEETEVAL_REQUIREMENTS);
    let wanted = format!(
        "{} {}",
        crate::download::sha256_file(&build)?,
        crate::download::sha256_file(&source)?
    );
    let marker = venv.join(REQUIREMENTS_MARKER);
    if !python.is_file() {
        let mut probe = Command::new("python");
        probe.arg("--version");
        let v = run_with_timeout(&mut probe, Duration::from_secs(60))
            .context("`python --version` did not answer")?;
        let version = format!("{}{}", v.stdout, v.stderr);
        if !v.success || !v.complete() || !python_matches(&version) {
            bail!(
                "meeteval-cases needs CPython {}.{} on PATH (found: {}); the wheels are pinned \
                 for it",
                PYTHON.0,
                PYTHON.1,
                version.trim()
            );
        }
        eprintln!("meeteval-cases: creating {}", venv.display());
        run_step(
            Command::new("python").arg("-m").arg("venv").arg(&venv),
            "python -m venv",
            VENV_TIMEOUT,
        )?;
    }
    if needs_install(std::fs::read_to_string(&marker).ok().as_deref(), &wanted) {
        let _ = std::fs::remove_file(&marker);
        run_step(
            Command::new(&python).args(pip_args(&build)).envs(PIP_ENV),
            "pip install (hash-pinned wheels)",
            PIP_TIMEOUT,
        )?;
        run_step(
            Command::new(&python)
                .args(source_pip_args(&source))
                .envs(PIP_ENV)
                .envs(MSVC_BUILD_ENV),
            "pip install meeteval (hash-pinned source archive)",
            PIP_TIMEOUT,
        )?;
        std::fs::write(&marker, format!("{wanted}\n"))
            .with_context(|| format!("write {}", marker.display()))?;
    }
    Ok(python)
}

/// Runs the cases (module docs) and writes [`EXPECTED`].
///
/// # Errors
/// A failed venv, build or run.
pub fn run(root: &Path) -> Result<()> {
    let python = ensure_venv(root)?;
    run_step(
        Command::new(&python)
            .arg("-I")
            .arg(root.join(SCRIPT))
            .arg(root.join(INPUTS))
            .arg(root.join(EXPECTED))
            .current_dir(root)
            .envs(PIP_ENV),
        "meeteval_cases.py",
        RUN_TIMEOUT,
    )?;
    eprintln!("meeteval-cases: wrote {}", root.join(EXPECTED).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirement_lines(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    }

    #[test]
    fn meeteval_every_requirement_is_hash_pinned_to_one_version() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for file in [BUILD_REQUIREMENTS, MEETEVAL_REQUIREMENTS] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            let lines = requirement_lines(&text);
            assert!(!lines.is_empty(), "{file}");
            for line in lines {
                let (spec, hash) = line.split_once(" --hash=sha256:").unwrap();
                assert!(spec.contains("=="), "{file}: {line}");
                assert_eq!(hash.len(), 64, "{file}: {line}");
                assert!(
                    hash.bytes().all(|b| b.is_ascii_hexdigit()),
                    "{file}: {line}"
                );
            }
        }
        // Only meeteval is built from source.
        let source = std::fs::read_to_string(root.join(MEETEVAL_REQUIREMENTS)).unwrap();
        assert_eq!(requirement_lines(&source).len(), 1);
        assert!(requirement_lines(&source)[0].starts_with("meeteval=="));
    }

    #[test]
    fn meeteval_installs_wheels_only_then_the_pinned_source_without_isolation() {
        let wheels = pip_args(Path::new("b.txt"));
        for flag in ["--require-hashes", "--no-deps", "--only-binary", ":all:"] {
            assert!(wheels.iter().any(|a| a == flag), "{flag}");
        }
        let source = source_pip_args(Path::new("s.txt"));
        for flag in [
            "--require-hashes",
            "--no-deps",
            "--no-build-isolation",
            "--no-binary",
        ] {
            assert!(source.iter().any(|a| a == flag), "{flag}");
        }
        let at = source.iter().position(|a| a == "--no-binary").unwrap();
        assert_eq!(source[at + 1], "meeteval");
        assert!(
            !source
                .iter()
                .any(|a| a == "--index-url" || a == "--extra-index-url")
        );
        assert_eq!(
            venv_dir(Path::new("r")),
            Path::new("r").join("target").join("meeteval").join("venv")
        );
    }
}
