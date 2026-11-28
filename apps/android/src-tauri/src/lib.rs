//! Earshot on Android (M10): the Tauri 2 mobile shell. Since T10.2b1a it opens the app's store
//! in its own files folder and answers the meeting list with the desktop's shared builder
//! (`earshot-views`), under the desktop's command name and result type, so the shared
//! TypeScript bindings work unchanged on the phone.

use std::path::Path;
use std::sync::Arc;

use earshot_runtime::{RuntimeError, Services, SystemClock};
use earshot_store::{DataDir, StoreError};
use earshot_views::{DamageReport, DamageScope, MeetingListView, ViewError};
use serde::Serialize;
use tauri::{Manager, State};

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

/// The error kind of a data folder that could not be opened (the desktop's kind).
pub const DATA_FOLDER_KIND: &str = "data_folder";

/// What the phone says when its data could not be opened.
pub const DATA_FOLDER_COPY: &str = "Earshot could not open its data on this phone. Check that \
     the phone has free space, then open Earshot again.";

/// The error kind of a database saved by a newer Earshot (the desktop's kind).
pub const NEWER_DATA_KIND: &str = "newer_data";

/// What the phone says when its database was saved by a newer Earshot.
pub const NEWER_DATA_COPY: &str =
    "This data was saved by a newer version of Earshot. Install the latest version to open it.";

/// What the phone says about a meeting that is unknown or deleted.
pub const NOT_FOUND_COPY: &str = "This meeting no longer exists.";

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
            ViewError::NotFound => Self::new("meeting_not_found", NOT_FOUND_COPY, false),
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

/// The services over the store, or why they could not be opened at start.
struct PhoneState {
    services: Result<Services, PhoneError>,
}

/// The live meetings, newest first (the desktop's `list_meetings`). Runs off the main thread.
#[tauri::command]
async fn list_meetings(state: State<'_, PhoneState>) -> Result<MeetingListView, PhoneError> {
    let services = state.services.clone()?;
    tauri::async_runtime::spawn_blocking(move || meeting_list(&services))
        .await
        .map_err(|_| PhoneError::new("internal", READ_FAILED_COPY, false))?
}

/// Starts the app: the entry point Android calls, and `main` on a desktop build.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let built = tauri::Builder::default()
        .setup(|app| {
            let services = app
                .path()
                .app_data_dir()
                .map_err(|_| data_folder_error(None))
                .and_then(|root| open_services(&root));
            app.manage(PhoneState { services });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![list_meetings])
        .run(tauri::generate_context!());
    if let Err(e) = built {
        // Nothing else can report it: the window never opened.
        eprintln!("earshot-android: the app could not start: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
