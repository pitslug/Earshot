//! Reading shipped code out of a source file, for the source-scan pins (T10.8b, T10.8i).
//!
//! The one rule: comments and literals are blanked ([`blank`]) and then only the item each
//! `#[cfg(test)]` guards is dropped ([`without_test_items`]), never the rest of the file. Test
//! only; std only. earshot-capture-wasapi compiles this same file into its loop tests by
//! `#[path]` (it cannot depend on the runtime), so a change here changes both crates' scans;
//! nothing here may name `crate::`.

/// `src` with every comment, string, raw string, byte string and character literal blanked to
/// spaces (newlines kept, so offsets and line numbers stay), so SQL text or prose never counts.
pub(crate) fn blank(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    let wipe = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    while i < b.len() {
        let rest = &b[i..];
        if rest.starts_with(b"//") {
            let end = rest
                .iter()
                .position(|&c| c == b'\n')
                .map_or(b.len(), |e| i + e);
            wipe(&mut out, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let mut depth = 0;
            let mut j = i;
            while j < b.len() {
                if b[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if b[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            wipe(&mut out, i, j);
            i = j;
        } else if let Some(hashes) = raw_string_start(rest) {
            // r"..", r#".."#, br#".."#: ends at a quote followed by the same hashes.
            let open = rest.iter().position(|&c| c == b'"').unwrap() + 1;
            let close = format!("\"{}", "#".repeat(hashes));
            let end = b[i + open..]
                .windows(close.len())
                .position(|w| w == close.as_bytes())
                .map_or(b.len(), |e| i + open + e + close.len());
            wipe(&mut out, i, end);
            i = end;
        } else if rest[0] == b'"' || rest.starts_with(b"b\"") {
            let mut j = i + if rest[0] == b'"' { 1 } else { 2 };
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            wipe(&mut out, i, (j + 1).min(b.len()));
            i = j + 1;
        } else if rest[0] == b'\'' {
            // A character literal ('x', '\n', '\u{..}'), not a lifetime ('a).
            let close = if rest.get(1) == Some(&b'\\') {
                rest[2..].iter().position(|&c| c == b'\'').map(|p| p + 3)
            } else {
                let ch_len = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                (rest.get(1 + ch_len) == Some(&b'\'')).then_some(2 + ch_len)
            };
            match close {
                Some(n) => {
                    wipe(&mut out, i, i + n);
                    i += n;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// The number of `#` of a raw string starting at `rest` (`r"`, `r#"`, `br#"`), if it is one.
fn raw_string_start(rest: &[u8]) -> Option<usize> {
    let body = rest
        .strip_prefix(b"br")
        .or_else(|| rest.strip_prefix(b"r"))?;
    let hashes = body.iter().take_while(|&&c| c == b'#').count();
    (body.get(hashes) == Some(&b'"')).then_some(hashes)
}

/// `text` with every item guarded by an outer `#[cfg(test)]` blanked (newlines kept, so offsets
/// and line numbers stay), and everything else, literals and comments included, as it was.
/// Items are found on the [`blank`]ed text, so an attribute or bracket inside a literal or
/// comment never counts: after the attribute and any further attributes, the item ends at the
/// matching `}` of its first `{`, or at a `;` or `,` outside brackets before any `{` (a
/// `mod x;`, a const, a struct field or a field initialiser), or before a `}`, `)` or `]` that
/// closes the block or list around it (the last element of a list with no trailing comma).
/// `<` and `>` are not counted (`->` and comparisons make them unreliable): a generic argument
/// list inside the item holds no `;` or `{`, so its commas only end the item early (more code
/// read, never less), and the one case left, `#[cfg(test)]` on the last generic parameter of an
/// item's own `<..>` list, is not written in this workspace. Other forms (`#[cfg(all(test,
/// ..))]`) are read as shipped: more code, never less.
pub(crate) fn without_test_items(text: &str) -> String {
    const ATTR: &str = "#[cfg(test)]";
    let blanked = blank(text);
    let code = blanked.as_str();
    let b = code.as_bytes();
    let mut out = text.as_bytes().to_vec();
    let mut from = 0;
    while let Some(found) = code[from..].find(ATTR) {
        let start = from + found;
        let mut i = start + ATTR.len();
        // Further attributes on the same item.
        loop {
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if !code[i..].starts_with("#[") {
                break;
            }
            let mut depth = 0;
            while i < b.len() {
                match b[i] {
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        let (mut brackets, mut braces, mut opened) = (0i64, 0i64, false);
        let mut end = b.len();
        while i < b.len() {
            match b[i] {
                b'(' | b'[' => brackets += 1,
                // The last element of a list with no trailing comma: its closing bracket ends
                // the item, as `}` does below.
                b')' | b']' if !opened && brackets == 0 => {
                    end = i;
                    break;
                }
                b')' | b']' => brackets -= 1,
                b'{' => {
                    braces += 1;
                    opened = true;
                }
                b'}' if !opened => {
                    end = i;
                    break;
                }
                b'}' => {
                    braces -= 1;
                    if braces == 0 {
                        end = i + 1;
                        break;
                    }
                }
                b';' | b',' if !opened && brackets == 0 => {
                    end = i + 1;
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        // Whole characters only: an item starts at `#` and ends at an ASCII delimiter or the
        // end, and blanking keeps every byte offset, so a wiped range never splits a character.
        for c in &mut out[start..end] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
        from = end.max(start + ATTR.len());
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Planted sources for each scan's control: `line` (a statement) once in shipped code after a
/// test-only item of each kind a reading has missed, and also inside the test items, so a scan
/// reading correctly finds it exactly once in each. The three are: after an inline test module
/// holding a brace in a string, after a test-only struct field, initialiser and function, and
/// in the body of a function whose last parameter is test-only.
pub(crate) fn after_test_items(line: &str) -> [String; 3] {
    [
        format!(
            "#[cfg(test)]\nmod tests {{\n    fn t() {{\n        let s = \"}}\";\n        {line}\n    }}\n}}\nfn shipped() {{\n    {line}\n}}\n"
        ),
        format!(
            "struct S {{\n    #[cfg(test)]\n    hook: u8,\n    y: u8,\n}}\nfn new() -> S {{\n    S {{\n        #[cfg(test)]\n        hook: 0,\n        y: 1,\n    }}\n}}\n#[cfg(test)]\nfn t() {{\n    {line}\n}}\nfn shipped() {{\n    {line}\n}}\n"
        ),
        format!("fn shipped(a: u8, #[cfg(test)] hook: Hook) -> u8 {{\n    {line}\n    a\n}}\n"),
    ]
}
