//! The phone opens a network connection only to download a model (T10.4g, PLAN D26): the
//! release APK holds INTERNET for that alone.
//!
//! What keeps it so, each pinned here or elsewhere:
//! - every HTTP request of a shipped crate goes through `earshot-net` (xtask's `net` ci step:
//!   Tauri's own HTTP client only beneath `tauri`, compiled out by `custom-protocol`, D26);
//! - the phone's Rust (this crate and its Android adapter crates) builds no network client and
//!   names no runtime service that connects (summaries, sync, updates) except the one model
//!   download, the manifest's downloader in `android_models.rs` (the manifest's hosts on hop 0,
//!   its redirect hosts after) ([`network_requests_go_only_through_the_models_download`]);
//! - the app's Kotlin opens no connection of its own ([`kotlin_opens_no_connection`]);
//! - the web page can reach only Tauri's IPC ([`web_page_reaches_only_the_ipc`]).

use std::path::{Path, PathBuf};

/// `.rs` files under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The phone's Rust: this crate and the Android adapter crates it links.
fn phone_rust() -> Vec<(PathBuf, String)> {
    let root = crate_dir().join("../../..");
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    for adapter in [
        "earshot-capture-android",
        "earshot-device-android",
        "earshot-vault-android",
    ] {
        rust_files(&root.join("crates").join(adapter).join("src"), &mut files);
    }
    files
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect()
}

/// Names that build a network client or call a service that connects. Written split so this
/// file does not hold them whole.
fn forbidden() -> Vec<String> {
    [
        ("Net", "Client"),
        ("Net", "Config"),
        ("Allow", "list"),
        ("earshot_", "net"),
        ("req", "west"),
        ("ure", "q::"),
        ("hyp", "er::"),
        ("Tcp", "Stream"),
        ("Udp", "Socket"),
        ("Tcp", "Listener"),
        ("Downloader::", "new"),
        ("Summary", "Service"),
        ("Sync", "Client"),
        ("Upd", "ater"),
        ("download::", "download("),
        ("host::", "download_model"),
        ("host::", "download_cuda_part"),
    ]
    .iter()
    .map(|(a, b)| format!("{a}{b}"))
    .collect()
}

#[test]
fn network_requests_go_only_through_the_models_download() {
    let files = phone_rust();
    assert!(files.len() > 10, "found too few files: {}", files.len());
    let mut found = Vec::new();
    for (path, text) in &files {
        for word in forbidden() {
            if text.contains(&word) {
                found.push(format!("{} names {word}", path.display()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
    // The one network path: one downloader per download, over the manifest's hosts, in
    // `android_models.rs`, handed to `phone_models::download` and nowhere else.
    let entry = concat!("Downloader::", "for_manifest");
    let users: Vec<&PathBuf> = files
        .iter()
        .filter(|(_, t)| t.contains(entry))
        .map(|(p, _)| p)
        .collect();
    assert_eq!(users.len(), 1, "{users:?}");
    assert!(users[0].ends_with("android_models.rs"), "{users:?}");
    let text = &files.iter().find(|(p, _)| p == users[0]).unwrap().1;
    assert_eq!(text.matches(entry).count(), 1);
    assert_eq!(text.matches(".fetch(").count(), 1);
    assert!(text.contains("phone_models::download("));
    // A control: the scan finds these names where they are (the runtime's download).
    let runtime = std::fs::read_to_string(
        crate_dir().join("../../../crates/earshot-runtime/src/download.rs"),
    )
    .unwrap();
    assert!(forbidden().iter().any(|w| runtime.contains(w.as_str())));
}

#[test]
fn kotlin_opens_no_connection() {
    let dir = crate_dir().join("gen/android/app/src/main/java/io/github/pitslug/earshot");
    let mut seen = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|x| x != "kt") {
            continue;
        }
        seen += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        for word in [
            concat!("java", ".net"),
            concat!("javax", ".net"),
            concat!("ok", "http"),
            concat!("Http", "URLConnection"),
            concat!("Web", "Socket"),
            concat!("Socket", "("),
            concat!("Download", "Manager"),
            concat!("loadUrl", "("),
        ] {
            assert!(!text.contains(word), "{} names {word}", path.display());
        }
    }
    assert!(seen >= 5, "found {seen} Kotlin files");
}

#[test]
fn web_page_reaches_only_the_ipc() {
    let conf: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(crate_dir().join("tauri.conf.json")).unwrap(),
    )
    .unwrap();
    let csp = conf["app"]["security"]["csp"].as_str().unwrap();
    let directives: Vec<&str> = csp.split(';').map(str::trim).collect();
    assert!(directives.contains(&"default-src 'self'"), "{csp}");
    assert!(
        directives.contains(&"connect-src ipc: http://ipc.localhost"),
        "{csp}"
    );
}
