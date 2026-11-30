//! The phone's panic hook (as the desktop's T9.1e hook and the worker's; T10.8 closing review): a
//! panic prints where it happened and nothing else. Its message (the payload) is never read,
//! because a panic's message can hold whatever the code was handling, transcript text and names
//! included, and on the phone tao sends the process's stdout and stderr to logcat (tag
//! `RustStdoutStderr`), which other tools on the phone and a bug report can read. Rust's own
//! default hook prints the payload, so `run()` installs this first.

/// The line printed for a panic at `location` (`file:line`, or nothing when it is unknown).
#[must_use]
pub fn panic_line(location: Option<(&str, u32)>) -> String {
    match location {
        Some((file, line)) => format!("earshot-android: panicked at {file}:{line}"),
        None => "earshot-android: panicked".to_owned(),
    }
}

/// Installs the hook for the whole process; `run()` calls it first.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info.location().map(|l| (l.file(), l.line()));
        eprintln!("{}", panic_line(location));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the child panics with: it must never reach the output.
    const PAYLOAD: &str = "an-invented-transcript-line-that-must-not-be-printed";

    #[test]
    fn crash_line_names_only_the_place() {
        assert_eq!(
            panic_line(Some(("src/phone.rs", 12))),
            "earshot-android: panicked at src/phone.rs:12"
        );
        assert_eq!(panic_line(None), "earshot-android: panicked");
    }

    /// Run only as the child of [`crash_hook_prints_the_place_never_the_message`]: the hook is
    /// process-wide.
    #[test]
    #[ignore = "a helper: run by crash_hook_prints_the_place_never_the_message in a child process"]
    fn crash_hook_child_panics() {
        install_panic_hook();
        panic!("{PAYLOAD}");
    }

    #[test]
    fn crash_hook_prints_the_place_never_the_message() {
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .args([
                "--exact",
                "crash::tests::crash_hook_child_panics",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success(), "the child panicked: {text}");
        assert!(
            text.contains("earshot-android: panicked at ") && text.contains("crash.rs:"),
            "{text}"
        );
        assert!(!text.contains(PAYLOAD), "{text}");
    }

    /// The first statement of `run()` in `source` (its shipped code, comments blanked).
    fn first_in_run(source: &str) -> Option<String> {
        let code = crate::source_scan::blank(&crate::shipped_scan::shipped(source));
        let start = code.find("pub fn run() {")? + "pub fn run() {".len();
        code[start..]
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_owned)
    }

    /// `run()` installs the hook before anything else, so no panic of the app's start prints its
    /// message. The controls: a hook installed second, or not at all, is refused.
    #[test]
    fn crash_hook_is_installed_first_in_run() {
        let lib = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"),
        )
        .unwrap();
        let first = "crash::install_panic_hook();";
        assert_eq!(first_in_run(&lib).as_deref(), Some(first));
        assert_eq!(
            first_in_run(&format!(
                "pub fn run() {{\n    // a comment first\n    {first}\n}}\n"
            ))
            .as_deref(),
            Some(first)
        );
        assert_ne!(
            first_in_run(&format!(
                "pub fn run() {{\n    let b = 1;\n    {first}\n}}\n"
            ))
            .as_deref(),
            Some(first)
        );
        assert_ne!(
            first_in_run("pub fn run() {\n    let b = 1;\n}\n").as_deref(),
            Some(first)
        );
    }
}
