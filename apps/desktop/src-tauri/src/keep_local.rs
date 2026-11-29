//! A meeting kept on this computer (T12.13) as the meeting detail shows it, and the one way
//! back to the summary writer (local to remote, never the other way). The rule and the record
//! live in `earshot_runtime::keep_local`; this module only maps them to the IPC types.

use earshot_runtime::Services;
use earshot_runtime::keep_local::allow_writer;
use tauri::State;

use earshot_core::identity::EntityId;
use earshot_runtime::edit::EditError;

use crate::detail::parse_id;
use crate::ipc::{AppState, IpcError, blocking};
use crate::jobs::JobRunner;
use crate::meeting::MeetingDriver;

#[cfg(test)]
#[path = "keep_local_tests.rs"]
mod tests;

/// The refusal of "Allow" while work Earshot gave up on (T9.22) still holds the meeting: that
/// work never finishes, so waiting would not help (T12.45).
pub const ALLOW_NEEDS_RESTART: &str = "Earshot could not stop earlier work on this meeting, and \
     that work keeps the summary on this computer. Restart Earshot, then allow the summary writer.";

/// Lets the summary writer summarise `meeting` from now on. Sends nothing: the next summary
/// does, when the user asks for it. `left_behind` says whether a meeting still being worked on
/// is held by work Earshot gave up on (`deletion::ask`'s `NeedsRestart`), which only a restart
/// ends.
///
/// # Errors
/// An unknown meeting or one still worked on (`detail::edit_error`); `meeting_needs_restart`
/// ([`ALLOW_NEEDS_RESTART`]) when that work was left behind; store errors.
pub fn allow(
    services: &Services,
    meeting: &str,
    left_behind: &dyn Fn(EntityId) -> bool,
) -> Result<(), IpcError> {
    let id = parse_id(meeting)?;
    allow_writer(services, id).map_err(|e| match e {
        earshot_runtime::RuntimeError::Edit(EditError::MeetingStillWorking(_))
            if left_behind(id) =>
        {
            IpcError::new("meeting_needs_restart", ALLOW_NEEDS_RESTART)
        }
        earshot_runtime::RuntimeError::Edit(e) => crate::detail::edit_error(&e),
        e => IpcError::from(e),
    })
}

/// "Allow": the meeting kept on this computer may be summarised by the summary writer from now
/// on (the UI asks first). Nothing is sent until the user re-summarises.
#[tauri::command]
#[specta::specta]
pub async fn allow_summary_writer(
    state: State<'_, AppState>,
    driver: State<'_, MeetingDriver>,
    jobs: State<'_, JobRunner>,
    meeting: String,
) -> Result<(), IpcError> {
    let services = state.services()?;
    let (driver, jobs) = (driver.inner().clone(), jobs.inner().clone());
    blocking(move || {
        let left_behind = |id: EntityId| {
            // Only `NeedsRestart` is read, so no sync facts are needed (T10.8t).
            crate::deletion::ask(&services, &driver, &jobs, id, &|| {
                earshot_runtime::delete::SyncFacts::Unknown
            })
            .is_ok_and(|a| a == crate::deletion::DeleteAsk::NeedsRestart)
        };
        allow(&services, &meeting, &left_behind)
    })
    .await
}
