//! The phone's store and its read commands (T10.2b1a).

use std::path::PathBuf;

use earshot_runtime::RuntimeError;
use earshot_views::ViewError;

use super::*;

/// A directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("earshot-android-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn phone_store_is_created_in_the_folder_it_is_given_and_lists_no_meetings() {
    let dir = TempDir::new("open");
    let root = dir.0.join("app-data");
    let services = open_services(&root).unwrap();
    assert!(
        root.join("earshot.db").is_file(),
        "the store is in the app's own folder"
    );
    assert_eq!(meeting_list(&services).unwrap().meetings, []);
    // Opening again reads the same store.
    drop(services);
    assert!(open_services(&root).is_ok());
}

#[test]
fn phone_store_that_cannot_be_created_is_the_data_folder_error() {
    let dir = TempDir::new("blocked");
    let root = dir.0.join("not-a-folder");
    std::fs::write(&root, b"a file where the folder should be").unwrap();
    let e = open_services(&root).unwrap_err();
    assert_eq!(e.kind, DATA_FOLDER_KIND);
    assert_eq!(e.message, DATA_FOLDER_COPY);
    assert!(!e.retryable);
}

#[test]
fn phone_store_saved_by_a_newer_earshot_is_the_newer_data_error() {
    let dir = TempDir::new("newer");
    let root = dir.0.join("app-data");
    drop(open_services(&root).unwrap());
    // SQLite's `user_version` (header bytes 60..64, big-endian) past this build's.
    let db = root.join("earshot.db");
    let mut bytes = std::fs::read(&db).unwrap();
    bytes[60..64].copy_from_slice(&9_999u32.to_be_bytes());
    std::fs::write(&db, bytes).unwrap();
    let e = open_services(&root).unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str()),
        (NEWER_DATA_KIND, NEWER_DATA_COPY)
    );
}

#[test]
fn phone_errors_have_the_desktops_shape_and_fixed_copy() {
    let gone = PhoneError::from(ViewError::NotFound);
    assert_eq!(
        (gone.kind.as_str(), gone.message.as_str(), gone.retryable),
        ("meeting_not_found", NOT_FOUND_COPY, false)
    );
    let e = PhoneError::from(ViewError::Runtime(RuntimeError::Poisoned));
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        (
            "internal",
            READ_FAILED_COPY,
            RuntimeError::Poisoned.is_retryable()
        )
    );
    // The UI reads exactly these three fields, as from the desktop's `IpcError`.
    let json = serde_json::to_value(&gone).unwrap();
    let mut keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["kind", "message", "retryable"]);
}
