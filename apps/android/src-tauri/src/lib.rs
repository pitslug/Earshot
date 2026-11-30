//! Earshot on Android (M10): the Tauri 2 mobile shell. Since T10.2b1a it opens the app's store
//! in its own files folder, on a thread of its own, and answers the meeting list and the meeting
//! detail with the desktop's shared builders (`earshot-views`), under the desktop's command
//! names and result types, so the shared TypeScript bindings work unchanged on the phone. Since
//! T10.2c it also answers the Speakers panel: play a voice, name or link it, save it, Not <name>,
//! ignore and stop ignoring, through the same shared views of the runtime's edits. Since
//! T10.5bc it keeps the Obsidian vault folder chosen with Android's folder picker, and since
//! T10.5c it exports a meeting there, or to the share sheet when no folder is chosen. Since
//! T10.6d it reads the APK's third-party notices for Settings. Since T10.4 Record starts a real
//! in-person meeting (`phone_meeting`), kept in the phone's store and listed with its meetings.
//! Since T10.4m the store's opening recovers the recordings the app stopped during, before any
//! command can use it, and a meeting whose cleanup did not complete can be finished from its page
//! (`finish_meeting`). Since T10.8d the phone joins a computer's sync vault with a pairing code,
//! lists the vault's devices, switches voiceprint and Dictionary sync and removes itself
//! (`phone_sync`); since T10.8e sync runs while the app's screen is in front.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use earshot_core::identity::EntityId;
use earshot_runtime::{RuntimeError, Services, SystemClock};
use earshot_store::{DataDir, StoreError};
use earshot_views::detail::MeetingDetail;
use earshot_views::speakers::{
    LinkChoice, LinkResult, NotThisPersonResult, PersonListView, SavedVoiceResult,
};
use earshot_views::{DamageReport, MeetingListView, ViewError};
use serde::Serialize;
use tauri::{Manager, State};

// The phone's thermal and power readings (T10.4e), read by a meeting's plan and cleanup (T10.4).
// The crate is named here so it is linked on every target: `DeviceReadings.nativeInit` must be in
// this library, or `MainActivity` would find no native method (it logs and goes on without
// readings). Its asset read (`app_asset`, T10.6d) gives Settings the third-party notices.
extern crate earshot_device_android;

/// The phone's real model files (T10.4g): the one network path of the phone.
#[cfg(target_os = "android")]
pub mod android_models;

/// The panic hook, installed first in `run()`: a panic prints its place, never its message.
pub mod crash;

/// The background sync run's JNI entry, `BackgroundSync.nativePass` (T10.8va; its worker is
/// T10.8vb's).
#[cfg(target_os = "android")]
pub mod background_jni;
/// Whether the background sync work is enqueued: every schedule and cancel decision (T10.8vb).
pub mod background_work;
/// Finishing a meeting whose cleanup did not complete (T10.4m).
pub mod finish_meeting;
/// The phone's models page: the folder, downloads, progress and removal (T10.4g).
pub mod models;
/// The web view stays on the app's own pages (T10.4g).
pub mod navigation;
/// Damaged items: the scans, the banner, Details and Repair from sync (T10.8e2b).
pub mod phone_damage;
/// Exporting one meeting to the vault folder or the share sheet (T10.5c).
pub mod phone_export;
/// The phone's in-person meetings over the runtime's driver (T10.4).
#[cfg(target_os = "android")]
pub mod phone_meeting;
/// The process's one store, sync host and cleanup claims, made by the screen's setup or a
/// background sync run, whichever comes first (T10.8va).
pub mod phone_shared;
/// The phone's summaries through the one online service (T10.10a).
pub mod phone_summaries;
// The phone's Summaries section and its commands' bodies (T10.9b).
pub mod phone_summary_page;
/// Pairing and the Sync screen (T10.8d), and sync while the screen is in front (T10.8e): the
/// phone's second network user, the paired relay.
pub mod phone_sync;
/// The recording screen: Record starts an in-person meeting, the mic level and voice activity,
/// Stop (T10.4h, T10.4).
pub mod record_screen;
/// The microphone foreground service's plugin (T10.3).
#[cfg(target_os = "android")]
pub mod recorder;
/// Starting and stopping recordings through that plugin (T10.3).
pub mod recording;
/// The Obsidian vault folder: choose, read and clear it (T10.5bc).
pub mod vault_folder;
/// The vault folder's plugin (T10.5bc).
#[cfg(target_os = "android")]
pub mod vault_plugin;
/// The phone's secrets in Android Keystore (T10.8c): the sync vault key, the device token and
/// the API key. Named here so the crate, and with it the JNI native init
/// `KeystoreSecrets.nativeInit` that `MainActivity` calls, is linked into this library; pairing
/// (T10.8d) and the API key (T10.10) use it.
pub use earshot_keystore_android as keystore;
/// The Obsidian vault over the Storage Access Framework (T10.5b). Named here so the crate, and
/// with it the JNI native init `SafDocuments.nativeInit`, is linked into this library before
/// the vault plugin (T10.5bc) uses it.
pub use earshot_vault_android as vault;

/// An IPC failure as the phone's UI sees it: the shape of the desktop's `IpcError` (`kind`,
/// `message`, `retryable`), so the shared UI reads it the same way. Its messages are coarse
/// fixed copy chosen here; whether the phone shares the desktop's copy for each runtime error
/// is decided later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneError {
    /// A stable machine-readable kind (`snake_case`), as the desktop's kinds.
    pub kind: String,
    /// What the user is told: fixed copy, never an error's own text.
    pub message: String,
    /// Whether retrying the same operation can succeed without user action.
    pub retryable: bool,
}

impl PhoneError {
    fn new(kind: &str, message: &str, retryable: bool) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            retryable,
        }
    }
}

/// The error kinds and the copy the phone shares with the desktop (T10.2b1a).
pub use earshot_views::{
    DATA_FOLDER_KIND, INVALID_ID_COPY, INVALID_ID_KIND, NEWER_DATA_COPY, NEWER_DATA_KIND,
};

/// What the phone says when its data could not be opened.
pub const DATA_FOLDER_COPY: &str = "Earshot could not open its data on this phone. Check that \
     the phone has free space, then open Earshot again.";

/// What the phone says when a read failed for any other reason.
pub const READ_FAILED_COPY: &str = "Earshot could not read its meetings. Try again.";

fn data_folder_error(e: Option<&RuntimeError>) -> PhoneError {
    if let Some(RuntimeError::Store(StoreError::SchemaTooNew { .. })) = e {
        return PhoneError::new(NEWER_DATA_KIND, NEWER_DATA_COPY, false);
    }
    PhoneError::new(DATA_FOLDER_KIND, DATA_FOLDER_COPY, false)
}

impl From<ViewError> for PhoneError {
    fn from(e: ViewError) -> Self {
        match e {
            ViewError::NotFound => Self::new(
                earshot_views::MEETING_NOT_FOUND_KIND,
                earshot_views::MEETING_NOT_FOUND_COPY,
                false,
            ),
            ViewError::InvalidId => Self::new(INVALID_ID_KIND, INVALID_ID_COPY, false),
            ViewError::Runtime(e @ RuntimeError::Store(StoreError::SchemaTooNew { .. })) => {
                data_folder_error(Some(&e))
            }
            ViewError::Runtime(e) => Self::new("internal", READ_FAILED_COPY, e.is_retryable()),
        }
    }
}

/// What the phone says when a speaker change could not be saved for any reason it has no
/// words of its own for.
pub const CHANGE_FAILED_COPY: &str = "Earshot could not save this change. Try again.";

/// What the phone says while the meeting is busy (a change waits for its work to end).
pub const MEETING_BUSY_COPY: &str =
    "Earshot is still working on this meeting. Try again in a moment.";

/// The refusal a damaged row causes, in the phone's words (the desktop's offers Repair).
pub const DAMAGED_COPY: &str = "This can't be done because some items on this phone are damaged.";

/// A speaker command's failure (T10.2c): an edit refusal in the words both apps share
/// ([`earshot_views::speakers::edit_refusal`]), a busy meeting, else fixed phone copy; never an
/// error's own text. `fallback`: the copy for any other failure.
fn speaker_error(e: ViewError, fallback: &'static str) -> PhoneError {
    use earshot_views::speakers::{EditRefusal, edit_refusal};
    match e {
        ViewError::Runtime(RuntimeError::Edit(edit)) => match edit_refusal(&edit) {
            EditRefusal::Copy { kind, message } => PhoneError::new(kind, message, false),
            EditRefusal::Damaged => PhoneError::new("damaged", DAMAGED_COPY, false),
            EditRefusal::Internal => PhoneError::new("internal", fallback, false),
        },
        ViewError::Runtime(RuntimeError::MeetingBusy(_)) => {
            PhoneError::new("meeting_busy", MEETING_BUSY_COPY, true)
        }
        ViewError::Runtime(e @ RuntimeError::Store(StoreError::SchemaTooNew { .. })) => {
            data_folder_error(Some(&e))
        }
        ViewError::Runtime(e) => PhoneError::new("internal", fallback, e.is_retryable()),
        other => other.into(),
    }
}

/// Opens (creating) the store in `root`, the app's own files folder (never
/// `%LOCALAPPDATA%`, which Android does not set).
///
/// # Errors
/// [`DATA_FOLDER_KIND`], or [`NEWER_DATA_KIND`] for a database saved by a newer Earshot.
pub fn open_services(root: &Path) -> Result<Services, PhoneError> {
    let data = DataDir::new(root.to_path_buf());
    data.create().map_err(|_| data_folder_error(None))?;
    let store = data
        .open_store()
        .map_err(|e| data_folder_error(Some(&RuntimeError::from(e))))?;
    Services::new(store, data, Arc::new(SystemClock)).map_err(|e| data_folder_error(Some(&e)))
}

/// The meeting list ([`earshot_views::meeting_list`]), the damaged rows it read past reported
/// to `damage` (the phone's scans, T10.8e2b).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn meeting_list(
    services: &Services,
    damage: &dyn DamageReport,
) -> Result<MeetingListView, PhoneError> {
    Ok(earshot_views::meeting_list(services, damage)?)
}

/// How long a command waits for the store to finish opening before it says so (a judgement: a
/// large synced store's migration at the first start of a new version).
pub const OPEN_WAIT: Duration = Duration::from_secs(60);

/// What the phone says to a command that came while the store was still opening.
pub const OPENING_COPY: &str = "Earshot is still opening its data. Try again in a moment.";

/// The error of a command that waited [`OPEN_WAIT`] for the store: kind `busy`, retryable.
fn opening_error() -> PhoneError {
    PhoneError::new("busy", OPENING_COPY, true)
}

/// The store, opened on its own thread at start ([`start_opening`]): never on the main thread,
/// where a long migration would freeze the window. Commands wait for it ([`StoreSlot::services`]),
/// so one that comes before the open has finished still answers from the store.
#[derive(Default)]
struct StoreSlot {
    state: Mutex<SlotState>,
    changed: Condvar,
    /// The damage scans of this store (T10.8e2b), made from it when first needed.
    damage: phone_damage::PhoneDamage,
}

#[derive(Default)]
struct SlotState {
    /// The opened services, or why they could not be opened; `None` while opening.
    opened: Option<Result<Services, PhoneError>>,
    /// Commands waiting for the open now (the tests' witness).
    waiting: usize,
    /// How many times the slot was filled or emptied for a new open (T10.8va: a thread that
    /// found the open failed waits for it to change).
    changes: u64,
    /// The threads that waited on a failed open (the tests' witness, by thread name).
    #[cfg(test)]
    waited_on_failure: std::collections::BTreeSet<String>,
}

impl StoreSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts in the result of the open, once (a later fill changes nothing), and wakes every
    /// waiting command.
    fn fill(&self, opened: Result<Services, PhoneError>) {
        let mut state = self.lock();
        if state.opened.is_none() {
            state.opened = Some(opened);
            state.changes += 1;
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Empties the slot when its open failed, so a new open can fill it (T10.8va: a failed open
    /// is started again by the next entry); whether it did. An open on its way or one that worked
    /// is left alone.
    fn take_failed(&self) -> bool {
        let mut state = self.lock();
        if matches!(state.opened, Some(Err(_))) {
            state.opened = None;
            state.changes += 1;
            drop(state);
            self.changed.notify_all();
            true
        } else {
            false
        }
    }

    /// The store as a thread that waits for it finds it, waiting at most `wait`: open, still
    /// opening, or failed. A failed open is waited on too (T10.8va): until it changes (another
    /// entry starts it again) or `wait` passes, so a thread that looks again never spins.
    fn ready_within(&self, wait: Duration) -> phone_sync::StoreReady {
        match self.services(wait) {
            Ok(services) => return phone_sync::StoreReady::Open(services),
            Err(e) if e.kind == opening_error().kind => {
                return phone_sync::StoreReady::StillOpening;
            }
            Err(_) => {}
        }
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        let seen = state.changes;
        #[cfg(test)]
        if let Some(name) = std::thread::current().name() {
            state.waited_on_failure.insert(name.to_owned());
            self.changed.notify_all();
        }
        while state.changes == seen && matches!(state.opened, Some(Err(_))) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        match &state.opened {
            Some(Ok(services)) => phone_sync::StoreReady::Open(services.clone()),
            Some(Err(_)) => phone_sync::StoreReady::Failed,
            None => phone_sync::StoreReady::StillOpening,
        }
    }

    /// Waits at most `limit` until every thread named in `names` has waited on a failed open;
    /// whether they did (tests).
    #[cfg(test)]
    fn wait_for_failure_waiters(&self, names: &[&str], limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut state = self.lock();
        while !names.iter().all(|n| state.waited_on_failure.contains(*n)) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// The services once the open has finished, waiting at most `wait` for it.
    ///
    /// # Errors
    /// Why the store could not be opened, or kind `busy` ([`OPENING_COPY`]) after `wait`.
    fn services(&self, wait: Duration) -> Result<Services, PhoneError> {
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        state.waiting += 1;
        self.changed.notify_all();
        let answer = loop {
            if let Some(opened) = &state.opened {
                break opened.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(opening_error());
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        state.waiting -= 1;
        answer
    }

    /// Waits at most `limit` until `n` commands wait for the open; whether they did (tests).
    #[cfg(test)]
    fn wait_for_waiters(&self, n: usize, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut state = self.lock();
        while state.waiting < n {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// What opens the store (a seam: tests block or panic in it).
type Opener = Box<dyn FnOnce() -> Result<Services, PhoneError> + Send>;

/// How the open's thread is started (a seam: tests make it fail), as the desktop's
/// `slot_job::Spawn`.
type Spawn = fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The production [`Spawn`]: a thread named `name`.
fn spawn_named(name: &'static str, body: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .map(drop)
}

/// Start-up recovery of the recordings the app stopped during (a seam: tests watch its order).
type Recover = fn(&Services) -> earshot_runtime::recover::RecoveryReport;

/// The production [`Recover`]: the runtime's, as the desktop runs it at its start (T9.18).
const RECOVER: Recover = earshot_runtime::recover::recover_interrupted;

/// Opens the store in `root` on a thread of its own, recovers, and puts the result in `slot`
/// (tests; the app opens through `phone_shared::production`).
#[cfg(test)]
fn start_opening(slot: &Arc<StoreSlot>, root: Result<PathBuf, PhoneError>) {
    start_opening_with(slot, opener(root, RECOVER), spawn_named);
}

/// Opens the store in `root`, then runs `recover` on it before handing it out (T10.4m): every
/// command waits for the open, so no recording starts and nothing else reads or deletes audio
/// before a recording the app stopped during has its audio adopted. A panic in `recover` leaves
/// the store usable (its rows and files stay for the next start). What it saved is shown once
/// by the meeting list ([`recovered_from`], T10.4n). Recovery's time counts against each
/// command's [`OPEN_WAIT`], as the open's own does.
fn opener(root: Result<PathBuf, PhoneError>, recover: Recover) -> Opener {
    Box::new(move || {
        let services = root.and_then(|root| open_services(&root))?;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recover(&services)));
        Ok(services)
    })
}

/// Runs `open` on a thread started by `spawn` and puts its result in `slot`, always exactly
/// once: a panicking open, or a thread that cannot start, is the data folder error, so no
/// command waits for an open that will never finish.
fn start_opening_with(slot: &Arc<StoreSlot>, open: Opener, spawn: Spawn) {
    let worker = Arc::clone(slot);
    let body = Box::new(move || {
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(open))
            .unwrap_or_else(|_| Err(data_folder_error(None)));
        worker.fill(opened);
    });
    if spawn("earshot-store-open", body).is_err() {
        slot.fill(Err(data_folder_error(None)));
    }
}

/// The meeting list once the store has opened, waiting at most `wait` for it.
fn list_from(slot: &StoreSlot, wait: Duration) -> Result<MeetingListView, PhoneError> {
    let services = slot.services(wait)?;
    meeting_list(&services, &slot.damage.reports(&services))
}

// ---- the recovery notice (T10.4n) ----

/// A recording the phone was closed during whose audio start-up recovery saved: the desktop's
/// `RecoveredRecording` (its fields and their meaning), so the shared UI reads both alike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveredRecording {
    /// The meeting's id.
    pub meeting: String,
    /// How much was saved, in ms (well below 2^53).
    pub saved_ms: u64,
}

/// The recordings start-up recovery saved whose notice the screen has not drawn yet
/// ([`earshot_runtime::recover::pending_notices`]), once the store has opened (so after
/// recovery), waiting at most `wait` for it. Reading never deletes a notice it returns (only a
/// record with nothing to show): unlike the desktop, which takes each notice as the window asks,
/// the phone keeps it until [`recovered_seen_from`], so a notice whose screen never drew it (the
/// app closed or the page reloaded first) is not lost.
fn recovered_from(slot: &StoreSlot, wait: Duration) -> Result<Vec<RecoveredRecording>, PhoneError> {
    let services = slot.services(wait)?;
    let notices = earshot_runtime::recover::pending_notices(&services)
        .map_err(|e| PhoneError::from(ViewError::Runtime(e)))?;
    Ok(notices
        .into_iter()
        .map(|n| RecoveredRecording {
            meeting: n.meeting.to_string(),
            saved_ms: n.saved_ms,
        })
        .collect())
}

/// The meeting list has drawn `meeting`'s recovery notice: it is never shown again
/// ([`earshot_runtime::recover::notice_shown`]).
fn recovered_seen_from(slot: &StoreSlot, meeting: &str, wait: Duration) -> Result<(), PhoneError> {
    let meeting = parse_id(meeting)?;
    let services = slot.services(wait)?;
    earshot_runtime::recover::notice_shown(&services, meeting)
        .map_err(|e| speaker_error(ViewError::Runtime(e), CHANGE_FAILED_COPY))
}

/// The meeting detail of `meeting` ([`earshot_views::detail::meeting_detail`]), its waiting
/// banner naming a computer from `names`, what the phone has heard its other devices call
/// themselves (T10.9a, [`phone_sync::PhoneSync::names`]; an unheard one is "your other
/// computer").
///
/// # Errors
/// [`earshot_views::MEETING_NOT_FOUND_KIND`] for an unknown or deleted meeting; fixed copy of a
/// store failure.
pub fn meeting_detail(
    services: &Services,
    meeting: EntityId,
    names: BTreeMap<earshot_core::identity::DeviceId, earshot_views::summary_order::Named>,
    damage: &dyn DamageReport,
) -> Result<MeetingDetail, PhoneError> {
    // The run note in the phone's words (T10.9b: Claude Code and Codex "not on this phone").
    Ok(earshot_views::detail::meeting_detail_on(
        services,
        meeting,
        names,
        earshot_views::summary_order::Here::Phone,
        damage,
    )?)
}

/// An id from the UI.
fn parse_id(id: &str) -> Result<EntityId, PhoneError> {
    id.parse()
        .map_err(|_| PhoneError::new(INVALID_ID_KIND, INVALID_ID_COPY, false))
}

/// The meeting detail of `meeting` once the store has opened, waiting at most `wait` for it.
fn detail_from(
    slot: &StoreSlot,
    meeting: &str,
    wait: Duration,
    names: BTreeMap<earshot_core::identity::DeviceId, earshot_views::summary_order::Named>,
) -> Result<MeetingDetail, PhoneError> {
    let meeting = parse_id(meeting)?;
    let services = slot.services(wait)?;
    meeting_detail(&services, meeting, names, &slot.damage.reports(&services))
}

// ---- the Speakers panel (T10.2c) ----
//
// The desktop's commands under its names and types, each the shared view of the runtime's own
// edit (`earshot_views::speakers`, `earshot_runtime::edit`); only the error words are the
// phone's.

/// A speaker command on `slot`'s store once it has opened (waiting at most `wait`).
fn with_store<T>(
    slot: &StoreSlot,
    wait: Duration,
    f: impl FnOnce(&Services) -> Result<T, PhoneError>,
) -> Result<T, PhoneError> {
    f(&slot.services(wait)?)
}

/// Every live person, for the name fields (the desktop's `list_persons`).
fn persons_from(slot: &StoreSlot, wait: Duration) -> Result<PersonListView, PhoneError> {
    with_store(slot, wait, |s| {
        Ok(earshot_views::speakers::persons(
            s,
            &slot.damage.reports(s),
        )?)
    })
}

/// Links a voice to a person (the desktop's `link_speaker`).
fn link_from(
    slot: &StoreSlot,
    meeting: &str,
    speaker: &str,
    choice: &LinkChoice,
    wait: Duration,
) -> Result<LinkResult, PhoneError> {
    let (meeting, speaker) = (parse_id(meeting)?, parse_id(speaker)?);
    with_store(slot, wait, |s| {
        earshot_views::speakers::link(s, meeting, speaker, choice)
            .map_err(|e| speaker_error(e, CHANGE_FAILED_COPY))
    })
}

/// "Save" on a voice (the desktop's `save_voice`): names it, links it and remembers the voice
/// this phone stored for it, if any.
fn save_from(
    slot: &StoreSlot,
    meeting: &str,
    speaker: &str,
    choice: &LinkChoice,
    wait: Duration,
) -> Result<SavedVoiceResult, PhoneError> {
    let (meeting, speaker) = (parse_id(meeting)?, parse_id(speaker)?);
    with_store(slot, wait, |s| {
        earshot_views::speakers::save_voice(s, meeting, speaker, choice)
            .map_err(|e| speaker_error(e, CHANGE_FAILED_COPY))
    })
}

/// "Ignore" or "Stop ignoring" on a voice (the desktop's `ignore_speaker`, `unignore_speaker`).
fn ignore_from(
    slot: &StoreSlot,
    meeting: &str,
    speaker: &str,
    ignore: bool,
    wait: Duration,
) -> Result<(), PhoneError> {
    let (meeting, speaker) = (parse_id(meeting)?, parse_id(speaker)?);
    with_store(slot, wait, |s| {
        let done = if ignore {
            earshot_runtime::edit::ignore_speaker(s, meeting, speaker)
        } else {
            earshot_runtime::edit::unignore_speaker(s, meeting, speaker)
        };
        done.map(drop)
            .map_err(|e| speaker_error(e.into(), CHANGE_FAILED_COPY))
    })
}

/// "Not <name>" on a named voice (the desktop's `not_this_person`).
fn not_this_person_from(
    slot: &StoreSlot,
    meeting: &str,
    speaker: &str,
    wait: Duration,
) -> Result<NotThisPersonResult, PhoneError> {
    let (meeting, speaker) = (parse_id(meeting)?, parse_id(speaker)?);
    with_store(slot, wait, |s| {
        earshot_views::speakers::not_this_person(s, meeting, speaker)
            .map_err(|e| speaker_error(e, CHANGE_FAILED_COPY))
    })
}

/// A voice's play sample from the meeting's own recording on this phone, a base64 WAV file;
/// `None` when the audio is not on this phone (the desktop's `speaker_sample`).
fn sample_from(
    slot: &StoreSlot,
    meeting: &str,
    speaker: &str,
    wait: Duration,
) -> Result<Option<String>, PhoneError> {
    let (meeting, speaker) = (parse_id(meeting)?, parse_id(speaker)?);
    with_store(slot, wait, |s| {
        earshot_views::speakers::speaker_sample(s, meeting, speaker)
            .map_err(|e| speaker_error(e, READ_FAILED_COPY))
    })
}

/// The store being opened, or opened, at start.
struct PhoneState {
    slot: Arc<StoreSlot>,
}

/// What a speaker command does, for the words of a failure no error describes (a panic in its
/// thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// Reads ([`READ_FAILED_COPY`]).
    Read,
    /// Changes something ([`CHANGE_FAILED_COPY`]).
    Change,
    /// Exports a meeting ([`phone_export::EXPORT_FAILED_COPY`]).
    Export,
}

impl Job {
    fn failed(self) -> PhoneError {
        let copy = match self {
            Self::Read => READ_FAILED_COPY,
            Self::Change => CHANGE_FAILED_COPY,
            Self::Export => phone_export::EXPORT_FAILED_COPY,
        };
        PhoneError::new("internal", copy, false)
    }
}

/// Runs `job` with the store's slot off the main thread; a thread that panicked or was cancelled
/// is `kind`'s fixed failure.
async fn off_main<T: Send + 'static>(
    state: &PhoneState,
    kind: Job,
    job: impl FnOnce(&StoreSlot) -> Result<T, PhoneError> + Send + 'static,
) -> Result<T, PhoneError> {
    let slot = Arc::clone(&state.slot);
    tauri::async_runtime::spawn_blocking(move || job(&slot))
        .await
        .map_err(|_| kind.failed())?
}

/// Every live person, by name (the desktop's `list_persons`).
#[tauri::command]
async fn list_persons(state: State<'_, PhoneState>) -> Result<PersonListView, PhoneError> {
    off_main(&state, Job::Read, |slot| persons_from(slot, OPEN_WAIT)).await
}

/// Links a speaker to an existing or a new person (the desktop's `link_speaker`).
#[tauri::command]
async fn link_speaker(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
    choice: LinkChoice,
) -> Result<LinkResult, PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        link_from(slot, &meeting, &speaker, &choice, OPEN_WAIT)
    })
    .await
}

/// "Save" on a voice that needs a name (the desktop's `save_voice`).
#[tauri::command]
async fn save_voice(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
    choice: LinkChoice,
) -> Result<SavedVoiceResult, PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        save_from(slot, &meeting, &speaker, &choice, OPEN_WAIT)
    })
    .await
}

/// "Ignore" on a voice that needs a name (the desktop's `ignore_speaker`).
#[tauri::command]
async fn ignore_speaker(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
) -> Result<(), PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        ignore_from(slot, &meeting, &speaker, true, OPEN_WAIT)
    })
    .await
}

/// Undoes "Ignore" (the desktop's `unignore_speaker`).
#[tauri::command]
async fn unignore_speaker(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
) -> Result<(), PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        ignore_from(slot, &meeting, &speaker, false, OPEN_WAIT)
    })
    .await
}

/// "Not <name>" on a named voice (the desktop's `not_this_person`).
#[tauri::command]
async fn not_this_person(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
) -> Result<NotThisPersonResult, PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        not_this_person_from(slot, &meeting, &speaker, OPEN_WAIT)
    })
    .await
}

/// A speaker's play-sample audio (the desktop's `speaker_sample`).
#[tauri::command]
async fn speaker_sample(
    state: State<'_, PhoneState>,
    meeting: String,
    speaker: String,
) -> Result<Option<String>, PhoneError> {
    off_main(&state, Job::Read, move |slot| {
        sample_from(slot, &meeting, &speaker, OPEN_WAIT)
    })
    .await
}

/// The live meetings, newest first (the desktop's `list_meetings`). Runs off the main thread;
/// waits for the store when it is still opening.
#[tauri::command]
async fn list_meetings(state: State<'_, PhoneState>) -> Result<MeetingListView, PhoneError> {
    let slot = Arc::clone(&state.slot);
    tauri::async_runtime::spawn_blocking(move || list_from(&slot, OPEN_WAIT))
        .await
        .map_err(|_| PhoneError::new("internal", READ_FAILED_COPY, false))?
}

/// The recordings start-up recovery saved whose notice the meeting list has not drawn yet
/// (T10.4n); each stays until [`phone_recovered_seen`].
#[tauri::command]
async fn phone_recovered_recordings(
    state: State<'_, PhoneState>,
) -> Result<Vec<RecoveredRecording>, PhoneError> {
    off_main(&state, Job::Read, |slot| recovered_from(slot, OPEN_WAIT)).await
}

/// The meeting list has drawn `meeting`'s recovery notice (T10.4n): only then does it count as
/// shown, and it is never shown again.
#[tauri::command]
async fn phone_recovered_seen(
    state: State<'_, PhoneState>,
    meeting: String,
) -> Result<(), PhoneError> {
    off_main(&state, Job::Change, move |slot| {
        recovered_seen_from(slot, &meeting, OPEN_WAIT)
    })
    .await
}

/// Everything the meeting detail screen shows of `meeting` (the desktop's `get_meeting`). Runs
/// off the main thread; waits for the store when it is still opening. A waiting banner names the
/// computer from the names the phone has heard (T10.9a): no request is made for them.
#[tauri::command]
async fn get_meeting(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    meeting: String,
) -> Result<MeetingDetail, PhoneError> {
    let slot = Arc::clone(&state.slot);
    let names = app
        .try_state::<Arc<phone_sync::PhoneSync>>()
        .map(|s| s.names())
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || detail_from(&slot, &meeting, OPEN_WAIT, names))
        .await
        .map_err(|_| PhoneError::new("internal", READ_FAILED_COPY, false))?
}

// ---- the Obsidian vault folder (T10.5bc) ----

/// The vault folder plugin and the tree's documents, registered by the plugin on Android.
pub struct VaultHost {
    /// The plugin.
    pub bridge: Arc<dyn vault_folder::VaultBridge>,
    /// The tree's documents.
    pub check: Arc<dyn vault_folder::TreeCheck>,
    /// One choose or clear at a time.
    pub steps: Arc<vault_folder::VaultSteps>,
    /// The tree as the export's vault backend (T10.5c).
    pub vault: Arc<dyn phone_export::TreeVault>,
}

/// A vault folder step on the store once it has opened, with the plugin; fixed copy on a build
/// without the plugin. A change (choose or clear) runs only while it holds the host's
/// [`vault_folder::VaultSteps`]; a second one meanwhile is refused `busy`.
async fn with_vault<T: Send + 'static>(
    app: &tauri::AppHandle,
    state: &PhoneState,
    kind: Job,
    step: impl FnOnce(
        &dyn vault_folder::Records,
        &dyn vault_folder::VaultBridge,
        &dyn vault_folder::TreeCheck,
    ) -> Result<T, PhoneError>
    + Send
    + 'static,
) -> Result<T, PhoneError> {
    let Some(host) = app.try_state::<VaultHost>() else {
        return Err(PhoneError::new(
            "not_on_phone",
            vault_folder::NOT_HERE_COPY,
            false,
        ));
    };
    let (bridge, check, steps) = (
        Arc::clone(&host.bridge),
        Arc::clone(&host.check),
        Arc::clone(&host.steps),
    );
    off_main(state, kind, move |slot| {
        let _step = match kind {
            Job::Change => Some(steps.begin()?),
            Job::Read => None,
            // An export changes neither the record nor a grant (`phone_export` docs).
            Job::Export => None,
        };
        step(&slot.services(OPEN_WAIT)?, &*bridge, &*check)
    })
    .await
}

/// The vault folder's name and whether it can be written to now.
#[tauri::command]
async fn phone_vault(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<vault_folder::PhoneVaultView, PhoneError> {
    with_vault(&app, &state, Job::Read, vault_folder::read).await
}

/// Opens the folder picker and keeps the folder chosen; `None` when the picker was closed.
#[tauri::command]
async fn choose_phone_vault(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<Option<vault_folder::PhoneVaultView>, PhoneError> {
    with_vault(&app, &state, Job::Change, vault_folder::choose).await
}

/// Forgets the vault folder and releases its grant.
#[tauri::command]
async fn clear_phone_vault(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<vault_folder::PhoneVaultView, PhoneError> {
    with_vault(&app, &state, Job::Change, vault_folder::clear).await
}

/// Exports `meeting` to the vault folder, or to the share sheet when none is chosen
/// ([`phone_export::export`]); off the main thread, waiting for the store when it is still
/// opening.
#[tauri::command]
async fn export_phone_meeting(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    meeting: String,
) -> Result<phone_export::PhoneExportDone, PhoneError> {
    let Some(host) = app.try_state::<VaultHost>() else {
        return Err(PhoneError::new(
            "not_on_phone",
            phone_export::EXPORT_NOT_HERE_COPY,
            false,
        ));
    };
    let (bridge, vault) = (Arc::clone(&host.bridge), Arc::clone(&host.vault));
    off_main(&state, Job::Export, move |slot| {
        let meeting = parse_id(&meeting)?;
        let services = slot.services(OPEN_WAIT)?;
        phone_export::export(
            &services,
            meeting,
            &services,
            &*bridge,
            &*vault,
            &mut earshot_runtime::os_seeded_rng(),
        )
    })
    .await
}

// ---- sync (T10.8d) ----
//
// ---- damaged items (T10.8e2b) ----
//
// The desktop's damage commands under their names and result types (`phone_damage`).

/// What each sync tick says of damaged rows here, and the end of a Repair, goes to the store's
/// scans (nothing before the store has opened). Set on the host before its first start.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn damage_listener(slot: Arc<StoreSlot>) -> earshot_runtime::sync::DamageListener {
    Arc::new(move |tick: &earshot_runtime::sync::TickDamage| {
        if let Ok(services) = slot.services(Duration::ZERO) {
            slot.damage.scans(&services).heard_tick(tick);
        }
    })
}

/// The start-up scan (docs/sync-spec.md 17.2), once the store has opened and recovery has run,
/// on a thread started by `spawn`. A failed open is waited on, so an open another entry starts
/// again later still scans (T10.8va); the thread waits for the life of the process otherwise.
fn start_damage_scan(slot: &Arc<StoreSlot>, spawn: Spawn) {
    let slot = Arc::clone(slot);
    let _ = spawn(
        "earshot-damage-start",
        Box::new(move || {
            loop {
                match store_ready(&slot) {
                    phone_sync::StoreReady::Open(services) => {
                        slot.damage.scans(&services).scan_soon();
                        return;
                    }
                    // A failed open may be started again by a later entry (T10.8va).
                    phone_sync::StoreReady::StillOpening | phone_sync::StoreReady::Failed => {}
                }
            }
        }),
    );
}

/// The thread start-up recovery of summary asks runs on.
pub const ASK_RECOVERY_THREAD: &str = "earshot-summary-ask-recover";

/// Start-up recovery of summaries the phone asks of its computers (T10.9a), once the store has
/// opened (after recording recovery), on a thread started by `spawn`, with the phone's asking
/// writers: continuations whose thread died with the process go on
/// (`offload::resume_continuations`), then the asks a meeting's cleanup did not reach
/// (`offload::ask_pending`: the app ended or the cleanup was stopped while the ask waited behind a
/// re-transcription), both stopped by `stop` (the app's exit: either may be an online summary's
/// requests, T10.10a). A failed open is waited on, as the start-up scan does (T10.8va), until
/// `stop` is cancelled (looked at before each wait of at most `phone_sync::STORE_LOOK`). Returns
/// whether the thread started.
fn start_ask_recovery(
    slot: &Arc<StoreSlot>,
    writers: earshot_runtime::offload::ComputersAndOnline,
    stop: earshot_core::asr::CancelToken,
    spawn: Spawn,
) -> bool {
    let slot = Arc::clone(slot);
    spawn(
        ASK_RECOVERY_THREAD,
        Box::new(move || {
            loop {
                // The process's exit ends the wait too, not only the work (T10.10a review).
                if stop.is_cancelled() {
                    return;
                }
                match store_ready(&slot) {
                    phone_sync::StoreReady::Open(services) => {
                        let cancel = stop;
                        // A continuation whose thread died with the process goes on first;
                        // then the asks a cleanup did not reach.
                        let _ = earshot_runtime::offload::resume_continuations(
                            &services, &writers, &cancel,
                        );
                        let _ = earshot_runtime::offload::ask_pending(&services, &writers, &cancel);
                        return;
                    }
                    // A failed open may be started again by a later entry (T10.8va).
                    phone_sync::StoreReady::StillOpening | phone_sync::StoreReady::Failed => {}
                }
            }
        }),
    )
    .is_ok()
}

/// Runs `step` with the store's damage scans and the store once it has opened (waiting at most
/// `wait`), and the phone's sync host when this build has one.
fn damage_step<T>(
    slot: &StoreSlot,
    sync: Option<&phone_sync::PhoneSync>,
    wait: Duration,
    step: impl FnOnce(
        &phone_damage::PhoneDamage,
        &Services,
        Option<&phone_sync::PhoneSync>,
    ) -> Result<T, PhoneError>,
) -> Result<T, PhoneError> {
    step(&slot.damage, &slot.services(wait)?, sync)
}

/// The phone's sync a damage step needs (Details, Repair); fixed copy without one.
fn sync_of(sync: Option<&phone_sync::PhoneSync>) -> Result<&phone_sync::PhoneSync, PhoneError> {
    sync.ok_or_else(|| PhoneError::new("not_on_phone", phone_sync::SYNC_NOT_HERE_COPY, false))
}

/// [`damage_step`] off the main thread (a scan or the store).
async fn with_damage<T: Send + 'static>(
    app: &tauri::AppHandle,
    state: &PhoneState,
    kind: Job,
    step: impl FnOnce(
        &phone_damage::PhoneDamage,
        &Services,
        Option<&phone_sync::PhoneSync>,
    ) -> Result<T, PhoneError>
    + Send
    + 'static,
) -> Result<T, PhoneError> {
    let sync = app
        .try_state::<Arc<phone_sync::PhoneSync>>()
        .map(|s| Arc::clone(&s));
    off_main(state, kind, move |slot| {
        damage_step(slot, sync.as_deref(), OPEN_WAIT, step)
    })
    .await
}

/// Details: a scan, counts by kind, the switches and where a Repair is (the desktop's
/// `damaged_items`).
#[tauri::command]
async fn damaged_items(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<earshot_views::damage::DamagedView, PhoneError> {
    with_damage(&app, &state, Job::Read, |damage, services, sync| {
        phone_damage::details(damage, services, sync_of(sync)?)
    })
    .await
}

/// Repair from sync: reads everything from the relay again; removes nothing (the desktop's
/// `repair_from_sync`).
#[tauri::command]
async fn repair_from_sync(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<(), PhoneError> {
    with_damage(&app, &state, Job::Change, |damage, services, sync| {
        phone_damage::repair(damage, services, sync_of(sync)?)
    })
    .await
}

/// Whether the banner shows (the stored record; no scan) (the desktop's `damage_banner`).
#[tauri::command]
async fn damage_banner(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<bool, PhoneError> {
    with_damage(&app, &state, Job::Read, |damage, services, _| {
        phone_damage::banner(damage, services)
    })
    .await
}

/// Dismisses the banner until a scan finds more damaged items in any kind (the desktop's
/// `dismiss_damage_banner`).
#[tauri::command]
async fn dismiss_damage_banner(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<(), PhoneError> {
    with_damage(&app, &state, Job::Change, |damage, services, _| {
        phone_damage::dismiss(damage, services)
    })
    .await
}

// The desktop's Sync page commands the phone has, under their names and result types
// (`phone_sync`).

/// Runs `step` with the store once it has opened (waiting at most `wait`) and the phone's sync
/// host; fixed copy without the host (a build without the vault). Whatever `step` owns (a typed
/// pairing code) is dropped unused when it does not run.
fn sync_step<T>(
    slot: &StoreSlot,
    sync: Option<&phone_sync::PhoneSync>,
    wait: Duration,
    step: impl FnOnce(&Services, &phone_sync::PhoneSync) -> Result<T, PhoneError>,
) -> Result<T, PhoneError> {
    let Some(sync) = sync else {
        return Err(PhoneError::new(
            "not_on_phone",
            phone_sync::SYNC_NOT_HERE_COPY,
            false,
        ));
    };
    step(&slot.services(wait)?, sync)
}

/// [`sync_step`] off the main thread (every step reads the vault or the relay).
async fn with_sync<T: Send + 'static>(
    app: &tauri::AppHandle,
    state: &PhoneState,
    kind: Job,
    step: impl FnOnce(&Services, &phone_sync::PhoneSync) -> Result<T, PhoneError> + Send + 'static,
) -> Result<T, PhoneError> {
    let sync = app
        .try_state::<Arc<phone_sync::PhoneSync>>()
        .map(|s| Arc::clone(&s));
    off_main(state, kind, move |slot| {
        sync_step(slot, sync.as_deref(), OPEN_WAIT, step)
    })
    .await
}

/// The Sync screen (the desktop's `sync_view`).
#[tauri::command]
async fn sync_view(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    with_sync(&app, &state, Job::Read, phone_sync::view).await
}

/// The vault's devices, asked of the relay (the desktop's `sync_devices`).
#[tauri::command]
async fn sync_devices(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<Vec<earshot_views::sync::SyncDeviceView>, PhoneError> {
    with_sync(&app, &state, Job::Read, phone_sync::devices).await
}

/// Joins the vault with a pairing code shown on a computer (the desktop's `join_sync`).
#[tauri::command]
async fn join_sync(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    address: String,
    code: String,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    // Held from here, so every way out (no host, the store not open, a lost thread) wipes it.
    let code = phone_sync::TypedCode::new(code);
    with_sync(&app, &state, Job::Change, move |s, sync| {
        phone_sync::join(s, sync, &address, code)
    })
    .await
}

/// Turns voiceprint sync on or off (the desktop's `set_sync_voiceprints`).
#[tauri::command]
async fn set_sync_voiceprints(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    on: bool,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    with_sync(&app, &state, Job::Change, move |s, sync| {
        phone_sync::set_voiceprints(s, sync, on)
    })
    .await
}

/// Sets this phone's name as its other devices show it (the desktop's `set_sync_device_name`,
/// T10.8q).
#[tauri::command]
async fn set_sync_device_name(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    name: String,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    with_sync(&app, &state, Job::Change, move |s, sync| {
        phone_sync::set_device_name(s, sync, &name)
    })
    .await
}

/// Turns Dictionary sync on or off (the desktop's `set_sync_dictionary`).
#[tauri::command]
async fn set_sync_dictionary(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    on: bool,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    with_sync(&app, &state, Job::Change, move |s, sync| {
        phone_sync::set_dictionary(s, sync, on)
    })
    .await
}

/// Removes this phone from sync (the desktop's `remove_sync_device`).
#[tauri::command]
async fn remove_sync_device(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<earshot_views::sync::SyncView, PhoneError> {
    with_sync(&app, &state, Job::Change, phone_sync::remove).await
}

// ---- summaries (T10.9b) ----

/// The waiting banner's Stop (the desktop's `stop_waiting_summary`, T10.9a's
/// `phone_sync::stop_waiting`): `None` when it stopped, else fixed copy saying why nothing was
/// stopped. A running sync thread is asked for a tick at once.
#[tauri::command]
async fn stop_waiting_summary(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    meeting: String,
) -> Result<Option<String>, PhoneError> {
    with_sync(&app, &state, Job::Change, move |s, sync| {
        phone_sync::stop_waiting(s, sync, &meeting)
    })
    .await
}

/// Runs `step` with the store once it has opened, the phone's sync host when there is one (the
/// computers are listed only through it) and the phone's API key store, off the main thread.
async fn with_summaries<T: Send + 'static>(
    app: &tauri::AppHandle,
    state: &PhoneState,
    kind: Job,
    step: impl FnOnce(
        &Services,
        Option<&dyn phone_summary_page::Computers>,
        &dyn keystore::ApiKeyVault,
    ) -> Result<T, PhoneError>
    + Send
    + 'static,
) -> Result<T, PhoneError> {
    let sync = app
        .try_state::<Arc<phone_sync::PhoneSync>>()
        .map(|s| Arc::clone(&s));
    off_main(state, kind, move |slot| {
        let keys = phone_summaries::phone_keys();
        let sync = sync
            .as_deref()
            .map(|s| s as &dyn phone_summary_page::Computers);
        step(&slot.services(OPEN_WAIT)?, sync, &*keys)
    })
    .await
}

/// The Summaries section: who writes this phone's summaries, in order, and the online service.
/// The relay is asked for the computers only when `computers` (a meeting's page reads the order
/// alone).
#[tauri::command]
async fn phone_summaries(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    computers: bool,
) -> Result<phone_summary_page::PhoneSummariesView, PhoneError> {
    with_summaries(&app, &state, Job::Read, move |s, sync, keys| {
        phone_summary_page::page_listing(s, sync, keys, computers)
    })
    .await
}

/// Stores the order of `steps` (computers and the online service), with the endpoint's address
/// and model when `endpoint` is given. Answers the section read without listing, or `None` when
/// that read failed (the change is stored).
#[tauri::command]
async fn set_phone_summary_order(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    steps: Vec<phone_summary_page::StepChoice>,
    endpoint: Option<phone_summaries::Endpoint>,
) -> Result<Option<phone_summary_page::PhoneSummariesView>, PhoneError> {
    with_summaries(&app, &state, Job::Change, move |s, sync, keys| {
        phone_summary_page::set_order(s, &steps, endpoint, &|s| {
            phone_summary_page::reread(s, sync, keys)
        })
    })
    .await
}

/// Picks the one online service (the Anthropic API or your own server); answers as
/// `set_phone_summary_order` does.
#[tauri::command]
async fn pick_phone_service(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    service: phone_summary_page::ServiceChoice,
) -> Result<Option<phone_summary_page::PhoneSummariesView>, PhoneError> {
    with_summaries(&app, &state, Job::Change, move |s, sync, keys| {
        phone_summary_page::pick(s, service, &|s| phone_summary_page::reread(s, sync, keys))
    })
    .await
}

/// Stores the Anthropic API key in Android Keystore; answers as `set_phone_summary_order` does,
/// never with the key. The `String` this command receives is held wiped-on-drop from here and
/// handed over without a copy, so every way out of Rust wipes it (`set_api_key` wipes what it is
/// given).
///
/// What this cannot reach: the copies made before Rust receives the argument. Tauri's IPC buffer
/// (the request body and its JSON) is not wiped, on Android or on a desktop build, and on Android
/// the invoke passes through the web view's JavaScript and an immutable `java.lang.String`, which
/// no code can wipe; those copies stay until the runtime reuses their memory.
#[tauri::command]
async fn set_phone_api_key(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
    key: String,
) -> Result<Option<phone_summary_page::PhoneSummariesView>, PhoneError> {
    let mut key = zeroize::Zeroizing::new(key);
    with_summaries(&app, &state, Job::Change, move |s, sync, keys| {
        phone_summary_page::save_key(s, keys, std::mem::take(&mut *key), &|s| {
            phone_summary_page::reread(s, sync, keys)
        })
    })
    .await
}

/// Removes the Anthropic API key; answers as `set_phone_summary_order` does.
#[tauri::command]
async fn remove_phone_api_key(
    app: tauri::AppHandle,
    state: State<'_, PhoneState>,
) -> Result<Option<phone_summary_page::PhoneSummariesView>, PhoneError> {
    with_summaries(&app, &state, Job::Change, |s, sync, keys| {
        phone_summary_page::remove_key(s, keys, &|s| phone_summary_page::reread(s, sync, keys))
    })
    .await
}

// ---- the recording screen (T10.4h) ----

/// The recording screen over the recorder and the phone's meetings, registered at start on
/// Android.
pub struct RecordHost(pub Arc<dyn record_screen::RecordControl>);

/// The phone's in-person meetings, registered at start on Android (the app's exit stops their
/// cleanups).
#[cfg(target_os = "android")]
pub struct MeetingsHost(pub Arc<phone_meeting::PhoneMeetings>);

/// What a recording command answers on a build without the recorder plugin.
pub const RECORD_NOT_HERE_COPY: &str = "Recording works only on the phone.";

fn record_not_here() -> PhoneError {
    PhoneError::new("not_on_phone", RECORD_NOT_HERE_COPY, false)
}

/// Why recording is unavailable when the screen was not registered: on the phone (`on_phone`)
/// only because its data folder could not be found at start (the recorder plugin always
/// registers), so the data folder copy; elsewhere [`RECORD_NOT_HERE_COPY`].
fn record_unavailable(on_phone: bool) -> PhoneError {
    if on_phone {
        data_folder_error(None)
    } else {
        record_not_here()
    }
}

/// The recording screen's control, if the plugin registered it.
fn record_host(app: &tauri::AppHandle) -> Option<Arc<dyn record_screen::RecordControl>> {
    app.try_state::<RecordHost>().map(|h| Arc::clone(&h.0))
}

/// Starts a start on `control` off the main thread (it waits for the person's answer to the
/// microphone prompt); a thread that panicked or was cancelled is a failed start, and the screen
/// is told which start was lost ([`record_screen::RecordControl::start_lost`] with the
/// generation the start claimed), never left starting, and a newer start never touched.
async fn start_recording_on(
    control: Option<Arc<dyn record_screen::RecordControl>>,
) -> Result<record_screen::PhoneRecordingView, PhoneError> {
    let control = control.ok_or_else(|| record_unavailable(cfg!(target_os = "android")))?;
    let worker = Arc::clone(&control);
    let claimed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let claim = Arc::clone(&claimed);
    match tauri::async_runtime::spawn_blocking(move || worker.start(&claim)).await {
        Ok(answer) => answer,
        Err(_) => {
            control.start_lost(claimed.load(std::sync::atomic::Ordering::Acquire));
            Err(record_screen::start_error(recording::StartError::Failed))
        }
    }
}

/// Starts an in-person meeting for the recording screen; answers once it records (T10.4h,
/// T10.4).
#[tauri::command]
async fn start_phone_recording(
    app: tauri::AppHandle,
) -> Result<record_screen::PhoneRecordingView, PhoneError> {
    start_recording_on(record_host(&app)).await
}

/// Stop on the recording screen; never waits for the end.
#[tauri::command]
fn stop_phone_recording(
    app: tauri::AppHandle,
) -> Result<record_screen::PhoneRecordingView, PhoneError> {
    record_host(&app)
        .map(|c| c.stop())
        .ok_or_else(|| record_unavailable(cfg!(target_os = "android")))
}

/// The Record screen has drawn the cleanup note `id` (T10.4): only then does it count as seen.
#[tauri::command]
fn phone_recording_note_seen(app: tauri::AppHandle, id: u64) -> Result<(), PhoneError> {
    record_host(&app)
        .map(|c| c.note_seen(id))
        .ok_or_else(|| record_unavailable(cfg!(target_os = "android")))
}

/// What the recording screen shows now: its state, the time heard, the level and voice
/// activity.
#[tauri::command]
fn phone_recording(app: tauri::AppHandle) -> Result<record_screen::PhoneRecordingView, PhoneError> {
    record_host(&app)
        .map(|c| c.view())
        .ok_or_else(|| record_unavailable(cfg!(target_os = "android")))
}

// ---- finishing a meeting (T10.4m) ----

/// The phone's finishes and what prepares them, registered at start on Android.
pub struct FinishHost {
    /// The finishes.
    pub jobs: Arc<finish_meeting::FinishJobs>,
    /// What prepares each (the phone's meetings).
    pub finisher: Arc<dyn finish_meeting::Finisher>,
}

fn finish_not_here() -> PhoneError {
    PhoneError::new("not_on_phone", finish_meeting::FINISH_NOT_HERE_COPY, false)
}

/// The finishes and their finisher, if registered.
fn finish_host(
    app: &tauri::AppHandle,
) -> Option<(
    Arc<finish_meeting::FinishJobs>,
    Arc<dyn finish_meeting::Finisher>,
)> {
    app.try_state::<FinishHost>()
        .map(|h| (Arc::clone(&h.jobs), Arc::clone(&h.finisher)))
}

/// Starts finishing `meeting` on `host` (none: not on the phone).
fn finish_from(
    host: Option<(
        Arc<finish_meeting::FinishJobs>,
        Arc<dyn finish_meeting::Finisher>,
    )>,
    meeting: &str,
) -> Result<finish_meeting::PhoneFinishView, PhoneError> {
    let (jobs, finisher) = host.ok_or_else(finish_not_here)?;
    jobs.start(&*finisher, parse_id(meeting)?)
}

/// What `meeting`'s page shows of its finish on `host` (none: not on the phone).
fn finish_view_from(
    host: Option<&finish_meeting::FinishJobs>,
    meeting: &str,
) -> Result<finish_meeting::PhoneFinishView, PhoneError> {
    let jobs = host.ok_or_else(finish_not_here)?;
    Ok(jobs.view(parse_id(meeting)?))
}

/// Finish on a meeting's page: runs the in-person cleanup again on a meeting whose cleanup did
/// not complete; prepared off the main thread (it plans and checks the models), then answers
/// while the cleanup runs on a thread of its own.
#[tauri::command]
async fn finish_phone_meeting(
    app: tauri::AppHandle,
    meeting: String,
) -> Result<finish_meeting::PhoneFinishView, PhoneError> {
    let host = finish_host(&app);
    tauri::async_runtime::spawn_blocking(move || finish_from(host, &meeting))
        .await
        .map_err(|_| PhoneError::new("internal", finish_meeting::FINISH_FAILED_COPY, false))?
}

/// Whether a cleanup runs on `meeting` now and how this app's last finish of it ended.
#[tauri::command]
fn phone_meeting_finish(
    app: tauri::AppHandle,
    meeting: String,
) -> Result<finish_meeting::PhoneFinishView, PhoneError> {
    let host = finish_host(&app);
    finish_view_from(host.as_ref().map(|(j, _)| &**j), &meeting)
}

// ---- the models page (T10.4g) ----

/// The phone's downloads, registered at start on Android only.
pub struct ModelsHost(pub Arc<models::ModelJobs>);

/// Runs `step` on the phone's downloads off the main thread (it reads the models folder); fixed
/// copy on a build without them.
async fn with_models<T: Send + 'static>(
    app: &tauri::AppHandle,
    step: impl FnOnce(&Arc<models::ModelJobs>) -> Result<T, PhoneError> + Send + 'static,
) -> Result<T, PhoneError> {
    let Some(host) = app.try_state::<ModelsHost>() else {
        return Err(PhoneError::new(
            "not_on_phone",
            models::MODELS_NOT_HERE_COPY,
            false,
        ));
    };
    let jobs = Arc::clone(&host.0);
    tauri::async_runtime::spawn_blocking(move || step(&jobs))
        .await
        .map_err(|_| PhoneError::new("internal", models::DOWNLOAD_STOPPED_COPY, true))?
}

/// The models the phone needs, with sizes, what is downloaded and each download's progress.
#[tauri::command]
async fn phone_models(app: tauri::AppHandle) -> Result<models::PhoneModelsView, PhoneError> {
    with_models(&app, |jobs| jobs.view()).await
}

/// Starts downloading `model` on a thread of its own; answers at once.
#[tauri::command]
async fn download_phone_model(
    app: tauri::AppHandle,
    model: String,
) -> Result<models::PhoneModelsView, PhoneError> {
    with_models(&app, move |jobs| jobs.start(&model)).await
}

/// Stops `model`'s download; what arrived is kept, so Download carries on from there.
#[tauri::command]
async fn stop_phone_model_download(
    app: tauri::AppHandle,
    model: String,
) -> Result<models::PhoneModelsView, PhoneError> {
    with_models(&app, move |jobs| jobs.stop(&model)).await
}

/// Removes `model`'s files from the phone.
#[tauri::command]
async fn remove_phone_model(
    app: tauri::AppHandle,
    model: String,
) -> Result<models::PhoneModelsView, PhoneError> {
    with_models(&app, move |jobs| jobs.remove(&model)).await
}

/// What the app is and where its data lives: the desktop's `AppInfo` (bindings.ts), field for
/// field, so the shared `appInfo` binding reads it unchanged (T10.2d).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    /// The app version (the workspace version, as the desktop's).
    pub version: String,
    /// The app's own files folder, empty when Android gave none.
    pub data_dir: String,
}

/// The [`AppInfo`] of this build with `data_dir` as its data folder.
#[must_use]
pub fn app_info_in(data_dir: Option<PathBuf>) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        data_dir: data_dir
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    }
}

/// The app version and data directory (the desktop's `app_info`), for the Settings about line.
#[tauri::command]
fn app_info(app: tauri::AppHandle) -> AppInfo {
    app_info_in(app.path().app_data_dir().ok())
}

/// What Settings says when the third-party notices cannot be read.
pub const NOTICES_UNREADABLE_COPY: &str =
    "Earshot could not read its third-party notices. Try again.";

/// The APK's third-party notices as text, read by `read` (the APK's asset by its path below
/// `assets/`, [`earshot_device_android::app_asset`] in the app) at
/// [`earshot_device_android::NOTICES_ASSET`]: fixed copy when it cannot be read or is not UTF-8.
///
/// # Errors
/// [`NOTICES_UNREADABLE_COPY`] (kind `notices_unreadable`, retryable).
pub fn notices_from(read: impl FnOnce(&str) -> Option<Vec<u8>>) -> Result<String, PhoneError> {
    let unreadable = || PhoneError::new("notices_unreadable", NOTICES_UNREADABLE_COPY, true);
    let bytes = read(earshot_device_android::NOTICES_ASSET).ok_or_else(unreadable)?;
    String::from_utf8(bytes).map_err(|_| unreadable())
}

/// The third-party notices the APK carries (T10.6d), for Settings; read off the main thread.
#[tauri::command]
async fn third_party_notices() -> Result<String, PhoneError> {
    tauri::async_runtime::spawn_blocking(|| notices_from(earshot_device_android::app_asset))
        .await
        .map_err(|_| Job::Read.failed())?
}

/// The app is closing (T10.4): a recording meeting is asked to stop (its session saves what it
/// has), and every meeting cleanup stops at once.
fn exiting(app: &tauri::AppHandle) {
    if let Some(control) = record_host(app) {
        control.stop();
    }
    // Summary runs outside a cleanup (start-up recovery, continuations; T10.10a).
    if let Some(stop) = app.try_state::<AppStop>() {
        stop.0.cancel();
    }
    #[cfg(target_os = "android")]
    if let Some(host) = app.try_state::<MeetingsHost>() {
        host.0.stop_cleanups();
    }
    // Sync says gone, waited for on this thread at most `CLOSE_WAIT` (T10.8e).
    if let Some(sync) = app.try_state::<Arc<phone_sync::PhoneSync>>() {
        sync.close(phone_sync::CLOSE_WAIT);
    }
}

/// The process's exit as a token (T10.10a review): `phone_shared::Shared::stop`, cancelled by
/// [`exiting`], so start-up recovery's and every continuation's summary run, and the push before
/// an online summary, stop with the app.
struct AppStop(earshot_core::asr::CancelToken);

/// The store for the threads that wait for it (the sync lifecycle's start, T10.8e; the start-up
/// scan; the recovery of summary asks): waits at most `phone_sync::STORE_LOOK`, so a hide heard
/// meanwhile is acted on soon. Still opening and failed are both looked at again by the callers
/// (T10.8va: a later entry may start a failed open again); a failed one waits for a change.
fn store_ready(slot: &StoreSlot) -> phone_sync::StoreReady {
    store_ready_within(slot, phone_sync::STORE_LOOK)
}

/// [`store_ready`], waiting at most `wait`.
fn store_ready_within(slot: &StoreSlot, wait: Duration) -> phone_sync::StoreReady {
    slot.ready_within(wait)
}

/// The screen came to the front or left (T10.8e): recorded for the sync lifecycle, which acts on
/// its own thread, so Android's main thread never waits here.
#[cfg_attr(not(mobile), allow(dead_code))]
fn screen(app: &tauri::AppHandle, screen: phone_sync::Screen) {
    if let Some(sync) = app.try_state::<Arc<phone_sync::PhoneSync>>() {
        sync.screen(screen);
    }
}

/// Starts the app: the entry point Android calls, and `main` on a desktop build.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    crash::install_panic_hook();
    let builder = tauri::Builder::default();
    let builder = builder.plugin(navigation::plugin());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(recorder::plugin());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(vault_plugin::plugin());
    let built = builder
        .setup(|app| {
            let root = app
                .path()
                .app_data_dir()
                .map_err(|_| data_folder_error(None));
            let cache = app.path().app_cache_dir().ok();
            // The process's state (T10.8va): the store (opened on its own thread, recovery
            // first), the sync host over the Android Keystore vault (T10.8d) with its listeners
            // and offload host, and the cleanup claims; made here, or already by a background
            // sync run (WorkManager, no screen) that came first in this process.
            let shared = phone_shared::SHARED
                .get_or_init(|| phone_shared::production(root.as_deref().ok(), cache.as_deref()));
            let slot = Arc::clone(&shared.slot);
            // Damaged items (T10.8e2b): what the banner and Repair show goes to this app's own
            // web view, counts and flags only.
            {
                use tauri::Emitter;
                let handle = app.handle().clone();
                slot.damage
                    .hear(Arc::new(move |e: phone_damage::PhoneDamageEvent| {
                        let _ = handle.emit(phone_damage::DAMAGE_EVENT, e);
                    }));
            }
            app.manage(PhoneState {
                slot: Arc::clone(&slot),
            });
            // The process's exit, for summary runs outside a cleanup (T10.10a).
            app.manage(AppStop(shared.stop.clone()));
            if let Some(sync) = &shared.sync {
                app.manage(Arc::clone(sync));
            }
            // The meetings (Android, where the sync host always exists).
            #[cfg(target_os = "android")]
            if let (Ok(root), Some(sync), Some(writers)) = (&root, &shared.sync, &shared.writers) {
                let dir = models::models_dir(root);
                let files = android_models::PhoneModelFiles::new(dir.clone());
                let jobs = models::ModelJobs::new(Arc::new(files), spawn_named);
                // The recording screen (T10.4h) over the recorder plugin's recorder and the
                // phone's in-person meetings (T10.4), whose models it takes through the jobs.
                if let Some(recorder) = recorder::recorder(app.handle()) {
                    // The meetings a cleanup runs on, a recording's or a finish's (T10.4m): the
                    // process's, which a background sync run reads too (T10.8va).
                    let cleaning = Arc::clone(&shared.cleaning);
                    let meetings = Arc::new(phone_meeting::PhoneMeetings::new(
                        Arc::clone(&slot),
                        earshot_runtime::backends::ModelDir::new(dir),
                        Arc::clone(&jobs),
                        Arc::clone(&cleaning),
                        writers.clone(),
                    ));
                    app.manage(MeetingsHost(Arc::clone(&meetings)));
                    app.manage(FinishHost {
                        jobs: Arc::new(finish_meeting::FinishJobs::new(cleaning, spawn_named)),
                        finisher: Arc::clone(&meetings) as Arc<dyn finish_meeting::Finisher>,
                    });
                    // Once a meeting's cleanup ends, one bounded sync pass on its thread
                    // (T10.8g), once the store is open.
                    let after_sync = Arc::clone(sync);
                    let after_slot = Arc::clone(&slot);
                    let after: record_screen::AfterCleanup = Arc::new(move || {
                        if let Ok(services) = after_slot.services(Duration::ZERO) {
                            let _ = after_sync.pass_after_cleanup(&services);
                        }
                    });
                    app.manage(RecordHost(Arc::new(
                        record_screen::RecordScreen::new(recorder, meetings)
                            .with_after_cleanup(after),
                    )));
                }
                // As the desktop does at start: put back what a crash left aside, before any
                // download (every models command waits for it), off the main thread.
                let preparing = Arc::clone(&jobs);
                let _ = spawn_named(
                    "earshot-models-recover",
                    Box::new(move || preparing.prepare()),
                );
                app.manage(ModelsHost(jobs));
            }
            // What only a screen adds (T10.8va): what a tick brought goes to this app's own web
            // view as ids only; sync runs while the screen is in front (T10.8e), its lifecycle's
            // own thread starting it once the store has opened; the start-up damage scan; and
            // the summary asks a cleanup did not reach (T10.9a).
            let handle = app.handle().clone();
            phone_shared::attach_screen(
                shared,
                root.as_deref().ok(),
                cache.as_deref(),
                Arc::new(move |e: &phone_sync::SyncEvent| {
                    use tauri::Emitter;
                    let _ = handle.emit(phone_sync::SYNC_EVENT, e);
                }),
                spawn_named,
            );
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_meetings,
            get_meeting,
            app_info,
            list_persons,
            link_speaker,
            save_voice,
            ignore_speaker,
            unignore_speaker,
            not_this_person,
            speaker_sample,
            phone_vault,
            choose_phone_vault,
            clear_phone_vault,
            export_phone_meeting,
            start_phone_recording,
            stop_phone_recording,
            phone_recording,
            phone_recording_note_seen,
            finish_phone_meeting,
            phone_meeting_finish,
            phone_recovered_recordings,
            phone_recovered_seen,
            phone_models,
            download_phone_model,
            stop_phone_model_download,
            remove_phone_model,
            third_party_notices,
            sync_view,
            sync_devices,
            join_sync,
            set_sync_voiceprints,
            set_sync_dictionary,
            set_sync_device_name,
            remove_sync_device,
            damaged_items,
            repair_from_sync,
            damage_banner,
            dismiss_damage_banner,
            stop_waiting_summary,
            phone_summaries,
            set_phone_summary_order,
            pick_phone_service,
            set_phone_api_key,
            remove_phone_api_key
        ])
        .build(tauri::generate_context!());
    match built {
        Ok(app) => app.run(|app, event| match event {
            tauri::RunEvent::Exit => exiting(app),
            // Sync runs while the screen is in front (T10.8e): `onResume` shows it, `onPause`
            // hides it (never window focus: phone_sync's module docs). The lifecycle only records
            // these here and acts on its own thread. Pinned by `phone_sync`'s wiring test.
            #[cfg(mobile)]
            tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::Resumed,
                ..
            } => screen(app, phone_sync::Screen::Shown),
            #[cfg(mobile)]
            tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::Suspended,
                ..
            } => screen(app, phone_sync::Screen::Hidden),
            _ => {}
        }),
        Err(_) => {
            // Nothing else can report it: the window never opened. Fixed words only: Tauri's
            // error can name paths, and stderr goes to logcat (`crash`'s module docs).
            eprintln!("earshot-android: the app could not start");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod android_pins;

#[cfg(test)]
mod network_scan;

#[cfg(test)]
mod shipped_scan;

#[cfg(test)]
mod print_scan;

// The runtime's source-scan reader, the same file compiled here (T10.8k): the runtime keeps it
// private to its own tests.
#[cfg(test)]
#[path = "../../../../crates/earshot-runtime/src/source_scan.rs"]
mod source_scan;
