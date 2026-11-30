//! The Sync page's commands (T11.3a; docs/sync.md section 7, docs/sync-spec.md sections 6.3
//! and 9) over the app's one sync thread ([`SyncHost`]).
//!
//! No response carries the vault key, the device token, the setup secret, or a pairing code
//! once it is used: the page gets counts, times, fixed copy and a shown code it asked for.
//! Errors reach the window only as fixed copy chosen by the problem's word
//! ([`problem_copy`], pinned to `fixtures/ui/sync_copy_cases.json`, which the UI mock reads).
//!
//! The thread's lifecycle is `earshot_runtime::sync::host` and the page's views and copy are
//! `earshot_views::sync` (T10.8b: shared with the phone). This app adds its vault (Credential
//! Manager, `crate::sync_vault`), the cache of computer names the thread feeds
//! ([`crate::offload::hear_presence`]), the gone-on-suspend hook (`crate::power_win`) and these
//! commands.

use std::sync::Arc;
use std::time::Duration;

use earshot_runtime::Services;
use earshot_runtime::sync::{
    AddressRefused, Join, SyncChanges, SyncProblem, SyncTiming, SyncVault, check_address,
};
use earshot_views::sync::{
    DEVICE_NAME_TOO_LONG, RenameRefused, device_view, set_device_name_then_read,
};
pub use earshot_views::sync::{
    NOT_ANOTHER_DEVICE, SyncDeviceView, SyncView, command_copy, problem_copy,
};
use serde::Serialize;
use specta::Type;

use crate::ipc::{AppState, IpcError, blocking};

/// The IPC error kind of a sync problem.
pub const SYNC_ERROR_KIND: &str = "sync";

fn sync_error(problem: SyncProblem) -> IpcError {
    IpcError::new(SYNC_ERROR_KIND, command_copy(problem))
}

fn address_error(refused: AddressRefused) -> IpcError {
    IpcError::invalid(refused.copy())
}

/// The app's sync thread ([`earshot_runtime::sync::SyncHost`]), with this app's cache of
/// computer names given to every thread it starts (T14.50, [`crate::offload::hear_presence`]).
pub struct SyncHost(earshot_runtime::sync::SyncHost);

impl SyncHost {
    /// A host over `vault` (Credential Manager in the app).
    #[must_use]
    pub fn new(vault: Arc<dyn SyncVault>) -> Self {
        Self::with_timing(vault, SyncTiming::default())
    }

    /// A host with other thread timings (tests).
    #[must_use]
    pub fn with_timing(vault: Arc<dyn SyncVault>, timing: SyncTiming) -> Self {
        let host = earshot_runtime::sync::SyncHost::with_timing(vault, timing);
        // The names the other computers give themselves, whenever the thread reads presence
        // for its own work (T14.50): a meeting waiting for another computer names it after a
        // restart without anyone opening the Sync page.
        host.set_presence_listener(Arc::new(crate::offload::hear_presence));
        Self(host)
    }
}

impl std::ops::Deref for SyncHost {
    type Target = earshot_runtime::sync::SyncHost;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::fmt::Debug for SyncHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// What sync brought to this computer (T12.81): the meetings one pass of the sync thread (its
/// tick and the offload step after it) changed here, by id only (never a title, a line or a
/// summary), so the window reads them again. Sent only after a pass that changed something;
/// `meetings` is empty when only people, folders or Dictionary words changed, which the meeting
/// list still reads again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type, tauri_specta::Event)]
pub struct SyncEvent {
    /// Meeting ids.
    pub meetings: Vec<String>,
    /// A person changed (a rename, a merge, a "Me" repair): names in every meeting resolve
    /// through persons, so the open meeting is read again even when it is not named.
    pub people: bool,
}

/// The window's event for what a tick changed: ids only.
#[must_use]
pub fn sync_event(changes: &SyncChanges) -> SyncEvent {
    SyncEvent {
        meetings: changes.meetings.iter().map(ToString::to_string).collect(),
        people: changes.people,
    }
}

/// How long quitting waits for the gone presence, at most (inside [`crate::shell::EXIT_SAVE_LIMIT`]).
pub const QUIT_GONE_WAIT: Duration = Duration::from_secs(1);
/// How long a suspend waits for the gone presence: Windows gives a suspend notification about
/// two seconds before it may go ahead, and the network may already be on its way down (a
/// judgement).
pub const SLEEP_GONE_WAIT: Duration = Duration::from_millis(1500);

/// The page's view now.
///
/// # Errors
/// Fixed copy for a store or credential failure.
pub fn view(services: &Services, host: &SyncHost) -> Result<SyncView, IpcError> {
    earshot_views::sync::view(services, host).map_err(sync_error)
}

/// The vault's devices, from the server.
///
/// # Errors
/// Fixed copy of the problem.
pub fn devices(services: &Services, host: &SyncHost) -> Result<Vec<SyncDeviceView>, IpcError> {
    Ok(host
        .list_devices(services)
        .map_err(sync_error)?
        .into_iter()
        .inspect(|d| {
            // The Summaries page's step label reads the same cache (T11.6a review).
            if !d.this_device {
                crate::offload::remember_presence(
                    d.device,
                    d.name.clone(),
                    d.writer_kind,
                    d.model_place,
                );
            }
        })
        .map(device_view)
        .collect())
}

/// Sets this computer up as the vault's first device, unless it is set up already: the set-up
/// check and the set up run under the host's lifecycle lock
/// ([`earshot_runtime::sync::SyncHost::set_up_unless_set_up`], T10.8l review), then the thread
/// starts.
///
/// # Errors
/// [`IpcError::invalid`] for an address the rule refuses or an empty secret; kind
/// [`ALREADY_SET_UP_KIND`] on a computer that is set up (nothing is sent either way); fixed
/// copy of the problem.
pub fn set_up(
    services: &Services,
    host: &SyncHost,
    address: &str,
    secret: &str,
) -> Result<SyncView, IpcError> {
    check_address(address).map_err(address_error)?;
    if secret.trim().is_empty() {
        return Err(IpcError::invalid("Enter the server's setup secret."));
    }
    joined(
        services,
        host,
        host.set_up_unless_set_up(services, address, secret),
    )
}

/// The page's answer to a checked join or set up: the thread starts after one that went
/// through; a computer that is set up already is refused with [`ALREADY_SET_UP_COPY`].
fn joined(
    services: &Services,
    host: &SyncHost,
    outcome: Result<Join, SyncProblem>,
) -> Result<SyncView, IpcError> {
    match outcome.map_err(sync_error)? {
        Join::Joined => {
            host.start_if_on(services);
            view(services, host)
        }
        Join::AlreadySetUp => Err(IpcError::new(ALREADY_SET_UP_KIND, ALREADY_SET_UP_COPY)),
    }
}

/// A pairing code to show for adding a device.
#[derive(Clone, PartialEq, Eq, Serialize, Type)]
pub struct SyncCodeView {
    /// The code, in groups.
    pub code: String,
    /// Seconds until it stops working.
    pub expires_in_s: u64,
}

impl std::fmt::Debug for SyncCodeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncCodeView")
            .field("expires_in_s", &self.expires_in_s)
            .finish_non_exhaustive()
    }
}

/// A new pairing code.
///
/// # Errors
/// Fixed copy of the problem.
pub fn offer_code(services: &Services, host: &SyncHost) -> Result<SyncCodeView, IpcError> {
    let offer =
        earshot_runtime::sync::offer_pairing_code(services, host.vault()).map_err(sync_error)?;
    Ok(SyncCodeView {
        code: offer.code().to_owned(),
        expires_in_s: offer.expires_in_s,
    })
}

/// The IPC error kind of a join or set up on a computer that is set up (T10.8l).
pub const ALREADY_SET_UP_KIND: &str = "already_set_up";

/// What a join or set up on a computer that is set up is told (`already_set_up` in
/// `fixtures/ui/sync_copy_cases.json`; the phone's is `phone.already_paired`).
pub const ALREADY_SET_UP_COPY: &str =
    "This computer is already set up for sync. Remove it from sync first, then join again.";

/// Joins the vault with a pairing code, unless this computer is set up already: the set-up
/// check and the join run under the host's lifecycle lock
/// ([`earshot_runtime::sync::SyncHost::join_unless_set_up`], T10.8l), then the thread starts.
///
/// # Errors
/// [`IpcError::invalid`] for an address the rule refuses; kind [`ALREADY_SET_UP_KIND`] on a
/// computer that is set up (nothing is sent either way); fixed copy of the problem.
pub fn join(
    services: &Services,
    host: &SyncHost,
    address: &str,
    code: &str,
) -> Result<SyncView, IpcError> {
    check_address(address).map_err(address_error)?;
    joined(
        services,
        host,
        host.join_unless_set_up(services, address, code),
    )
}

/// Turns sync on or off. Off stops the thread and keeps every row, the key and the token.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_on(services: &Services, host: &SyncHost, on: bool) -> Result<SyncView, IpcError> {
    earshot_runtime::sync::set_sync_on(services, on).map_err(sync_error)?;
    if on {
        host.start_if_on(services);
    } else {
        host.stop_soon();
    }
    view(services, host)
}

/// Turns voiceprint sync on or off.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_voiceprints(
    services: &Services,
    host: &SyncHost,
    on: bool,
) -> Result<SyncView, IpcError> {
    earshot_runtime::sync::set_sync_voiceprints(services, on).map_err(sync_error)?;
    host.nudge();
    view(services, host)
}

/// Turns Dictionary sync on or off (on: rows for the words here, and every earlier row read).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_dictionary(
    services: &Services,
    host: &SyncHost,
    on: bool,
) -> Result<SyncView, IpcError> {
    earshot_runtime::sync::set_sync_dictionary(services, on).map_err(sync_error)?;
    host.nudge();
    view(services, host)
}

/// Turns "Write summaries for my other computers" on or off; the next presence says so.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_offer_summaries(
    services: &Services,
    host: &SyncHost,
    on: bool,
) -> Result<SyncView, IpcError> {
    earshot_runtime::sync::set_offer_summaries(services, on).map_err(sync_error)?;
    host.nudge();
    view(services, host)
}

/// Sets this computer's name as the other computers show it; empty goes back to the computer's
/// own name. The shared rename, [`earshot_views::sync::set_device_name_then_read`]: a stored
/// name answers success even when the read after it fails, and the name goes out with the next
/// presence beat (no tick is asked for: a tick sends no presence, T10.8q).
///
/// # Errors
/// [`IpcError::invalid`] for a name the shared rule refuses; fixed copy of a store failure before
/// the write. Nothing is stored either way.
pub fn set_device_name(
    services: &Services,
    host: &SyncHost,
    name: &str,
) -> Result<SyncView, IpcError> {
    set_device_name_reading(services, name, || view(services, host))
}

/// [`set_device_name`] with the view read by `read` (a test seam: the read after the write can
/// fail on its own).
fn set_device_name_reading(
    services: &Services,
    name: &str,
    read: impl Fn() -> Result<SyncView, IpcError>,
) -> Result<SyncView, IpcError> {
    set_device_name_then_read(services, name, read, rename_error)
}

fn rename_error(refused: RenameRefused) -> IpcError {
    match refused {
        RenameRefused::TooLong => IpcError::invalid(DEVICE_NAME_TOO_LONG),
        RenameRefused::Sync(p) => sync_error(p),
    }
}

/// Removes this computer from sync (the thread first, then the server and what it kept;
/// [`earshot_runtime::sync::SyncHost::remove_this_device`]).
///
/// # Errors
/// Fixed copy of the problem; nothing is deleted when the server cannot be told.
pub fn remove(services: &Services, host: &SyncHost) -> Result<SyncView, IpcError> {
    host.remove_this_device(services).map_err(sync_error)?;
    view(services, host)
}

/// A device id as [`SyncDeviceView::id`] gives it (a UUID, as the summary helper list's ids).
fn parse_device_id(id: &str) -> Option<earshot_core::identity::DeviceId> {
    serde_json::from_value(serde_json::Value::String(id.to_owned())).ok()
}

/// Another computer was removed (T11.6c).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SyncRemovedView {
    /// The computers left, or `None` when they could not be listed after the removal (the page
    /// asks again; the removal itself happened).
    pub devices: Option<Vec<SyncDeviceView>>,
}

/// Removes another computer from the vault (T11.6c): the server revokes its token and drops
/// its presence; its synced rows stay. Returns the computers left. This computer leaves only
/// through [`remove`].
///
/// # Errors
/// [`IpcError::invalid`] with [`NOT_ANOTHER_DEVICE`] for this computer's id or one that is not
/// an id, with nothing sent; fixed copy of the problem. Once the server has revoked it, the
/// answer is a success whatever the list does.
pub fn remove_other(
    services: &Services,
    host: &SyncHost,
    id: &str,
) -> Result<SyncRemovedView, IpcError> {
    remove_other_then(services, host, id, || devices(services, host))
}

/// [`remove_other`] with the list read after the removal given (a test seam).
fn remove_other_then(
    services: &Services,
    host: &SyncHost,
    id: &str,
    list: impl FnOnce() -> Result<Vec<SyncDeviceView>, IpcError>,
) -> Result<SyncRemovedView, IpcError> {
    let device = parse_device_id(id)
        .filter(|d| *d != services.store().device())
        .ok_or_else(|| IpcError::invalid(NOT_ANOTHER_DEVICE))?;
    earshot_runtime::sync::remove_other_device(services, host.vault(), device)
        .map_err(sync_error)?;
    Ok(SyncRemovedView {
        devices: list().ok(),
    })
}

fn host(state: &tauri::State<'_, Arc<SyncHost>>) -> Arc<SyncHost> {
    Arc::clone(state)
}

/// The Sync page's view.
#[tauri::command]
#[specta::specta]
pub async fn sync_view(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || view(&services, &host)).await
}

/// The vault's devices (asks the server).
#[tauri::command]
#[specta::specta]
pub async fn sync_devices(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<Vec<SyncDeviceView>, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || devices(&services, &host)).await
}

/// Sets this computer up as the first device with the server's setup secret.
#[tauri::command]
#[specta::specta]
pub async fn set_up_sync(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    address: String,
    setup_secret: String,
) -> Result<SyncView, IpcError> {
    let services = match state.services() {
        Ok(s) => s,
        Err(e) => {
            crate::credentials::wipe_string(setup_secret);
            return Err(e);
        }
    };
    let host = host(&sync);
    blocking(move || {
        let out = set_up(&services, &host, &address, &setup_secret);
        crate::credentials::wipe_string(setup_secret);
        out
    })
    .await
}

/// A pairing code for adding another device.
#[tauri::command]
#[specta::specta]
pub async fn offer_sync_code(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<SyncCodeView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || offer_code(&services, &host)).await
}

/// Joins the vault with a pairing code shown on another device.
#[tauri::command]
#[specta::specta]
pub async fn join_sync(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    address: String,
    code: String,
) -> Result<SyncView, IpcError> {
    let services = match state.services() {
        Ok(s) => s,
        Err(e) => {
            crate::credentials::wipe_string(code);
            return Err(e);
        }
    };
    let host = host(&sync);
    blocking(move || {
        let out = join(&services, &host, &address, &code);
        crate::credentials::wipe_string(code);
        out
    })
    .await
}

/// Turns sync on or off.
#[tauri::command]
#[specta::specta]
pub async fn set_sync_on(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    on: bool,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || set_on(&services, &host, on)).await
}

/// Turns voiceprint sync on or off.
#[tauri::command]
#[specta::specta]
pub async fn set_sync_voiceprints(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    on: bool,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || set_voiceprints(&services, &host, on)).await
}

/// Turns Dictionary sync on or off.
#[tauri::command]
#[specta::specta]
pub async fn set_sync_dictionary(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    on: bool,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || set_dictionary(&services, &host, on)).await
}

/// Turns "Write summaries for my other computers" on or off.
#[tauri::command]
#[specta::specta]
pub async fn set_sync_offer_summaries(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    on: bool,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || set_offer_summaries(&services, &host, on)).await
}

/// Sets this computer's name as the other computers show it.
#[tauri::command]
#[specta::specta]
pub async fn set_sync_device_name(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    name: String,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || set_device_name(&services, &host, &name)).await
}

/// Asks for a sync now.
#[tauri::command]
#[specta::specta]
pub async fn sync_now(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || {
        host.sync_now(&services);
        view(&services, &host)
    })
    .await
}

/// Removes this computer from sync.
#[tauri::command]
#[specta::specta]
pub async fn remove_sync_device(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
) -> Result<SyncView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || remove(&services, &host)).await
}

/// Removes another computer from sync; returns the computers left when they can be listed.
#[tauri::command]
#[specta::specta]
pub async fn remove_other_sync_device(
    state: tauri::State<'_, AppState>,
    sync: tauri::State<'_, Arc<SyncHost>>,
    id: String,
) -> Result<SyncRemovedView, IpcError> {
    let services = state.services()?;
    let host = host(&sync);
    blocking(move || remove_other(&services, &host, &id)).await
}

#[cfg(test)]
#[path = "sync_settings_tests.rs"]
mod tests;
