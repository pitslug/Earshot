//! The phone's store and its read commands (T10.2b1a).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use earshot_core::identity::EntityId;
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
        (
            "meeting_not_found",
            earshot_views::MEETING_NOT_FOUND_COPY,
            false
        )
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
    // The UI reads the fields of the shared table, as from the desktop's `IpcError`
    // (`fixtures/ui/ipc_error_shape.json`, which the desktop's test reads too).
    let table: serde_json::Value =
        serde_json::from_str(include_str!("../../../../fixtures/ui/ipc_error_shape.json")).unwrap();
    let mut want: Vec<&str> = table["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    want.sort_unstable();
    for e in [gone, e, opening_error()] {
        let json = serde_json::to_value(&e).unwrap();
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, want);
    }
}

#[test]
fn phone_errors_use_the_kinds_the_desktop_shares() {
    assert_eq!(
        PhoneError::from(ViewError::NotFound),
        PhoneError {
            kind: earshot_views::MEETING_NOT_FOUND_KIND.into(),
            message: earshot_views::MEETING_NOT_FOUND_COPY.into(),
            retryable: false,
        }
    );
}

/// T10.2b1a: a command that arrives while the store is still opening waits for the open and
/// answers from the store it opened, not an error. The command is seen waiting (the slot's own
/// count of waiters, never a sleep) before the store is put in.
#[test]
fn phone_list_before_the_store_has_opened_waits_and_answers() {
    let dir = TempDir::new("before-open");
    let slot = Arc::new(StoreSlot::default());
    let asker = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || list_from(&slot, Duration::from_secs(600)))
    };
    assert!(
        slot.wait_for_waiters(1, Duration::from_secs(60)),
        "the command never started waiting"
    );

    slot.fill(open_services(&dir.0.join("app-data")));
    assert_eq!(asker.join().unwrap().unwrap().meetings, []);
}

/// A store that did not open in time says so (busy, retryable); one that failed to open says
/// why, to every command.
#[test]
fn phone_list_says_when_the_store_is_still_opening_or_failed() {
    let slot = StoreSlot::default();
    let e = list_from(&slot, Duration::ZERO).unwrap_err();
    assert_eq!(e, opening_error());
    assert!(e.retryable);
    slot.fill(Err(data_folder_error(None)));
    for _ in 0..2 {
        assert_eq!(
            list_from(&slot, Duration::ZERO).unwrap_err().kind,
            DATA_FOLDER_KIND
        );
    }
}

/// The open runs on its own thread and fills the slot the commands read.
#[test]
fn phone_store_opens_on_its_own_thread_into_the_slot() {
    let dir = TempDir::new("thread-open");
    let slot = Arc::new(StoreSlot::default());
    start_opening(&slot, Ok(dir.0.join("app-data")));
    let services = slot.services(Duration::from_secs(600)).unwrap();
    assert_eq!(meeting_list(&services).unwrap().meetings, []);
    // A folder Android could not name is the data folder error, through the same slot.
    let none = Arc::new(StoreSlot::default());
    start_opening(&none, Err(data_folder_error(None)));
    assert_eq!(
        none.services(Duration::from_secs(600)).unwrap_err().kind,
        DATA_FOLDER_KIND
    );
}

/// The open runs on the thread `start_opening` starts, not on its caller: it returns while the
/// open is held at a gate and the slot is still empty, and the slot fills once the gate opens.
#[test]
fn phone_store_open_does_not_run_on_the_callers_thread() {
    let dir = TempDir::new("gated-open");
    let root = dir.0.join("app-data");
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let slot = Arc::new(StoreSlot::default());
    start_opening_with(
        &slot,
        Box::new(move || {
            // Bounded, so an open run inline on the caller fails the test below, never hangs it.
            let _ = gate.recv_timeout(Duration::from_secs(60));
            open_services(&root)
        }),
        spawn_named,
    );
    assert!(
        slot.lock().opened.is_none(),
        "the open ran before start_opening returned"
    );
    release.send(()).unwrap();
    let services = slot.services(Duration::from_secs(600)).unwrap();
    assert_eq!(meeting_list(&services).unwrap().meetings, []);
}

/// A panicking open fills the slot with the data folder error (and the thread ends normally).
#[test]
fn phone_store_open_that_panics_fills_the_slot_with_the_data_folder_error() {
    let slot = Arc::new(StoreSlot::default());
    start_opening_with(
        &slot,
        Box::new(|| panic!("an invented failure inside the open")),
        spawn_named,
    );
    let e = slot.services(Duration::from_secs(60)).unwrap_err();
    assert_eq!(e, data_folder_error(None));
}

/// A thread that cannot start fills the slot once with the data folder error, and wakes a
/// command already waiting for it.
#[test]
fn phone_store_open_whose_thread_cannot_start_fills_the_slot_once() {
    fn refuse(_: &'static str, _: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
        Err(std::io::Error::other("no thread"))
    }
    let slot = Arc::new(StoreSlot::default());
    let asker = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || slot.services(Duration::from_secs(600)))
    };
    assert!(
        slot.wait_for_waiters(1, Duration::from_secs(60)),
        "the command never started waiting"
    );
    start_opening_with(&slot, Box::new(|| panic!("never run")), refuse);
    assert_eq!(asker.join().unwrap().unwrap_err(), data_folder_error(None));
    // Filled once: a later result changes nothing.
    let dir = TempDir::new("refused-thread");
    slot.fill(open_services(&dir.0.join("app-data")));
    assert_eq!(
        slot.services(Duration::ZERO).unwrap_err(),
        data_folder_error(None)
    );
}

/// T10.2b1b: the phone answers the meeting detail with the desktop's shared builder: an id it
/// cannot read is `invalid_id`, an unknown meeting `meeting_not_found`, each with the copy both
/// apps share; a command before the store has opened waits for it.
#[test]
fn phone_meeting_detail_reads_through_the_shared_builder() {
    let dir = TempDir::new("detail");
    let slot = Arc::new(StoreSlot::default());
    let unknown = EntityId::from_bytes([9; 16]).to_string();
    let asker = {
        let (slot, unknown) = (Arc::clone(&slot), unknown.clone());
        std::thread::spawn(move || detail_from(&slot, &unknown, Duration::from_secs(600)))
    };
    assert!(
        slot.wait_for_waiters(1, Duration::from_secs(60)),
        "the command never started waiting"
    );
    slot.fill(open_services(&dir.0.join("app-data")));
    assert_eq!(
        asker.join().unwrap().unwrap_err(),
        PhoneError::from(ViewError::NotFound)
    );
    let e = detail_from(&slot, "not an id", Duration::ZERO).unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        (
            earshot_views::INVALID_ID_KIND,
            earshot_views::INVALID_ID_COPY,
            false
        )
    );
}

/// T10.2b1b: a meeting stored the way the runtime stores it reads through the phone's detail
/// command: its header, transcript and speakers come from the shared builder.
#[test]
fn phone_meeting_detail_of_a_stored_meeting() {
    let dir = TempDir::new("detail-stored");
    let slot = Arc::new(StoreSlot::default());
    slot.fill(open_services(&dir.0.join("app-data")));
    let services = slot.services(Duration::ZERO).unwrap();
    let f = earshot_views_testkit::call_meeting(&services, 1);
    let d = detail_from(&slot, &f.meeting.to_string(), Duration::ZERO).unwrap();
    assert_eq!(d.id, f.meeting.to_string());
    assert_eq!(d.header.title, "Vendor review");
    let lines: Vec<String> = d.transcript.iter().map(|r| r.segment_id.clone()).collect();
    let want: Vec<String> = f.segments.iter().map(ToString::to_string).collect();
    assert_eq!(lines, want);
    assert_eq!(d.transcript[0].text, "shall we split the order");
    assert_eq!(d.speakers.len(), 3);
    // The phone knows none of the user's other computers and nothing waits.
    assert_eq!(d.waiting_for, None);
}

#[test]
fn phone_app_info_is_the_crates_version_in_the_desktops_shape() {
    let dir = PathBuf::from("phone-data");
    let info = app_info_in(Some(dir.clone()));
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert!(!info.version.is_empty());
    assert_eq!(info.data_dir, dir.display().to_string());
    // The shape of the desktop's `AppInfo` (bindings.ts): exactly these two fields.
    let json = serde_json::to_value(&info).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["data_dir", "version"]);
    // No data folder known: empty, as the desktop says.
    assert_eq!(app_info_in(None).data_dir, "");
}
