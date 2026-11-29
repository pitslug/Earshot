//! T10.8e2a review: the test witnesses of `earshot_views::damage` (its `*_for_test` methods)
//! are public so the desktop's tests can reach them, which loses `#[cfg(test)]`'s guarantee
//! that nothing shipped calls them. This scan restores it: no shipped code of any workspace
//! member names one. The runtime runs it because its module walker
//! (`local::tests::production_files`) and shipped-code reader (`local::tests::shipped_code`,
//! over the shared `source_scan`) live here. Every name contains `damage`.

use std::path::{Path, PathBuf};

use crate::local::tests::{after_test_items, production_files, shipped_code};

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The views module whose witnesses are pinned.
const DAMAGE_RS: &str = "crates/earshot-views/src/damage.rs";

/// The `*_for_test` methods `earshot_views::damage` declares, read from its source (every
/// `fn <name>_for_test(` in it, shipped or not), so a new witness is pinned without an edit
/// here.
fn witnesses() -> Vec<String> {
    let src = std::fs::read_to_string(root().join(DAMAGE_RS)).unwrap();
    let mut names: Vec<String> = src
        .match_indices("fn ")
        .filter_map(|(at, _)| {
            let rest = &src[at + 3..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
            let name = &rest[..end];
            (name.ends_with("_for_test") && rest[end..].starts_with('(')).then(|| name.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Every workspace member's folder, read from the root manifest with its whole path (the apps'
/// folders are both `src-tauri`).
fn member_dirs(root: &Path) -> Vec<PathBuf> {
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let list = manifest
        .split_once("members = [")
        .and_then(|(_, r)| r.split_once(']'))
        .expect("workspace members list")
        .0;
    list.split(',')
        .map(|m| m.trim().trim_matches('"'))
        .filter(|m| !m.is_empty())
        .map(|m| root.join(m))
        .collect()
}

/// Whole-identifier uses of any of `names` in the shipped code `code` that are not their own
/// declaration (`fn <name>`), as `(line, name)` numbered from 1.
fn uses_in(code: &str, names: &[String]) -> Vec<(usize, String)> {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut found = Vec::new();
    for (n, line) in code.lines().enumerate() {
        let b = line.as_bytes();
        for name in names {
            for (at, _) in line.match_indices(name.as_str()) {
                let end = at + name.len();
                let whole = (at == 0 || !ident(b[at - 1])) && (end == b.len() || !ident(b[end]));
                let declared = line[..at].trim_end().ends_with("fn");
                if whole && !declared {
                    found.push((n + 1, name.clone()));
                }
            }
        }
    }
    found
}

/// No shipped code of any workspace member (every module its `lib.rs` or `main.rs` reaches
/// outside `#[cfg(test)]`, read through `shipped_code`) names a `*_for_test` method of
/// `earshot_views::damage`.
#[test]
fn damage_test_witnesses_are_named_by_no_shipped_code() {
    let root = root();
    let names = witnesses();
    for must in ["gate_for_test", "running_for_test", "started_for_test"] {
        assert!(names.iter().any(|n| n == must), "{must} in {names:?}");
    }
    let mut files = Vec::new();
    for dir in member_dirs(&root) {
        assert!(dir.join("Cargo.toml").is_file(), "{}", dir.display());
        files.extend(production_files(&dir));
    }
    let as_rel = |p: &Path| {
        p.canonicalize()
            .unwrap_or_else(|_| p.to_owned())
            .strip_prefix(&root)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default()
    };
    let rel: Vec<String> = files.iter().map(|f| as_rel(f)).collect();
    // The scan reaches the views module itself and the desktop's damage module, and leaves out
    // the desktop's damage tests, which use the witnesses by design.
    for must in [DAMAGE_RS, "apps/desktop/src-tauri/src/damage.rs"] {
        assert!(rel.iter().any(|r| r == must), "the scan reaches {must}");
    }
    assert!(
        !rel.iter().any(|r| r.ends_with("damage_tests.rs")),
        "test-only files are left out"
    );
    let mut found = Vec::new();
    for (f, r) in files.iter().zip(&rel) {
        let code = shipped_code(&std::fs::read_to_string(f).unwrap());
        for (line, name) in uses_in(&code, &names) {
            found.push(format!("{r}:{line}: {name}"));
        }
    }
    assert!(
        found.is_empty(),
        "shipped code names a test witness of earshot_views::damage:\n{}",
        found.join("\n")
    );
}

/// The control: the scan, on what it reads of a file, sees a witness named after each kind of
/// test-only item exactly once (and its declaration not at all).
#[test]
fn damage_witness_scan_finds_a_use_after_test_items() {
    let names = vec![concat!("gate_", "for_test").to_owned()];
    let line = concat!("let g = scans.gate_", "for_test();");
    for planted in after_test_items(line) {
        assert_eq!(
            uses_in(&shipped_code(&planted), &names).len(),
            1,
            "{planted}"
        );
    }
    let declared = concat!("pub fn gate_", "for_test(&self) -> Gate {}\n");
    assert!(uses_in(&shipped_code(declared), &names).is_empty());
}
