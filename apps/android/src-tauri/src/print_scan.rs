//! What the phone prints (T10.8 closing and lane reviews): tao sends the process's stdout and
//! stderr to logcat (tag `RustStdoutStderr`), so anything written there that formats a value
//! could put transcript text, a name or a path in a log other tools on the phone and a bug report
//! can read. The scan covers every workspace crate the phone links (its normal dependency graph
//! for `aarch64-linux-android`, read from `cargo metadata`, so a crate the phone starts linking is
//! scanned without an edit here), each through its module declarations from its library root
//! (`#[cfg(test)]` modules and items left out). It finds:
//! - `println!`, `eprintln!`, `print!`, `eprint!`: each must print one string literal with no
//!   `{}` argument; `dbg!` never passes;
//! - `stderr()` and `stdout()` (a `write!`, `writeln!` or `write_all` on them, or a handle passed
//!   on);
//! - the `log` and `tracing` macros (`trace!`, `debug!`, `info!`, `warn!`, `error!`, `log!`,
//!   `event!`, with or without their crate's path);
//! - calls of Android's own log (`__android_log_*`).
//!
//! Each one found that is not plain is a reviewed exception in [`REVIEWED`], with its reason
//! (fixed words, counts, or a mode the phone never enters). The panic hook (`crash`) keeps panic
//! messages out.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The print macros the scan reads, each a whole identifier followed by `!`.
const PRINTS: &[&str] = &["println!", "eprintln!", "print!", "eprint!", "dbg!"];

/// The `log` and `tracing` macro names, matched as whole identifiers followed by `!`.
const LOG_MACROS: &[&str] = &[
    "trace!", "debug!", "info!", "warn!", "error!", "log!", "event!",
];

/// The standard streams, matched as whole identifiers.
const STREAMS: &[&str] = &["stderr()", "stdout()"];

/// Android's own log functions (a call: followed by `(`, not a declaration).
const ANDROID_LOG: &str = "__android_log_";

/// The reviewed exceptions: (the file's path from the repository root, its text: a print macro's
/// call from its name to its closing parenthesis, or for the other forms the trimmed line,
/// why it writes nothing of a meeting or a user).
const REVIEWED: &[(&str, &str, &str)] = &[
    (
        "apps/android/src-tauri/src/crash.rs",
        "eprintln!(\"{}\", panic_line(location))",
        "the panic hook's line: fixed words and the panic's file:line, never its message",
    ),
    (
        "crates/earshot-asr-whisper/src/evidence.rs",
        "eprintln!(\"{line}\")",
        "whisper.cpp's log echo, compiled out on Android and turned on only by the developer CLI",
    ),
    (
        "crates/earshot-runtime/src/ignore_copy.rs",
        "eprintln!(\"ignore copy: damaged rows skipped {skipped}\")",
        "fixed words and a count",
    ),
    (
        "crates/earshot-runtime/src/npu_compiled.rs",
        "eprintln!(\"{e}\")",
        "the NPU compile child's failure for its parent: a mode only the Windows app's and the \
         CLI's own exe enter (`--npu-compile`), never the phone",
    ),
    (
        "crates/earshot-runtime/src/summary_child.rs",
        "std::io::stdout(),",
        "the summary child's protocol to its parent: a mode only the Windows app's own exe enters \
         (`--summary-child`), never the phone",
    ),
    (
        "crates/earshot-runtime/src/sync/engine.rs",
        "eprintln!(\"{LISTENER_PANICKED}\")",
        "a fixed-words constant",
    ),
    (
        "crates/earshot-runtime/src/sync/host.rs",
        "eprintln!(\"{START_STEP_PANICKED}\")",
        "a fixed-words constant",
    ),
    (
        "crates/earshot-runtime/src/sync/host.rs",
        "eprintln!(\"{}\", super::LISTENER_PANICKED)",
        "a fixed-words constant",
    ),
    (
        "crates/earshot-runtime/src/sync/removal.rs",
        "eprintln!( \"removal repair: persons {} speakers {} erased {} names {} damaged rows          skipped {}\", out.persons_removed_with, out.speakers_unlinked, out.erased,          out.names_recorded, out.damaged_skipped )",
        "fixed words and counts",
    ),
    (
        "crates/earshot-store/src/db.rs",
        "eprintln!(\"identity sweep: entries dropped {n}\")",
        "fixed words and a count",
    ),
    (
        "crates/earshot-device-android/src/android.rs",
        "__android_log_write(ANDROID_LOG_ERROR, c\"earshot-device\".as_ptr(), text.as_ptr());",
        "inside `log_error`, whose every call passes a C string literal (pinned by \
         `phone_android_log_writes_only_literals`)",
    ),
];

/// One finding: its text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    text: String,
}

/// The end of a string literal starting at `at` (on its opening `"`) in `text`: the index after
/// its closing `"`, with its contents.
fn literal_at(text: &str, at: usize) -> Option<(usize, &str)> {
    let b = text.as_bytes();
    if b.get(at) != Some(&b'"') {
        return None;
    }
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some((i + 1, &text[at + 1..i])),
            _ => i += 1,
        }
    }
    None
}

/// Whether the call whose arguments start after the `(` at `open` in `text` is one plain string
/// literal with no `{}` argument (an escaped `{{` or `}}` is text), then `)`.
fn plain_literal_call(text: &str, open: usize) -> bool {
    let skip = |i: usize| i + text[i..].len() - text[i..].trim_start().len();
    let start = skip(open + 1);
    let Some((end, contents)) = literal_at(text, start) else {
        return false;
    };
    if contents.replace("{{", "").replace("}}", "").contains('{') {
        return false;
    }
    let mut i = skip(end);
    if text[i..].starts_with(',') {
        i = skip(i + 1);
    }
    text[i..].starts_with(')')
}

/// The text of the call from `at` (its macro name) to its closing `)` matching the `(` at
/// `open`, read in `code` (literals and comments blanked, offsets as in `text`).
fn call_text<'a>(text: &'a str, code: &str, at: usize, open: usize) -> &'a str {
    let mut depth = 0usize;
    for (i, c) in code[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[at..=open + i];
                }
            }
            _ => {}
        }
    }
    &text[at..]
}

/// The trimmed line of `text` holding offset `at`.
fn line_at(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    text[start..end].trim()
}

/// The offsets in `code` where `word` starts as a whole identifier (no identifier character
/// just before it).
fn whole(code: &str, word: &str) -> Vec<usize> {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    code.match_indices(word)
        .map(|(at, _)| at)
        .filter(|&at| at == 0 || !ident(code.as_bytes()[at - 1]))
        .collect()
}

/// What the scan finds in `source`: every print form that is not one plain literal, and how
/// many print macros it saw (through the same whole-identifier rule).
fn findings(source: &str) -> (Vec<Found>, usize) {
    let text = crate::shipped_scan::shipped(source);
    let code = crate::source_scan::blank(&text);
    let mut found = Vec::new();
    let mut prints = 0;
    for name in PRINTS {
        for at in whole(&code, name) {
            prints += 1;
            let after = at + name.len();
            let open = code[after..]
                .find(|c: char| !c.is_whitespace())
                .map(|o| after + o)
                .filter(|&o| code.as_bytes()[o] == b'(');
            let Some(open) = open else {
                // Braces or brackets: never one plain literal in parentheses.
                found.push(Found {
                    text: line_at(&text, at).to_owned(),
                });
                continue;
            };
            if *name != "dbg!" && plain_literal_call(&text, open) {
                continue;
            }
            found.push(Found {
                text: call_text(&text, &code, at, open).to_owned(),
            });
        }
    }
    for word in STREAMS.iter().chain(LOG_MACROS) {
        for at in whole(&code, word) {
            found.push(Found {
                text: line_at(&text, at).to_owned(),
            });
        }
    }
    for at in whole(&code, ANDROID_LOG) {
        let rest = &code[at..];
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let declared = code[..at].trim_end().ends_with("fn");
        if rest[name_end..].trim_start().starts_with('(') && !declared {
            found.push(Found {
                text: line_at(&text, at).to_owned(),
            });
        }
    }
    (found, prints)
}

/// `text` with every run of white space as one space (a call laid out over lines reads as one).
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a [`REVIEWED`] entry for `path` holds `text`.
fn reviewed(path: &str, text: &str) -> bool {
    REVIEWED
        .iter()
        .any(|(p, t, _)| *p == path && squeezed(t) == squeezed(text))
}

/// The findings of `source` (at `path` from the repository root) that no [`REVIEWED`] entry
/// holds.
fn unreviewed(path: &str, source: &str) -> Vec<String> {
    findings(source)
        .0
        .into_iter()
        .filter(|f| !reviewed(path, &f.text))
        .map(|f| f.text)
        .collect()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// The library roots of the workspace crates the phone links: its normal dependency graph for
/// `aarch64-linux-android`, from `cargo metadata`, the phone's own crate included.
fn linked_library_roots() -> Vec<(String, PathBuf)> {
    let out = std::process::Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--offline",
            "--filter-platform",
            "aarch64-linux-android",
        ])
        .current_dir(repo_root())
        .output()
        .unwrap();
    assert!(out.status.success(), "cargo metadata failed");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let members: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap())
        .collect();
    let package = |id: &str| {
        meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
            .clone()
    };
    let nodes = meta["resolve"]["nodes"].as_array().unwrap();
    let root = members
        .iter()
        .find(|id| package(id)["name"] == "earshot-android")
        .unwrap();
    let mut seen = BTreeSet::new();
    let mut todo = vec![(*root).to_owned()];
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let node = nodes.iter().find(|n| n["id"] == id.as_str()).unwrap();
        for dep in node["deps"].as_array().unwrap() {
            let normal = dep["dep_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["kind"].is_null());
            if normal {
                todo.push(dep["pkg"].as_str().unwrap().to_owned());
            }
        }
    }
    seen.iter()
        .filter(|id| members.contains(id.as_str()))
        .map(|id| {
            let p = package(id);
            let lib = p["targets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| {
                    t["kind"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k == "lib" || k == "cdylib" || k == "staticlib" || k == "rlib")
                })
                .unwrap();
            (
                p["name"].as_str().unwrap().to_owned(),
                PathBuf::from(lib["src_path"].as_str().unwrap()),
            )
        })
        .collect()
}

/// The `mod <name>;` declarations in `source`'s shipped code, each with its `#[path]` if any.
fn declared_modules(source: &str) -> Vec<(String, Option<String>)> {
    let text = crate::shipped_scan::shipped(source);
    let code = crate::source_scan::blank(&text);
    let mut out = Vec::new();
    for at in whole(&code, "mod ") {
        let rest = &code[at + 4..];
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if name_end == 0 || !rest[name_end..].trim_start().starts_with(';') {
            continue;
        }
        // Its attributes: the text since the item before it. A module under a `cfg` that needs
        // `test` (`#[cfg(all(test, windows))]`, which the shared reader does not blank) is
        // test-only too.
        let since = code[..at].rfind([';', '}', '{']).map_or(0, |i| i + 1);
        let attrs = &text[since..at];
        if attrs.contains("#[cfg(all(test,") || attrs.contains("#[cfg(test)]") {
            continue;
        }
        let path = attrs.find("#[path = \"").map(|p| {
            let s = &attrs[p + "#[path = \"".len()..];
            s[..s.find('"').unwrap()].to_owned()
        });
        out.push((rest[..name_end].to_owned(), path));
    }
    out
}

/// Every source file reached from `root` through module declarations not under `#[cfg(test)]`.
fn shipped_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    // (file, whether its child modules live in its own folder: a crate root, `mod.rs` or a
    // `#[path]` file)
    let mut todo = vec![(root.to_owned(), true)];
    while let Some((file, owns_dir)) = todo.pop() {
        let source =
            std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let dir = file.parent().unwrap().to_owned();
        let own = if owns_dir || file.file_name().is_some_and(|n| n == "mod.rs") {
            dir.clone()
        } else {
            dir.join(file.file_stem().unwrap())
        };
        for (name, path) in declared_modules(&source) {
            let child = match path {
                Some(p) => (dir.join(p), true),
                None => {
                    let flat = own.join(format!("{name}.rs"));
                    if flat.exists() {
                        (flat, false)
                    } else {
                        (own.join(&name).join("mod.rs"), false)
                    }
                }
            };
            assert!(
                child.0.exists(),
                "{} declares a missing {}",
                file.display(),
                name
            );
            todo.push(child);
        }
        files.push(file);
    }
    files
}

/// `path` from the repository root, with `/`.
fn from_root(path: &Path) -> String {
    let root = repo_root();
    path.canonicalize()
        .unwrap()
        .strip_prefix(&root)
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

/// Every shipped file of every crate the phone links: (path from the root, text).
fn phone_linked_sources() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (_, root) in linked_library_roots() {
        for file in shipped_files(&root) {
            let text = std::fs::read_to_string(&file).unwrap();
            out.push((from_root(&file), text));
        }
    }
    out
}

/// How many print macros the scan saw in everything the phone links (the whole-identifier
/// count, so an `eprintln!` is not also a `println!`) when this was last checked.
const PRINTS_SEEN: usize = 16;

#[test]
fn phone_prints_only_fixed_words() {
    let crates: Vec<String> = linked_library_roots().into_iter().map(|c| c.0).collect();
    for expected in [
        "earshot-android",
        "earshot-runtime",
        "earshot-store",
        "earshot-core",
        "earshot-sync",
        "earshot-asr-whisper",
        "earshot-device-android",
    ] {
        assert!(
            crates.iter().any(|c| c == expected),
            "{expected}: {crates:?}"
        );
    }
    let sources = phone_linked_sources();
    let mut found = Vec::new();
    let mut prints = 0;
    for (path, text) in &sources {
        prints += findings(text).1;
        for text in unreviewed(path, text) {
            found.push(format!("{path}: {text}"));
        }
    }
    assert!(found.is_empty(), "prints that format a value: {found:#?}");
    assert!(
        prints >= PRINTS_SEEN,
        "the scan read the prints: {prints} of at least {PRINTS_SEEN}"
    );
    // The whisper echo's review rests on its gate: compiled out on Android.
    let (_, evidence) = sources
        .iter()
        .find(|(p, _)| p == "crates/earshot-asr-whisper/src/evidence.rs")
        .unwrap();
    assert!(
        squeezed(evidence).contains(&squeezed(
            "#[cfg(not(target_os = \"android\"))] if self.echo.load(Ordering::Relaxed) { \
             eprintln!(\"{line}\");"
        )),
        "the whisper echo is gated off Android"
    );
    // Every reviewed exception still names a finding that is there.
    for (path, text, _) in REVIEWED {
        let (_, source) = sources
            .iter()
            .find(|(p, _)| p == path)
            .unwrap_or_else(|| panic!("no shipped file {path}"));
        assert!(
            findings(source)
                .0
                .iter()
                .any(|f| squeezed(&f.text) == squeezed(text)),
            "{path} no longer holds {text}"
        );
    }
}

/// Android's log is written only through `log_error`, and every call of it passes a C string
/// literal: nothing formatted reaches logcat that way.
#[test]
fn phone_android_log_writes_only_literals() {
    let path = repo_root().join("crates/earshot-device-android/src/android.rs");
    let code = crate::source_scan::blank(&crate::shipped_scan::shipped(
        &std::fs::read_to_string(&path).unwrap(),
    ));
    let raw = crate::shipped_scan::shipped(&std::fs::read_to_string(&path).unwrap());
    let calls = log_error_calls(&raw, &code);
    assert!(calls >= 1, "found no call of log_error");
    // The control: a formatted argument is refused.
    let planted = "fn f() {\n    log_error(&CString::new(format!(\"{x}\")).unwrap());\n}\n";
    let planted_code = crate::source_scan::blank(planted);
    assert!(std::panic::catch_unwind(|| log_error_calls(planted, &planted_code)).is_err());
}

/// How many calls of `log_error` `raw` holds, each checked to pass a `c"..."` literal (panics
/// on one that does not).
fn log_error_calls(raw: &str, code: &str) -> usize {
    let mut n = 0;
    for at in whole(code, "log_error(") {
        if code[..at].trim_end().ends_with("fn") {
            continue;
        }
        let arg = raw[at + "log_error(".len()..].trim_start();
        assert!(arg.starts_with("c\""), "log_error passes {arg:.40}");
        n += 1;
    }
    n
}

/// The controls: each form placed after each kind of test-only item is found exactly once (and
/// not where it is test-only); plain prints, look-alikes and declarations are not found; a
/// reviewed finding passes only in its own file; the print count follows the whole-identifier
/// rule.
#[test]
fn print_scan_reports_every_form_that_can_reach_logcat() {
    for line in [
        "eprintln!(\"failed: {e}\");",
        "eprintln!(\"failed: {}\", e);",
        "println!(\"{x:?}\");",
        "eprint!(\"{}\", path.display());",
        "dbg!(\"fixed\");",
        "eprintln!(concat!(\"a\", \"b\"));",
        "let _ = std::io::stderr().write_all(b\"x\");",
        "writeln!(std::io::stdout(), \"x\").ok();",
        "let _ = io::stderr().lock();",
        "log::info!(\"x\");",
        "tracing::warn!(\"x\");",
        "info!(\"x\");",
        "error!(\"{e}\");",
        "unsafe { __android_log_write(6, t, s) };",
        "unsafe { __android_log_print(6, t, f) };",
    ] {
        for planted in crate::source_scan::after_test_items(line) {
            assert_eq!(findings(&planted).0.len(), 1, "{planted}");
        }
    }
    for fine in [
        "fn f() {\n    eprintln!(\"earshot-android: fixed words\");\n}\n",
        "fn f() {\n    eprintln!(\n        \"earshot-android: fixed words\",\n    );\n}\n",
        "fn f() {\n    println!(\"braces {{written}} as text\");\n}\n",
        "fn f() {\n    eprintln!(\"a\", );\n}\n",
        "fn f() {\n    // eprintln!(\"{e}\");\n}\n",
        "fn f() {\n    let s = \"eprintln!(\\\"{e}\\\")\";\n}\n",
        "fn f() {\n    my_eprintln!(\"{e}\");\n}\n",
        "fn f() {\n    debug_assert!(x);\n    compile_error!(\"x\");\n}\n",
        "fn f() {\n    crate::log::classify(x);\n}\n",
        "impl log::Log for X {}\n",
        "unsafe extern \"C\" {\n    fn __android_log_write(p: c_int) -> c_int;\n}\n",
        "fn f() {\n    my_stderr();\n}\n",
    ] {
        assert!(findings(fine).0.is_empty(), "{fine}");
    }
    let (path, call, _) = REVIEWED[0];
    let source = format!("fn f() {{\n    {call};\n}}\n");
    assert!(unreviewed(path, &source).is_empty());
    assert_eq!(unreviewed("apps/other.rs", &source), [call]);
    // One eprintln is one print, not also a println.
    assert_eq!(
        findings("fn f() {\n    eprintln!(\"a\");\n}\n").1,
        1,
        "counted once"
    );
}

/// The module walk's controls: a test-only module and a test-only file are left out, and a
/// `#[path]` module and a nested one are reached.
#[test]
fn print_scan_walks_only_shipped_modules() {
    let src = r#"
pub mod a;
#[cfg(test)]
mod tests;
#[path = "elsewhere/b_impl.rs"]
mod b;
#[cfg(test)]
#[path = "t.rs"]
mod t;
#[cfg(all(test, windows))]
#[path = "w.rs"]
mod w;
mod inline {
    fn x() {}
}
"#;
    let found = declared_modules(src);
    assert_eq!(
        found,
        [
            ("a".to_owned(), None),
            ("b".to_owned(), Some("elsewhere/b_impl.rs".to_owned()))
        ]
    );
}
