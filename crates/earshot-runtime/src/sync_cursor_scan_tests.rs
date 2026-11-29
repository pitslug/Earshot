//! T10.8s: the pull cursor goes back only through the one rule. In the runtime's shipped code
//! `pull_seq` is assigned only in `Cursor::rewind` and `advance_cursor`, no struct literal
//! sets `pull_seq: 0`, no default record is built outside reading an absent one and
//! `for_new_vault`, and nothing deletes the `sync-cursor` record (removal rewinds it). The
//! fields cannot simply be made private: `sync`'s child modules (the engine, Repair, setup)
//! would still see them, so a scan is what pins it. Every name contains `sync`.

use std::path::{Path, PathBuf};

use crate::local::tests::{after_test_items, production_files, shipped_code};

/// The one place each kind of cursor write is allowed: (file, function, kind, reason).
const ALLOWED: &[(&str, &str, &str, &str)] = &[
    (
        "crates/earshot-runtime/src/sync/mod.rs",
        "rewind",
        ASSIGN,
        "the one rule: pull_seq to 0 with the count bumped",
    ),
    (
        "crates/earshot-runtime/src/sync/mod.rs",
        "advance_cursor",
        ASSIGN,
        "the compare-and-set that moves the cursor forward",
    ),
    (
        "crates/earshot-runtime/src/sync/mod.rs",
        "for_new_vault",
        DEFAULT,
        "a new vault keeps only the count, then rewinds",
    ),
    (
        "crates/earshot-runtime/src/sync/mod.rs",
        "decode_cursor",
        DEFAULT,
        "an absent or unreadable record reads as the start of the vault (nothing is written)",
    ),
];

const ASSIGN: &str = "pull_seq assigned";
const ZERO: &str = "pull_seq: 0 literal";
const DELETE: &str = "sync-cursor deleted";
const DEFAULT: &str = "default record built";

/// Every cursor write in `code` (already shipped code), with the function it sits in: an
/// assignment to `pull_seq` (`=`, `+=`, `-=`), a `pull_seq: 0` field, and the cursor's key
/// (`SYNC_CURSOR_KEY` or `DeviceRecord::SyncCursor`) given to a call whose name holds `delete`
/// or listed in an array (the shape removal's key list had), and a default record
/// (`Cursor::default`, or `Self::default` inside an `impl` block of `Cursor`).
fn cursor_writes(code: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for at in word_positions(code, "pull_seq") {
        let rest = code[at + "pull_seq".len()..].trim_start();
        let assign = (rest.starts_with('=') && !rest.starts_with("=="))
            || rest.starts_with("+=")
            || rest.starts_with("-=");
        if assign {
            out.push((enclosing_fn(code, at), ASSIGN));
        } else if let Some(value) = rest.strip_prefix(':')
            && !value.starts_with(':')
        {
            let value = value.trim_start();
            let after = value.strip_prefix('0').map(|v| v.chars().next());
            if matches!(after, Some(c) if !c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.'))
            {
                out.push((enclosing_fn(code, at), ZERO));
            }
        }
    }
    let names_default = |at: usize, name: &str| {
        let rest = &code[at + name.len()..];
        rest.trim_start().starts_with("::")
            && word_positions(rest.trim_start(), "default").first() == Some(&2)
    };
    for at in word_positions(code, "Cursor") {
        if names_default(at, "Cursor") {
            out.push((enclosing_fn(code, at), DEFAULT));
        }
    }
    for at in word_positions(code, "Self") {
        if names_default(at, "Self") && in_impl_of(code, at, "Cursor") {
            out.push((enclosing_fn(code, at), DEFAULT));
        }
    }
    for name in ["SYNC_CURSOR_KEY", "SyncCursor"] {
        for at in word_positions(code, name) {
            if deletes(code, at) {
                out.push((enclosing_fn(code, at), DELETE));
            }
        }
    }
    out
}

/// Byte offsets of `word` in `code` as a whole identifier.
fn word_positions(code: &str, word: &str) -> Vec<usize> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    code.match_indices(word)
        .map(|(i, _)| i)
        .filter(|&i| {
            !code[..i].chars().next_back().is_some_and(ident)
                && !code[i + word.len()..].chars().next().is_some_and(ident)
        })
        .collect()
}

/// Whether the name at `at` sits in an array literal or in the arguments of a call whose name
/// holds `delete`: the first bracket left open before it decides.
fn deletes(code: &str, at: usize) -> bool {
    let mut depth = 0i32;
    for (i, c) in code[..at].char_indices().rev() {
        match c {
            ')' | ']' | '}' => depth += 1,
            '(' | '[' | '{' if depth > 0 => depth -= 1,
            '[' => return true,
            '(' => {
                let mut callee: Vec<char> = code[..i]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                callee.reverse();
                return callee.into_iter().collect::<String>().contains("delete");
            }
            '{' | ';' => return false,
            _ => {}
        }
    }
    false
}

/// Whether `at` sits inside the block of an `impl` whose header ends with the type `ty`
/// (`impl Cursor`, `impl Default for Cursor`).
fn in_impl_of(code: &str, at: usize, ty: &str) -> bool {
    word_positions(&code[..at], "impl").into_iter().any(|i| {
        let Some(open) = code[i..].find('{').map(|o| i + o) else {
            return false;
        };
        let header = code[i + 4..open].trim();
        let ends_with_ty = header
            .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            == Some(ty);
        ends_with_ty && open < at && closing_brace(code, open).is_some_and(|close| at < close)
    })
}

/// The offset of the `}` closing the `{` at `open`.
fn closing_brace(code: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in code[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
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

/// The name of the last `fn` declared before `at`, or `""`.
fn enclosing_fn(code: &str, at: usize) -> String {
    word_positions(&code[..at], "fn")
        .last()
        .map(|&f| {
            code[f + 2..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect()
        })
        .unwrap_or_default()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The scan's matcher, on what the shared reader gives it, sees each kind of cursor write
/// placed after each kind of test-only item exactly once, and none in a comment or string.
#[test]
fn sync_cursor_scan_finds_writes_after_test_items() {
    for (line, kind) in [
        ("cursor.pull_seq = 5;", ASSIGN),
        ("let c = Cursor { pull_seq: 0, ..x };", ZERO),
        ("tx.delete_local_value(SYNC_CURSOR_KEY);", DELETE),
        ("let c = Cursor::default();", DEFAULT),
    ] {
        for planted in after_test_items(line) {
            let found = cursor_writes(&shipped_code(&planted));
            assert_eq!(found, [("shipped".to_owned(), kind)], "{planted}");
        }
        let prose = format!("// {line}\nlet s = \"{line}\";\n");
        assert!(cursor_writes(&shipped_code(&prose)).is_empty(), "{prose}");
    }
    // Reads and comparisons are not writes; a key list that deletes is.
    let reads = "fn r() { if c.pull_seq == 0 { x(c.pull_seq); } let k = local_value(SYNC_CURSOR_KEY); let c = Cursor { pull_seq: 07, ..d }; }";
    assert!(cursor_writes(reads).is_empty());
    let list = "fn gone() { for key in [A, SYNC_CURSOR_KEY] { tx.delete_local_value(key); } }";
    assert_eq!(cursor_writes(list), [("gone".to_owned(), DELETE)]);
    // `Self::default` counts only inside an impl block of `Cursor`; a fallback passed by path
    // counts too; other types' defaults and `Cursor::defaults_like` do not.
    let impls = "impl Status { fn a() -> Self { Self::default() } }
impl Cursor { fn b() -> Self { Self::default() } }
fn c() -> Status { Self::default() }
fn d() { x.unwrap_or_else(Cursor::default); Cursor::defaults_like(); }";
    assert_eq!(
        cursor_writes(impls),
        [("d".to_owned(), DEFAULT), ("b".to_owned(), DEFAULT)]
    );
}

/// The runtime's shipped code writes the cursor back only in the allowed places, and every
/// allowed place is still there.
#[test]
fn sync_cursor_goes_back_only_through_the_one_rule() {
    let root = repo_root();
    let krate = root.join("crates/earshot-runtime");
    let mut found = Vec::new();
    for file in production_files(&krate) {
        let text = std::fs::read_to_string(&file).unwrap();
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let rel = rel.trim_start_matches("./").to_owned();
        for (func, kind) in cursor_writes(&shipped_code(&text)) {
            found.push((rel.clone(), func, kind));
        }
    }
    let allowed = |f: &(String, String, &str)| {
        ALLOWED
            .iter()
            .any(|(file, func, kind, _)| f.0.ends_with(file) && f.1 == *func && f.2 == *kind)
    };
    let stray: Vec<_> = found.iter().filter(|f| !allowed(f)).collect();
    assert!(
        stray.is_empty(),
        "cursor writes outside the allowed places: {stray:?}"
    );
    for (file, func, kind, _) in ALLOWED {
        assert!(
            found
                .iter()
                .any(|f| f.0.ends_with(file) && f.1 == *func && f.2 == *kind),
            "an allowed place matches nothing: {file} {func} {kind}"
        );
    }
}
