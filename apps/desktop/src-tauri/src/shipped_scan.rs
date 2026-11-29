//! What the app's source scans read (T10.8k): a source file with every `#[cfg(test)]` item
//! blanked and everything else, literals and comments included, as it was, through the runtime's
//! shared reader (compiled here by `#[path]`: the runtime keeps it private to its own tests).

/// The shipped code of `source`, lines and offsets kept.
pub(crate) fn shipped(source: &str) -> String {
    crate::source_scan::without_test_items(source)
}

/// Every stretch of `code` from an occurrence of `start` to the first `end` after it (or the end
/// of `code`): one per occurrence, so a second item with the same start is seen too.
pub(crate) fn bodies<'a>(code: &'a str, start: &str, end: &str) -> Vec<&'a str> {
    code.match_indices(start)
        .map(|(at, _)| {
            let rest = &code[at..];
            &rest[..rest.find(end).unwrap_or(rest.len())]
        })
        .collect()
}
