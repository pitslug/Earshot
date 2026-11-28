//! Earshot on Android (M10): the Tauri 2 mobile shell. Since T10.2b1a it opens the app's store
//! in its own files folder, on a thread of its own, and answers the meeting list and the meeting
//! detail with the desktop's shared builders (`earshot-views`), under the desktop's command
//! names and result types, so the shared TypeScript bindings work unchanged on the phone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use earshot_core::identity::EntityId;
use earshot_runtime::{RuntimeError, Services, SystemClock};
use earshot_store::{DataDir, StoreError};
use earshot_views::detail::MeetingDetail;
use earshot_views::{DamageReport, DamageScope, MeetingListView, ViewError};
use serde::Serialize;
use tauri::{Manager, State};

/// The microphone foreground service's plugin (T10.3).
#[cfg(target_os = "android")]
pub mod recorder;
/// Starting and stopping recordings through that plugin (T10.3).
pub mod recording;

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
            ViewError::Runtime(e @ RuntimeError::Store(StoreError::SchemaTooNew { .. })) => {
                data_folder_error(Some(&e))
            }
            ViewError::Runtime(e) => Self::new("internal", READ_FAILED_COPY, e.is_retryable()),
        }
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

/// The phone has no damage scans or banner yet: a damaged row is left out of a view and the
/// report goes nowhere.
struct NoScans;

impl DamageReport for NoScans {
    fn report(&self, _scope: DamageScope, _count: usize) {}
}

/// The meeting list ([`earshot_views::meeting_list`]).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn meeting_list(services: &Services) -> Result<MeetingListView, PhoneError> {
    Ok(earshot_views::meeting_list(services, &NoScans)?)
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
}

#[derive(Default)]
struct SlotState {
    /// The opened services, or why they could not be opened; `None` while opening.
    opened: Option<Result<Services, PhoneError>>,
    /// Commands waiting for the open now (the tests' witness).
    waiting: usize,
}

impl StoreSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts in the result of the open, once (a later fill changes nothing), and wakes every
    /// waiting command.
    fn fill(&self, opened: Result<Services, PhoneError>) {
        self.lock().opened.get_or_insert(opened);
        self.changed.notify_all();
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

/// Opens the store in `root` on a thread of its own and puts the result in `slot`.
fn start_opening(slot: &Arc<StoreSlot>, root: Result<PathBuf, PhoneError>) {
    start_opening_with(
        slot,
        Box::new(move || root.and_then(|root| open_services(&root))),
        spawn_named,
    );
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
    meeting_list(&slot.services(wait)?)
}

/// The meeting detail of `meeting` ([`earshot_views::detail::meeting_detail`]). The phone has
/// heard of none of the user's other computers yet, so a waiting banner says "your other
/// computer".
///
/// # Errors
/// [`earshot_views::MEETING_NOT_FOUND_KIND`] for an unknown or deleted meeting; fixed copy of a
/// store failure.
pub fn meeting_detail(services: &Services, meeting: EntityId) -> Result<MeetingDetail, PhoneError> {
    Ok(earshot_views::detail::meeting_detail(
        services,
        meeting,
        BTreeMap::new(),
        &NoScans,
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
) -> Result<MeetingDetail, PhoneError> {
    let meeting = parse_id(meeting)?;
    meeting_detail(&slot.services(wait)?, meeting)
}

/// The store being opened, or opened, at start.
struct PhoneState {
    slot: Arc<StoreSlot>,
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

/// Everything the meeting detail screen shows of `meeting` (the desktop's `get_meeting`). Runs
/// off the main thread; waits for the store when it is still opening.
#[tauri::command]
async fn get_meeting(
    state: State<'_, PhoneState>,
    meeting: String,
) -> Result<MeetingDetail, PhoneError> {
    let slot = Arc::clone(&state.slot);
    tauri::async_runtime::spawn_blocking(move || detail_from(&slot, &meeting, OPEN_WAIT))
        .await
        .map_err(|_| PhoneError::new("internal", READ_FAILED_COPY, false))?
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

/// Starts the app: the entry point Android calls, and `main` on a desktop build.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "android")]
    let builder = builder.plugin(recorder::plugin());
    let built = builder
        .setup(|app| {
            let slot = Arc::new(StoreSlot::default());
            app.manage(PhoneState {
                slot: Arc::clone(&slot),
            });
            let root = app
                .path()
                .app_data_dir()
                .map_err(|_| data_folder_error(None));
            start_opening(&slot, root);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_meetings,
            get_meeting,
            app_info
        ])
        .run(tauri::generate_context!());
    if let Err(e) = built {
        // Nothing else can report it: the window never opened.
        eprintln!("earshot-android: the app could not start: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod android_pins;
