//! What Earshot's screens read about meetings, shared by the desktop app and the Android app
//! (T10.2b1, the owner 2026-11-28: one copy for both, not a phone-only one).
//!
//! The builders read the store through `earshot_runtime` without its engines, so they build
//! for the phone. They return [`ViewError`], which each app maps to its own IPC error, and they
//! report damaged rows through [`DamageReport`], which each app implements over its own state:
//! no app state lives here. The types derive `specta::Type`: the desktop generates the shared
//! TypeScript bindings from them, so a type's name and doc comments are part of the contract.

#![forbid(unsafe_code)]

mod list;
mod meeting;

pub use list::{MeetingListItem, MeetingListView, MeetingState, meeting_list};
pub use meeting::{CaptureMode, backend_label, needs_name};

use earshot_runtime::RuntimeError;

/// Why a view could not be built. Each app turns it into its own IPC error.
#[derive(Debug)]
pub enum ViewError {
    /// The meeting asked for is unknown or deleted.
    NotFound,
    /// The runtime failed (the store, a lock).
    Runtime(RuntimeError),
}

impl From<RuntimeError> for ViewError {
    fn from(e: RuntimeError) -> Self {
        Self::Runtime(e)
    }
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("the meeting is unknown or deleted"),
            Self::Runtime(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ViewError {}

/// Which figure of the app's last damage scan a report is compared with (docs/sync-spec.md
/// 17.3). Only the scopes the views report; the desktop maps each to its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageScope {
    /// Every damaged row.
    Total,
    /// Meetings and folders (the meeting list).
    MeetingsAndFolders,
}

/// Where a view reports the damaged rows it read past (T14.65): the app's damage scans. A view
/// reports and goes on; it never fails for a damaged row and never names one.
pub trait DamageReport {
    /// A read met `count` damaged rows in `scope` (0 means none and may be ignored).
    fn report(&self, scope: DamageScope, count: usize);
}

#[cfg(test)]
mod testutil;
