//! What the phone prints (T10.8 closing review): tao sends the process's stdout and stderr to
//! logcat (tag `RustStdoutStderr`), so a print that formats a value could put transcript text, a
//! name or a path there. Every print in the phone's Rust (this crate and its Android adapter
//! crates, `#[cfg(test)]` items left out, whole test files held to it too) prints one string
//! literal with no `{}` argument, or is a reviewed exception below with its reason. `dbg!` is
//! never allowed. The panic hook (`crash`) keeps panic messages out.

/// The print macros the scan reads, each a whole identifier followed by `!`.
const PRINTS: &[&str] = &["println!", "eprintln!", "print!", "eprint!", "dbg!"];

/// Prints reviewed to format only what they say: (file name, the call's text from its macro name
/// to its closing parenthesis, why).
const REVIEWED: &[(&str, &str, &str)] = &[(
    "crash.rs",
    "eprintln!(\"{}\", panic_line(location))",
    "the panic hook's line: fixed words and the panic's file:line, never its message",
)];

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
/// literal with no `{}` argument (an escaped `{{` or `}}` is text), then `)`. Returns the index
/// after the `)` when it is.
fn plain_literal_call(text: &str, open: usize) -> Option<usize> {
    let skip = |i: usize| i + text[i..].len() - text[i..].trim_start().len();
    let start = skip(open + 1);
    let (end, contents) = literal_at(text, start)?;
    if contents.replace("{{", "").replace("}}", "").contains('{') {
        return None;
    }
    let mut i = skip(end);
    if text[i..].starts_with(',') {
        i = skip(i + 1);
    }
    text[i..].starts_with(')').then_some(i + 1)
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

/// Every print in `source` that is not one plain literal and not reviewed for `file`: its text.
fn unplain_prints(file: &str, source: &str) -> Vec<String> {
    let text = crate::shipped_scan::shipped(source);
    let code = crate::source_scan::blank(&text);
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut found = Vec::new();
    for name in PRINTS {
        for (at, _) in code.match_indices(name) {
            if at > 0 && ident(code.as_bytes()[at - 1]) {
                continue;
            }
            let after = at + name.len();
            let Some(open) = code[after..]
                .find(|c: char| !c.is_whitespace())
                .map(|o| after + o)
                .filter(|&o| code.as_bytes()[o] == b'(')
            else {
                // A print with braces or brackets is never one plain literal in parentheses.
                found.push(text[at..after].to_owned());
                continue;
            };
            let call = call_text(&text, &code, at, open);
            if *name != "dbg!" && plain_literal_call(&text, open).is_some() {
                continue;
            }
            if REVIEWED.iter().any(|(f, c, _)| *f == file && *c == call) {
                continue;
            }
            found.push(call.to_owned());
        }
    }
    found
}

#[test]
fn phone_prints_only_fixed_words() {
    let files = crate::network_scan::phone_rust();
    assert!(files.len() > 10, "found too few files: {}", files.len());
    let mut found = Vec::new();
    let mut prints = 0;
    for (path, text) in &files {
        let name = path.file_name().unwrap().to_string_lossy();
        let code = crate::source_scan::blank(&crate::shipped_scan::shipped(text));
        prints += PRINTS
            .iter()
            .map(|p| code.matches(p).count())
            .sum::<usize>();
        for call in unplain_prints(&name, text) {
            found.push(format!("{}: {call}", path.display()));
        }
    }
    assert!(found.is_empty(), "prints that format a value: {found:#?}");
    assert!(prints >= 4, "the scan read the phone's prints: {prints}");
    // Every reviewed exception still names a print that is there.
    for (file, call, _) in REVIEWED {
        let (_, text) = files
            .iter()
            .find(|(p, _)| p.file_name().is_some_and(|n| n == *file))
            .unwrap_or_else(|| panic!("no file {file}"));
        assert!(text.contains(call), "{file} no longer holds {call}");
    }
}

/// The controls: a print formatting a value is reported exactly once, placed after each kind of
/// test-only item (and not where it is test-only); a fixed literal, an escaped brace and a
/// commented print are not; `dbg!` always is; a reviewed print only in its own file.
#[test]
fn print_scan_reports_a_print_that_formats_a_value() {
    for line in [
        "eprintln!(\"failed: {e}\");",
        "eprintln!(\"failed: {}\", e);",
        "println!(\"{x:?}\");",
        "eprint!(\"{}\", path.display());",
        "dbg!(\"fixed\");",
        "eprintln!(concat!(\"a\", \"b\"));",
    ] {
        for planted in crate::source_scan::after_test_items(line) {
            assert_eq!(unplain_prints("x.rs", &planted).len(), 1, "{planted}");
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
    ] {
        assert!(unplain_prints("x.rs", fine).is_empty(), "{fine}");
    }
    let (file, call, _) = REVIEWED[0];
    let source = format!("fn f() {{\n    {call};\n}}\n");
    assert!(unplain_prints(file, &source).is_empty());
    assert_eq!(unplain_prints("other.rs", &source), [call]);
}
