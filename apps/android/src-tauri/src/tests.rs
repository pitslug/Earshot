//! The phone's store and its read commands (T10.2b1a).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use earshot_core::identity::EntityId;
use earshot_runtime::RuntimeError;
use earshot_views::ViewError;

use super::*;
use crate::phone_damage::PhoneDamage;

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
    assert_eq!(
        meeting_list(&services, &PhoneDamage::default().reports(&services))
            .unwrap()
            .meetings,
        []
    );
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
    assert_eq!(
        meeting_list(&services, &PhoneDamage::default().reports(&services))
            .unwrap()
            .meetings,
        []
    );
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
    assert_eq!(
        meeting_list(&services, &PhoneDamage::default().reports(&services))
            .unwrap()
            .meetings,
        []
    );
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
        std::thread::spawn(move || {
            detail_from(
                &slot,
                &unknown,
                Duration::from_secs(600),
                std::collections::BTreeMap::new(),
            )
        })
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
    let e = detail_from(
        &slot,
        "not an id",
        Duration::ZERO,
        std::collections::BTreeMap::new(),
    )
    .unwrap_err();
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
    let d = detail_from(
        &slot,
        &f.meeting.to_string(),
        Duration::ZERO,
        std::collections::BTreeMap::new(),
    )
    .unwrap();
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

// ---- the Speakers panel (T10.2c) ----

/// A slot over a fresh store holding the testkit's call meeting.
fn speakers_slot(dir: &TempDir, seed: u64) -> (StoreSlot, earshot_views_testkit::Fixture) {
    let slot = StoreSlot::default();
    slot.fill(open_services(&dir.0.join("app-data")));
    let services = slot.services(Duration::ZERO).unwrap();
    let f = earshot_views_testkit::call_meeting(&services, seed);
    (slot, f)
}

/// The name and person the detail shows for `speaker` now.
fn card_of(slot: &StoreSlot, meeting: &str, speaker: EntityId) -> (String, Option<String>) {
    let d = detail_from(
        slot,
        meeting,
        Duration::ZERO,
        std::collections::BTreeMap::new(),
    )
    .unwrap();
    let card = d
        .speakers
        .iter()
        .find(|s| s.id == speaker.to_string())
        .unwrap();
    (
        card.name.clone(),
        card.person.as_ref().map(|p| p.id.clone()),
    )
}

#[test]
fn phone_list_persons_answers_the_saved_people() {
    let dir = TempDir::new("persons");
    let (slot, f) = speakers_slot(&dir, 21);
    let list = persons_from(&slot, Duration::ZERO).unwrap();
    assert!(
        list.persons
            .iter()
            .any(|p| p.id == f.priya_person.to_string() && p.name == "Priya Shah")
    );
    // Before the store opens: busy, as every command.
    let waiting = StoreSlot::default();
    assert_eq!(
        persons_from(&waiting, Duration::ZERO).unwrap_err(),
        opening_error()
    );
}

#[test]
fn phone_link_speaker_names_a_voice_and_refuses_with_the_shared_words() {
    let dir = TempDir::new("link");
    let (slot, f) = speakers_slot(&dir, 22);
    let m = f.meeting.to_string();
    let done = link_from(
        &slot,
        &m,
        &f.unnamed.to_string(),
        &LinkChoice::New {
            name: "Dana Kowal".into(),
        },
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        card_of(&slot, &m, f.unnamed),
        ("Dana Kowal".into(), Some(done.person))
    );
    // An empty name: the shared refusal copy, not retryable.
    let e = link_from(
        &slot,
        &m,
        &f.unnamed.to_string(),
        &LinkChoice::New { name: "  ".into() },
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(
        (e.kind.as_str(), e.message.as_str(), e.retryable),
        ("invalid_name", "Enter a name.", false)
    );
    // A person id that is not one, and a speaker id that is not one.
    let e = link_from(
        &slot,
        &m,
        &f.unnamed.to_string(),
        &LinkChoice::Existing {
            person: "nobody".into(),
        },
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(e.kind, INVALID_ID_KIND);
    let e = link_from(
        &slot,
        &m,
        "nobody",
        &LinkChoice::New { name: "X".into() },
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(e.kind, INVALID_ID_KIND);
    // A speaker that is not in the meeting.
    let e = link_from(
        &slot,
        &m,
        &EntityId::from_bytes([4; 16]).to_string(),
        &LinkChoice::New { name: "X".into() },
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(e.kind, "speaker_not_found");
}

/// A meeting another device recorded (T10.8f), as sync leaves it on the phone: the detail says
/// so (no audio here, recorded elsewhere) and Save says the voice is saved on that device.
#[test]
fn phone_a_meeting_recorded_on_another_device_says_so() {
    let dir = TempDir::new("elsewhere");
    let (slot, f) = speakers_slot(&dir, 26);
    let m = f.meeting.to_string();
    let here = detail_from(&slot, &m, Duration::ZERO, std::collections::BTreeMap::new()).unwrap();
    assert!(!here.audio_kept && !here.recorded_elsewhere);
    earshot_views_testkit::recorded_on_another_device(
        &slot.services(Duration::ZERO).unwrap(),
        f.meeting,
    );
    let d = detail_from(&slot, &m, Duration::ZERO, std::collections::BTreeMap::new()).unwrap();
    assert!(!d.audio_kept);
    assert!(d.recorded_elsewhere);
    let saved = save_from(
        &slot,
        &m,
        &f.unnamed.to_string(),
        &LinkChoice::Existing {
            person: f.priya_person.to_string(),
        },
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        saved.outcome,
        earshot_views::speakers::RememberOutcome::RecordedElsewhere
    );
    assert_eq!(card_of(&slot, &m, f.unnamed).0, "Priya Shah");
}

/// Save names and links the voice; the voice is remembered only from one this phone stored
/// for it (the meeting's final pass), so the unnamed voice of the fixture says no stored voice.
#[test]
fn phone_save_voice_links_and_says_what_remembering_did() {
    let dir = TempDir::new("save");
    let (slot, f) = speakers_slot(&dir, 23);
    let m = f.meeting.to_string();
    let saved = save_from(
        &slot,
        &m,
        &f.unnamed.to_string(),
        &LinkChoice::Existing {
            person: f.priya_person.to_string(),
        },
        Duration::ZERO,
    )
    .unwrap();
    assert_eq!(
        saved.outcome,
        earshot_views::speakers::RememberOutcome::NoStoredVoice
    );
    assert_eq!(card_of(&slot, &m, f.unnamed).0, "Priya Shah");
    // The user's own row is never saved here. With no user person stored (as on a phone before
    // "Your voice" is set up) every name is someone else, so the link itself is refused.
    for name in ["Me", "Anyone"] {
        let e = save_from(
            &slot,
            &m,
            &f.me.to_string(),
            &LinkChoice::New { name: name.into() },
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.retryable),
            (
                "me_is_the_user",
                "Your own row can only be linked to you.",
                false
            ),
            "{name}"
        );
    }
}
#[test]
fn phone_ignore_and_unignore_a_voice() {
    let dir = TempDir::new("ignore");
    let (slot, f) = speakers_slot(&dir, 24);
    let m = f.meeting.to_string();
    let ignored = |slot: &StoreSlot| {
        detail_from(slot, &m, Duration::ZERO, std::collections::BTreeMap::new())
            .unwrap()
            .speakers
            .iter()
            .find(|s| s.id == f.unnamed.to_string())
            .unwrap()
            .ignored
    };
    assert!(!ignored(&slot));
    ignore_from(&slot, &m, &f.unnamed.to_string(), true, Duration::ZERO).unwrap();
    assert!(ignored(&slot));
    ignore_from(&slot, &m, &f.unnamed.to_string(), false, Duration::ZERO).unwrap();
    assert!(!ignored(&slot));
    // Only a voice that needs a name can be ignored.
    let e = ignore_from(&slot, &m, &f.priya.to_string(), true, Duration::ZERO).unwrap_err();
    assert_eq!(e.kind, "not_unnamed");
}

#[test]
fn phone_not_this_person_unlinks_and_refuses_the_users_row() {
    let dir = TempDir::new("not");
    let (slot, f) = speakers_slot(&dir, 25);
    let m = f.meeting.to_string();
    let done = not_this_person_from(&slot, &m, &f.priya.to_string(), Duration::ZERO).unwrap();
    assert_eq!(done.taken_back, 0);
    assert_eq!(card_of(&slot, &m, f.priya).1, None);
    let e = not_this_person_from(&slot, &m, &f.me.to_string(), Duration::ZERO).unwrap_err();
    assert_eq!(e.kind, "user_row");
}

/// Busy and damaged refusals are the phone's own fixed words; other failures never show an
/// error's text.
#[test]
fn phone_speaker_errors_are_fixed_copy() {
    let id = EntityId::from_bytes([3; 16]);
    let busy = speaker_error(
        ViewError::Runtime(RuntimeError::MeetingBusy(id)),
        CHANGE_FAILED_COPY,
    );
    assert_eq!(
        (busy.kind.as_str(), busy.message.as_str(), busy.retryable),
        ("meeting_busy", MEETING_BUSY_COPY, true)
    );
    let damaged = speaker_error(
        ViewError::Runtime(RuntimeError::Edit(
            earshot_runtime::edit::EditError::PersonUnreadable(id),
        )),
        CHANGE_FAILED_COPY,
    );
    assert_eq!(
        (damaged.kind.as_str(), damaged.message.as_str()),
        ("damaged", DAMAGED_COPY)
    );
    let other = speaker_error(
        ViewError::Runtime(RuntimeError::Internal("an invented failure")),
        CHANGE_FAILED_COPY,
    );
    assert_eq!(
        (other.kind.as_str(), other.message.as_str()),
        ("internal", CHANGE_FAILED_COPY)
    );
}

#[test]
fn phone_speaker_sample_is_none_without_audio_and_a_wav_with_it() {
    let dir = TempDir::new("sample");
    let (slot, f) = speakers_slot(&dir, 26);
    let m = f.meeting.to_string();
    assert_eq!(
        sample_from(&slot, &m, &f.priya.to_string(), Duration::ZERO).unwrap(),
        None
    );
    let services = slot.services(Duration::ZERO).unwrap();
    let far = earshot_views_testkit::store_recordings(&services, f.meeting, 27);
    let want = earshot_views::speakers::base64(
        &earshot_views::speakers::sample_wav(16_000, &far[96_000..110_400]).unwrap(),
    );
    assert_eq!(
        sample_from(&slot, &m, &f.priya.to_string(), Duration::ZERO).unwrap(),
        Some(want)
    );
    let e = sample_from(
        &slot,
        &m,
        &EntityId::from_bytes([4; 16]).to_string(),
        Duration::ZERO,
    )
    .unwrap_err();
    assert_eq!(e.kind, "speaker_not_found");
}

/// The sample plays from a `blob:` URL, which the phone's CSP must allow (as the desktop's), and
/// nothing else is opened for media.
#[test]
fn phone_csp_allows_blob_media_for_the_sample_only() {
    let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let csp = conf["app"]["security"]["csp"].as_str().unwrap();
    let media: Vec<&str> = csp
        .split(';')
        .map(str::trim)
        .filter(|d| d.starts_with("media-src"))
        .collect();
    assert_eq!(media, ["media-src blob:"]);
}

/// A command whose thread panics answers fixed copy for what it does: a read says it could
/// not read, a change that it could not save.
#[test]
fn phone_a_panicking_command_thread_is_its_kinds_fixed_copy() {
    let state = PhoneState {
        slot: Arc::new(StoreSlot::default()),
    };
    for (job, copy) in [
        (Job::Read, READ_FAILED_COPY),
        (Job::Change, CHANGE_FAILED_COPY),
    ] {
        let e =
            tauri::async_runtime::block_on(off_main(&state, job, |_| -> Result<(), PhoneError> {
                panic!("an invented failure in a command")
            }))
            .unwrap_err();
        assert_eq!((e.kind.as_str(), e.message.as_str()), ("internal", copy));
    }
}

/// Every command that changes something runs as a change, every read as a read.
#[test]
fn phone_commands_name_whether_they_read_or_change() {
    let code = crate::shipped_scan::shipped(include_str!("lib.rs"));
    let jobs = |name: &str| {
        let start = format!("async fn {name}(");
        assert_eq!(
            crate::shipped_scan::items(&code, &start).len(),
            1,
            "command {name} once"
        );
        jobs_named(&code, &[&start])
    };
    for name in [
        "link_speaker",
        "save_voice",
        "ignore_speaker",
        "unignore_speaker",
        "not_this_person",
        "choose_phone_vault",
        "clear_phone_vault",
        "phone_recovered_seen",
    ] {
        assert!(jobs(name).contains(&"Job::Change"), "{name}");
    }
    for name in [
        "list_persons",
        "speaker_sample",
        "phone_vault",
        "phone_recovered_recordings",
    ] {
        assert!(jobs(name).contains(&"Job::Read"), "{name}");
    }
}

/// The jobs (`Job::Read`, `Job::Change`) named in every item of `code` starting with one of
/// `starts`.
fn jobs_named<'a>(code: &'a str, starts: &[&str]) -> Vec<&'a str> {
    starts
        .iter()
        .flat_map(|s| crate::shipped_scan::items(code, s))
        .flat_map(|body| {
            ["Job::Read", "Job::Change"]
                .into_iter()
                .flat_map(move |job| body.matches(job))
        })
        .collect()
}

/// The command scan, through the shared item matcher on what it reads, sees a job named in a
/// shipped function after each kind of test-only item, once (T10.8k).
#[test]
fn phone_command_scan_finds_shipped_code_after_test_items() {
    for planted in crate::source_scan::after_test_items("off_main(&state, Job::Change, f);") {
        assert_eq!(
            jobs_named(
                &crate::shipped_scan::shipped(&planted),
                &["fn t(", "fn shipped("]
            ),
            ["Job::Change"],
            "{planted}"
        );
    }
}

/// A recording screen whose start claims generation 7, then panics outside any catch (the
/// thread the command runs it on is lost), and that records which generation `start_lost` names.
#[derive(Default)]
struct LostStart(std::sync::atomic::AtomicU64);

impl record_screen::RecordControl for LostStart {
    fn start(
        &self,
        claimed: &std::sync::atomic::AtomicU64,
    ) -> Result<record_screen::PhoneRecordingView, PhoneError> {
        claimed.store(7, std::sync::atomic::Ordering::Release);
        panic!("a start whose thread is lost (test)")
    }
    fn stop(&self) -> record_screen::PhoneRecordingView {
        unreachable!()
    }
    fn view(&self) -> record_screen::PhoneRecordingView {
        unreachable!()
    }
    fn start_lost(&self, generation: u64) {
        self.0
            .store(generation, std::sync::atomic::Ordering::SeqCst);
    }
    fn note_seen(&self, _: u64) {
        unreachable!()
    }
}

#[test]
fn phone_recording_start_whose_thread_is_lost_tells_the_screen_and_fails() {
    let control = Arc::new(LostStart::default());
    let answer = tauri::async_runtime::block_on(start_recording_on(Some(
        Arc::clone(&control) as Arc<dyn record_screen::RecordControl>
    )));
    assert_eq!(
        answer.unwrap_err(),
        record_screen::start_error(recording::StartError::Failed)
    );
    // The lost start's own generation, so a newer start is never touched.
    assert_eq!(control.0.load(std::sync::atomic::Ordering::SeqCst), 7);
    // Without the plugin the commands say so.
    let none = tauri::async_runtime::block_on(start_recording_on(None));
    assert_eq!(none.unwrap_err().kind, "not_on_phone");
}

#[test]
fn phone_recording_without_its_screen_is_the_data_folder_copy_on_the_phone() {
    // On the phone the screen is missing only when the data folder could not be found.
    assert_eq!(record_unavailable(true), data_folder_error(None));
    assert_eq!(record_unavailable(true).message, DATA_FOLDER_COPY);
    assert_eq!(
        record_unavailable(false),
        PhoneError::new("not_on_phone", RECORD_NOT_HERE_COPY, false)
    );
}

#[test]
fn phone_notices_are_the_apks_asset_or_fixed_copy() {
    let mut asked = None;
    let text = notices_from(|name| {
        asked = Some(name.to_owned());
        Some(b"# Third-party notices: invented\n".to_vec())
    })
    .unwrap();
    assert_eq!(text, "# Third-party notices: invented\n");
    assert_eq!(
        asked.as_deref(),
        Some(earshot_device_android::NOTICES_ASSET)
    );
    // Missing or not text: fixed copy, never the bytes or an error's own words.
    let missing = notices_from(|_| None).unwrap_err();
    assert_eq!(missing.kind, "notices_unreadable");
    assert_eq!(missing.message, NOTICES_UNREADABLE_COPY);
    assert!(missing.retryable);
    assert_eq!(
        notices_from(|_| Some(vec![0xff, 0xfe])).unwrap_err(),
        missing
    );
    // Off Android there is no asset to read.
    assert_eq!(
        notices_from(earshot_device_android::app_asset).unwrap_err(),
        missing
    );
}

// ---- start-up recovery and finishing (T10.4m) ----

static RECOVER_ENTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RECOVER_GATE: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// A recovery held at a gate: the store it is given is open and reads.
fn gated_recover(services: &Services) -> earshot_runtime::recover::RecoveryReport {
    assert_eq!(
        meeting_list(services, &PhoneDamage::default().reports(services))
            .unwrap()
            .meetings,
        []
    );
    RECOVER_ENTERED.store(true, std::sync::atomic::Ordering::SeqCst);
    let gate = RECOVER_GATE.lock().unwrap().take().unwrap();
    let _ = gate.recv_timeout(Duration::from_secs(600));
    earshot_runtime::recover::RecoveryReport::default()
}

/// T10.4m: recovery runs on the opened store before any command is handed it, so nothing can
/// start a recording or touch audio first.
#[test]
fn phone_store_open_recovers_before_any_command_gets_the_store() {
    let dir = TempDir::new("recover-first");
    let (release, gate) = std::sync::mpsc::channel::<()>();
    *RECOVER_GATE.lock().unwrap() = Some(gate);
    let slot = Arc::new(StoreSlot::default());
    start_opening_with(
        &slot,
        opener(Ok(dir.0.join("app-data")), gated_recover),
        spawn_named,
    );
    let until = std::time::Instant::now() + Duration::from_secs(600);
    while !RECOVER_ENTERED.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(std::time::Instant::now() < until, "recovery never ran");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        slot.services(Duration::ZERO).unwrap_err(),
        opening_error(),
        "a command waits while recovery runs"
    );
    release.send(()).unwrap();
    let services = slot.services(Duration::from_secs(600)).unwrap();
    assert_eq!(
        meeting_list(&services, &PhoneDamage::default().reports(&services))
            .unwrap()
            .meetings,
        []
    );
}

static PANICKING_RECOVERIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn panicking_recover(_: &Services) -> earshot_runtime::recover::RecoveryReport {
    PANICKING_RECOVERIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    panic!("an invented failure inside recovery")
}

#[test]
fn phone_store_open_whose_recovery_panics_still_opens() {
    let dir = TempDir::new("recover-panics");
    let slot = Arc::new(StoreSlot::default());
    start_opening_with(
        &slot,
        opener(Ok(dir.0.join("app-data")), panicking_recover),
        spawn_named,
    );
    let services = slot.services(Duration::from_secs(600)).unwrap();
    assert_eq!(
        meeting_list(&services, &PhoneDamage::default().reports(&services))
            .unwrap()
            .meetings,
        []
    );
    assert_eq!(
        PANICKING_RECOVERIES.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

static UNOPENED_RECOVERIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn counting_recover(_: &Services) -> earshot_runtime::recover::RecoveryReport {
    UNOPENED_RECOVERIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    earshot_runtime::recover::RecoveryReport::default()
}

#[test]
fn phone_store_that_cannot_open_runs_no_recovery() {
    let slot = Arc::new(StoreSlot::default());
    start_opening_with(
        &slot,
        opener(Err(data_folder_error(None)), counting_recover),
        spawn_named,
    );
    assert_eq!(
        slot.services(Duration::from_secs(600)).unwrap_err(),
        data_folder_error(None)
    );
    assert_eq!(
        UNOPENED_RECOVERIES.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[test]
fn phone_store_open_recovers_with_the_runtimes_recovery() {
    let runtime: Recover = earshot_runtime::recover::recover_interrupted;
    assert!(std::ptr::fn_addr_eq(RECOVER, runtime));
    // And it runs on a fresh store.
    let dir = TempDir::new("recover-real");
    let slot = Arc::new(StoreSlot::default());
    start_opening(&slot, Ok(dir.0.join("app-data")));
    assert!(slot.services(Duration::from_secs(600)).is_ok());
}

/// A finisher whose cleanup ends at once.
struct DoneAtOnce;

impl finish_meeting::Finisher for DoneAtOnce {
    fn prepare_finish(&self, _: EntityId) -> Result<finish_meeting::Prepared, PhoneError> {
        Ok(finish_meeting::Prepared {
            cleanup: Box::new(|| record_screen::CleanupEnd::Done),
            note: None,
        })
    }
}

#[test]
fn phone_finish_commands_answer_on_the_phone_only_and_read_the_id() {
    let not_here = PhoneError::new("not_on_phone", finish_meeting::FINISH_NOT_HERE_COPY, false);
    let id = EntityId::from_bytes([5; 16]);
    assert_eq!(finish_from(None, &id.to_string()), Err(not_here.clone()));
    assert_eq!(finish_view_from(None, &id.to_string()), Err(not_here));
    let jobs = Arc::new(finish_meeting::FinishJobs::new(
        Arc::new(finish_meeting::Cleaning::default()),
        spawn_named,
    ));
    let finisher: Arc<dyn finish_meeting::Finisher> = Arc::new(DoneAtOnce);
    let bad = finish_from(
        Some((Arc::clone(&jobs), Arc::clone(&finisher))),
        "not an id",
    );
    assert_eq!(bad.unwrap_err().kind, INVALID_ID_KIND);
    assert_eq!(
        finish_view_from(Some(&jobs), "not an id").unwrap_err().kind,
        INVALID_ID_KIND
    );
    finish_from(Some((Arc::clone(&jobs), finisher)), &id.to_string()).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(600);
    while finish_view_from(Some(&jobs), &id.to_string())
        .unwrap()
        .finishing
    {
        assert!(std::time::Instant::now() < until, "the finish never ended");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        finish_view_from(Some(&jobs), &id.to_string()).unwrap(),
        finish_meeting::PhoneFinishView {
            finishing: false,
            problem: None,
            note: None
        }
    );
}

// ---- the recovery notice (T10.4n) ----

/// A slot whose store holds the testkit's call meeting as a process killed while recording
/// left it (no duration, each track's `.part` unfinished), opened through the production
/// opener, so start-up recovery has run on it before any command gets the store.
fn recovered_slot(dir: &TempDir, seed: u64) -> (Arc<StoreSlot>, EntityId) {
    use earshot_core::model::MeetingRepo;
    let root = dir.0.join("app-data");
    let meeting = {
        let services = open_services(&root).unwrap();
        let f = earshot_views_testkit::call_meeting(&services, seed);
        let mut db = services.store();
        let mut m = db.meeting(f.meeting).unwrap().unwrap();
        m.duration_ms = None;
        let (store, _) = db.parts();
        store.put_meeting(m).unwrap();
        for track in store.tracks(f.meeting).unwrap() {
            let mut w = services
                .data
                .track_writer(f.meeting, track.kind, 16_000)
                .unwrap();
            w.write(&vec![0.05; 16_000 * 2]).unwrap();
            drop(w); // killed: never finished
        }
        f.meeting
    };
    let slot = Arc::new(StoreSlot::default());
    start_opening(&slot, Ok(root));
    (slot, meeting)
}

/// T10.4n: the phone hands the UI each recording start-up recovery saved, and keeps handing it
/// until the UI says its screen drew it; then never again.
#[test]
fn phone_recovered_recordings_are_shown_until_the_screen_drew_them() {
    let dir = TempDir::new("recovered");
    let (slot, meeting) = recovered_slot(&dir, 41);
    let wait = Duration::from_secs(600);
    let notices = recovered_from(&slot, wait).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].meeting, meeting.to_string());
    // The shorter track's whole frames: about the 2 s written.
    assert!(
        (1_000..=2_000).contains(&notices[0].saved_ms),
        "{}",
        notices[0].saved_ms
    );
    // Asking again (a reload, a screen that never drew it) loses nothing.
    assert_eq!(recovered_from(&slot, wait).unwrap(), notices);
    // Drawn: gone, also after the next start.
    recovered_seen_from(&slot, &meeting.to_string(), wait).unwrap();
    assert_eq!(recovered_from(&slot, wait).unwrap(), []);
    drop(slot);
    let again = Arc::new(StoreSlot::default());
    start_opening(&again, Ok(dir.0.join("app-data")));
    assert_eq!(recovered_from(&again, wait).unwrap(), []);
    // The meeting itself is there, with its saved audio.
    let detail = detail_from(
        &again,
        &meeting.to_string(),
        wait,
        std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert!(detail.audio_kept);
}

#[test]
fn phone_recovered_seen_reads_the_id_and_the_shape_is_the_desktops() {
    let dir = TempDir::new("recovered-id");
    let slot = StoreSlot::default();
    slot.fill(open_services(&dir.0.join("app-data")));
    assert_eq!(recovered_from(&slot, Duration::ZERO).unwrap(), []);
    assert_eq!(
        recovered_seen_from(&slot, "not an id", Duration::ZERO)
            .unwrap_err()
            .kind,
        INVALID_ID_KIND
    );
    // A meeting with no notice is nothing.
    let id = EntityId::from_bytes([3; 16]);
    recovered_seen_from(&slot, &id.to_string(), Duration::ZERO).unwrap();
    // The desktop's `RecoveredRecording` fields, so the shared UI reads both the same.
    let json = serde_json::to_value(RecoveredRecording {
        meeting: id.to_string(),
        saved_ms: 61_000,
    })
    .unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "meeting": id.to_string(), "saved_ms": 61_000 })
    );
}

/// Both commands wait for the store, so they answer after start-up recovery, never before.
#[test]
fn phone_recovered_commands_before_the_store_has_opened_say_so() {
    let slot = StoreSlot::default();
    assert_eq!(recovered_from(&slot, Duration::ZERO), Err(opening_error()));
    assert_eq!(
        recovered_seen_from(
            &slot,
            &EntityId::from_bytes([3; 16]).to_string(),
            Duration::ZERO
        ),
        Err(opening_error())
    );
}
