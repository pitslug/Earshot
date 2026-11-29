//! Damaged items in the app (T14.65, docs/sync-spec.md 17.1 to 17.7): one banner, Details and
//! Repair from sync.
//!
//! Every scan runs through [`Scans`], so two never overlap. A report that meets damaged rows
//! (a sync tick, the People page's actions and list, the meeting list, a search, a meeting page
//! with unreadable lines, a refusal of kind `damaged`) calls [`report`], which starts a scan
//! only when its count is above the last scan's figure for that scope: at once when none ran in
//! the last [`SCAN_DEBOUNCE`](earshot_views::damage::SCAN_DEBOUNCE), else once when that time is
//! up; a request during a scan runs one more after it. The scan itself reports nothing, so it
//! never starts another. Counts only: nothing here names a damaged row.
//!
//! The gate, its figures and the scan job are `earshot_views::damage` (T10.8e2, shared with the
//! phone); this module keeps the app's one gate for reports from anywhere, the app's copy, its
//! event and its commands.

use std::sync::{Arc, Weak};
#[cfg(not(test))]
use std::sync::{Mutex, OnceLock, PoisonError};

use earshot_runtime::damaged::DamagedItems;
use earshot_views::damage::{self as shared, DamageError, DamageState};
pub use earshot_views::damage::{DAMAGED_KIND, DamagedView, RepairView, Scope};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri_specta::Event;

use crate::ipc::{IpcError, blocking};
use crate::sync_settings::SyncHost;

/// The one refusal line (docs/sync-spec.md 17.5; `refusal` in
/// `fixtures/ui/damaged_copy_cases.json`), IPC kind [`DAMAGED_KIND`].
pub const REFUSAL_COPY: &str =
    "This can't be done because some items on this computer are damaged.";

/// Repair pressed while one runs (`busy` in `fixtures/ui/damaged_copy_cases.json`).
pub const BUSY_COPY: &str = "Repair is already running.";

/// Repair pressed with sync off or never set up (fixed copy, `no_repair_sync_off`).
pub const SYNC_OFF_COPY: &str = "Turn sync on to repair them from your other computers. This computer can't repair them on its own yet.";

/// The refusal a damaged row causes, kind `damaged`, and a request for a scan (counts as 1).
#[must_use]
pub fn refusal() -> IpcError {
    report(Scope::Total, 1);
    IpcError::new(DAMAGED_KIND, REFUSAL_COPY)
}

/// The app's scans: the shared gate telling this app's [`DamageEvent`].
pub type Scans = shared::Scans<DamageEvent>;

/// What the banner and Repair show, after every scan and Repair step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, Event)]
pub struct DamageEvent {
    /// The banner shows.
    pub shown: bool,
    /// Where a Repair is.
    pub repair: RepairView,
}

impl From<DamageState> for DamageEvent {
    fn from(s: DamageState) -> Self {
        Self {
            shown: s.shown,
            repair: s.repair,
        }
    }
}

/// This app's error and copy for a damage command's failure.
fn ipc_error(e: DamageError) -> IpcError {
    match e {
        DamageError::Internal => IpcError::internal(),
        DamageError::Busy => IpcError::busy(BUSY_COPY),
        DamageError::SyncOff => IpcError::invalid(SYNC_OFF_COPY),
        DamageError::Sync(p) => IpcError::new(
            crate::sync_settings::SYNC_ERROR_KIND,
            crate::sync_settings::command_copy(p),
        ),
    }
}

// ---- the app's one gate, for reports from anywhere ----

#[cfg(not(test))]
static APP_SCANS: OnceLock<Mutex<Weak<Scans>>> = OnceLock::new();

#[cfg(not(test))]
fn app_scans() -> Option<Arc<Scans>> {
    APP_SCANS
        .get_or_init(|| Mutex::new(Weak::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .upgrade()
}

// Tests: each test thread has its own gate, so tests running side by side never reach one
// another's.
#[cfg(test)]
thread_local! {
    static TEST_SCANS: std::cell::RefCell<Weak<Scans>> = const { std::cell::RefCell::new(Weak::new()) };
}

#[cfg(test)]
fn app_scans() -> Option<Arc<Scans>> {
    TEST_SCANS.with(|s| s.borrow().upgrade())
}

#[cfg(test)]
thread_local! {
    static HEARD: std::cell::RefCell<Option<Vec<(Scope, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` and says whether it made a report with damaged rows on this thread (tests).
#[cfg(test)]
pub fn reports_for_test<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let (out, heard) = scopes_for_test(f);
    (out, !heard.is_empty())
}

/// Runs `f` and returns the reports with damaged rows it made on this thread, in order (tests).
#[cfg(test)]
pub fn scopes_for_test<T>(f: impl FnOnce() -> T) -> (T, Vec<(Scope, usize)>) {
    HEARD.with(|h| *h.borrow_mut() = Some(Vec::new()));
    let out = f();
    let heard = HEARD.with(|h| h.borrow_mut().take()).unwrap_or_default();
    (out, heard)
}

/// Makes `scans` the gate every [`report`] reaches (the app, once at start; a test, for its
/// own thread).
pub fn set_app_scans(scans: &Arc<Scans>) {
    #[cfg(not(test))]
    {
        *APP_SCANS
            .get_or_init(|| Mutex::new(Weak::new()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(scans);
    }
    #[cfg(test)]
    TEST_SCANS.with(|s| *s.borrow_mut() = Arc::downgrade(scans));
}

/// A report that met `count` damaged rows in `scope` (module docs); nothing when no gate is
/// set (tests of other modules, the replay).
pub fn report(scope: Scope, count: usize) {
    if count == 0 {
        return;
    }
    #[cfg(test)]
    HEARD.with(|h| {
        if let Some(heard) = h.borrow_mut().as_mut() {
            heard.push((scope, count));
        }
    });
    if let Some(scans) = app_scans() {
        scans.request(scope, u64::try_from(count).unwrap_or(u64::MAX));
    }
}

/// Details' view: a scan through [`Scans`] (waiting for one running), then the switches and
/// where a Repair is.
///
/// # Errors
/// `internal` when the store cannot be read.
pub fn details(scans: &Scans, sync: &SyncHost) -> Result<DamagedView, IpcError> {
    shared::details(scans, sync).map_err(ipc_error)
}

/// Starts a Repair from sync and asks the sync thread for a tick.
///
/// # Errors
/// `invalid` with sync off or never set up; `busy` while a Repair runs; `internal`.
pub fn repair(scans: &Scans, sync: &SyncHost) -> Result<(), IpcError> {
    shared::repair(scans, sync, |services| sync.sync_now(services)).map_err(ipc_error)
}

/// Whether the banner shows (the record; no scan). An unreadable record counts as nothing
/// found and starts a scan.
///
/// # Errors
/// `internal` when the store cannot be read.
pub fn banner(scans: &Scans) -> Result<bool, IpcError> {
    shared::banner(scans).map_err(ipc_error)
}

/// Dismisses the banner until a scan finds more.
///
/// # Errors
/// `internal` when the store cannot be written.
pub fn dismiss(scans: &Scans) -> Result<DamagedItems, IpcError> {
    shared::dismiss(scans).map_err(ipc_error)
}

fn scans_of(state: &tauri::State<'_, Arc<Scans>>) -> Arc<Scans> {
    Arc::clone(state)
}

/// Details: a scan, counts by kind, the switches and where a Repair is.
#[tauri::command]
#[specta::specta]
pub async fn damaged_items(
    scans: tauri::State<'_, Arc<Scans>>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<DamagedView, IpcError> {
    let scans = scans_of(&scans);
    let sync = Arc::clone(&sync);
    blocking(move || details(&scans, &sync)).await
}

/// Repair from sync: reads everything from the sync server again; removes nothing.
#[tauri::command]
#[specta::specta]
pub async fn repair_from_sync(
    scans: tauri::State<'_, Arc<Scans>>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<(), IpcError> {
    let scans = scans_of(&scans);
    let sync = Arc::clone(&sync);
    blocking(move || repair(&scans, &sync)).await
}

/// Whether the banner shows (the stored record; no scan).
#[tauri::command]
#[specta::specta]
pub async fn damage_banner(scans: tauri::State<'_, Arc<Scans>>) -> Result<bool, IpcError> {
    let scans = scans_of(&scans);
    blocking(move || banner(&scans)).await
}

/// Dismisses the banner until a scan finds more damaged items in any kind.
#[tauri::command]
#[specta::specta]
pub async fn dismiss_damage_banner(scans: tauri::State<'_, Arc<Scans>>) -> Result<(), IpcError> {
    let scans = scans_of(&scans);
    blocking(move || dismiss(&scans).map(|_| ())).await
}

#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
