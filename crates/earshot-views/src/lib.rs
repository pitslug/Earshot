//! What Earshot's screens read about meetings, shared by the desktop app and the Android app
//! (T10.2b1, the owner 2026-11-28: one copy for both, not a phone-only one).
//!
//! The builders read the store through `earshot_runtime` without its engines, so they build
//! for the phone. They return [`ViewError`], which each app maps to its own IPC error, and they
//! report damaged rows through [`DamageReport`], which each app implements over its own state:
//! no app state lives here (the damage scans, [`damage::Scans`], are built and owned by each
//! app). The types derive `specta::Type`: the desktop generates the shared TypeScript bindings
//! from them, so a type's name and doc comments are part of the contract.

#![forbid(unsafe_code)]

pub mod damage;
pub mod detail;
pub mod keep_local;
mod list;
mod meeting;
pub mod offload;
pub mod speakers;
pub mod summary_order;
pub mod sync;

pub use list::{MeetingListItem, MeetingListView, MeetingState, meeting_list};
pub use meeting::{CaptureMode, backend_label, needs_name};

use earshot_core::identity::EntityId;
use earshot_runtime::RuntimeError;

// ---- what both apps' IPC errors share (T10.2b1a) ----
//
// Each app has its own IPC error type, with the field names in
// `fixtures/ui/ipc_error_shape.json` (pinned by a test in each app). The kinds the shared UI
// chooses a screen or copy by exist only here; so does copy both apps say in the same words.

/// The error kind of an unknown or deleted meeting.
pub const MEETING_NOT_FOUND_KIND: &str = "meeting_not_found";

/// What both apps say about an unknown or deleted meeting.
pub const MEETING_NOT_FOUND_COPY: &str = "This meeting no longer exists.";

/// What both apps say to a start while a recording is going (the desktop since T14.9, the
/// phone's recording screen since T10.4h).
pub const ALREADY_RECORDING_COPY: &str =
    "A meeting is already recording. Stop it before you start another.";

/// The error kind of an id the app sent that is not one (a hyphenated UUID).
pub const INVALID_ID_KIND: &str = "invalid_id";

/// What both apps say about an id they cannot read.
pub const INVALID_ID_COPY: &str = "The app sent an id it cannot read.";

/// The error kind of a database saved by a newer Earshot; the UI shows its own screen for it.
pub const NEWER_DATA_KIND: &str = "newer_data";

/// What the app says when its database was saved by a newer Earshot (T9.5c): the store is
/// not touched, and every command fails with kind [`NEWER_DATA_KIND`].
pub const NEWER_DATA_COPY: &str =
    "This data was saved by a newer version of Earshot. Install the latest version to open it.";

/// The error kind of a data folder that could not be opened at start (T9.23); the UI shows its
/// own screen for it. Each app words its own copy (a computer, a phone).
pub const DATA_FOLDER_KIND: &str = "data_folder";

/// Why a view could not be built. Each app turns it into its own IPC error.
#[derive(Debug)]
pub enum ViewError {
    /// The meeting asked for is unknown or deleted.
    NotFound,
    /// An id the app sent is not one (a hyphenated UUID): [`INVALID_ID_KIND`].
    InvalidId,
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
            Self::InvalidId => f.write_str("an id that is not one"),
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
    /// The persons (the Speakers panel's name fields).
    People,
    /// Damaged parts of one meeting (a meeting page that could not be read).
    Meeting(EntityId),
}

/// Where a view reports the damaged rows it read past (T14.65): the app's damage scans. A view
/// reports and goes on; it never fails for a damaged row and never names one.
pub trait DamageReport {
    /// A read met `count` damaged rows in `scope` (0 means none and may be ignored).
    fn report(&self, scope: DamageScope, count: usize);
}

#[cfg(test)]
mod testutil;
