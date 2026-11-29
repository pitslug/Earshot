//! What the Sync page reads (T11.3a; docs/sync.md section 7), shared by the desktop and the
//! phone (T10.8b; moved from the desktop's `sync_settings`, which keeps its commands and
//! re-exports what its own code uses).
//!
//! No view carries the vault key, the device token, the setup secret, or a pairing code once it
//! is used: the page gets counts, times, fixed copy and the device names the user gave. Errors
//! reach a window only as fixed copy chosen by the problem's word ([`problem_copy`],
//! [`command_copy`]), pinned to `fixtures/ui/sync_copy_cases.json`, which the UI mock reads.

use earshot_runtime::Services;
use earshot_runtime::sync::{SyncDevice, SyncHost, SyncOverview, SyncProblem};
use serde::Serialize;
use specta::Type;

use crate::offload::computer_writer_label;

/// Shown when the last sync left one queued item unsent because it cannot be sealed (T14.43:
/// over the size limit, or holding an audio file's signature); names no content
/// (`refused_note.one` in `fixtures/ui/sync_copy_cases.json`).
pub const REFUSED_NOTE_ONE: &str = "1 item on this computer cannot be synced because it is too large or looks like audio, so it was not sent. Your other computers do not get it. Everything else syncs as usual.";

/// [`REFUSED_NOTE_ONE`] for more than one item; `{count}` is the number (`refused_note.many`).
pub const REFUSED_NOTE_MANY: &str = "{count} items on this computer cannot be synced because they are too large or look like audio, so they were not sent. Your other computers do not get them. Everything else syncs as usual.";

/// The note for `count` queued items the last sync could not seal ([`REFUSED_NOTE_ONE`],
/// [`REFUSED_NOTE_MANY`]); `None` for none. Fixed copy and a count, never what an item holds.
#[must_use]
pub fn refused_note(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some(REFUSED_NOTE_ONE.to_owned()),
        n => Some(REFUSED_NOTE_MANY.replace("{count}", &n.to_string())),
    }
}

/// Fixed copy for each problem (the words in `fixtures/ui/sync_copy_cases.json`).
#[must_use]
pub fn problem_copy(problem: SyncProblem) -> &'static str {
    match problem {
        SyncProblem::Unreachable => "The sync server could not be reached. Earshot will try again.",
        SyncProblem::Server => {
            "The sync server gave an answer Earshot does not understand. Earshot will try again."
        }
        SyncProblem::UnknownDevice => {
            "This computer was removed from sync. Remove it here, then join again with a pairing code."
        }
        SyncProblem::KeyMismatch => {
            "This sync server already belongs to other devices. Join it with a pairing code from one of them."
        }
        SyncProblem::UpdateNeeded => {
            "Another device uses a newer Earshot. Update Earshot on this computer to keep syncing."
        }
        SyncProblem::SlowDown => "Too many tries. Wait a minute, then try again.",
        SyncProblem::TooLarge => {
            "Something was too large for the sync server. Earshot will try again."
        }
        SyncProblem::ClockAhead => {
            "Some changes on this computer are dated more than a day in the future, so they were not sent. Check the date and time on this computer and on the sync server. Earshot will try again."
        }
        SyncProblem::BadSecret => "That setup secret is not the server's.",
        SyncProblem::NoSlot => {
            "That pairing code is not one the server holds. It may be used or out of date: show a new one on the other device."
        }
        SyncProblem::BadCode => "That is not a pairing code. Check it and type it again.",
        SyncProblem::DeviceExists => {
            "This computer is already registered with the server. Set it up with the server's setup secret instead."
        }
        SyncProblem::Address => {
            "The sync server's address is not usable. Remove this computer from sync and set it up again."
        }
        SyncProblem::Vault => {
            "This computer's sync key is missing. Remove this computer from sync and set it up again."
        }
        SyncProblem::Store => {
            "Earshot could not read or save its own data for sync. It will try again."
        }
        SyncProblem::Internal => "Something went wrong inside sync. Restart Earshot to try again.",
    }
}

/// Fixed copy for a button press that failed (the words in the table's `command_problems`).
/// [`problem_copy`] is the status line's, which may say Earshot will try again: nothing retries
/// a button press, so these say what to do instead.
#[must_use]
pub fn command_copy(problem: SyncProblem) -> &'static str {
    match problem {
        SyncProblem::Unreachable => {
            "The sync server could not be reached. Check the address and try again."
        }
        SyncProblem::Server => {
            "The sync server gave an answer Earshot does not understand. Check the address and try again."
        }
        SyncProblem::TooLarge => "Something was too large for the sync server. Try again.",
        SyncProblem::ClockAhead => {
            "Some changes on this computer are dated more than a day in the future, so they were not sent. Check the date and time on this computer and on the sync server, then try again."
        }
        SyncProblem::Store => "Earshot could not read or save its own data for sync. Try again.",
        other => problem_copy(other),
    }
}

/// What the Sync page shows. Never a key, token, setup secret or used pairing code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SyncView {
    /// A key and token are stored: this computer is set up.
    pub set_up: bool,
    /// Sync is on.
    pub on: bool,
    /// The sync thread is running now.
    pub running: bool,
    /// Voiceprints sync.
    pub voiceprints: bool,
    /// Dictionary words sync (T11.3e; on unless turned off).
    pub dictionary: bool,
    /// The server's address, when one is stored and usable.
    pub address: Option<String>,
    /// Why a stored address is not usable (fixed copy).
    pub address_problem: Option<String>,
    /// When sync last finished without a problem (Unix ms).
    pub last_success_unix_ms: Option<u64>,
    /// The last problem (fixed copy).
    pub problem: Option<String>,
    /// Whether that problem stopped sync until something is done.
    pub stopped: bool,
    /// Rows from other devices that could not be read, in all.
    pub unreadable: u64,
    /// Rows changed here and not yet sent (damaged ones the last sync skipped and ones it could
    /// not seal left out).
    pub waiting: u64,
    /// [`refused_note`] when the last sync left queued rows unsent because they cannot be sealed
    /// (too large, or holding an audio file's signature): fixed copy with their count (T14.43).
    pub refused_note: Option<String>,
    /// Rows from other devices held for later.
    pub held: u64,
    /// "Write summaries for my other computers" (T11.3db).
    pub offers_summaries: bool,
    /// This computer's name as the other computers show it (T11.3db).
    pub device_name: String,
}

/// The page's view of `o`, with whether the sync thread runs now.
#[must_use]
pub fn view_of(o: SyncOverview, running: bool) -> SyncView {
    let (address, address_problem) = match o.settings.address {
        Some(Ok(url)) => (Some(url.as_str().trim_end_matches('/').to_owned()), None),
        Some(Err(why)) => (None, Some(why.copy().to_owned())),
        None => (None, None),
    };
    SyncView {
        set_up: o.set_up,
        on: o.settings.on,
        running,
        voiceprints: o.settings.voiceprints,
        dictionary: o.settings.dictionary,
        address,
        address_problem,
        last_success_unix_ms: o.status.last_success_unix_ms,
        problem: o.status.problem.map(|p| problem_copy(p).to_owned()),
        stopped: o.status.problem.is_some_and(SyncProblem::stops),
        unreadable: o.status.unreadable,
        waiting: o.waiting,
        refused_note: refused_note(o.status.refused),
        held: o.held,
        offers_summaries: o.settings.offers_summaries,
        device_name: o.settings.device_name,
    }
}

/// The page's view now.
///
/// # Errors
/// The problem of a store or credential failure; each app gives it its own error.
pub fn view(services: &Services, host: &SyncHost) -> Result<SyncView, SyncProblem> {
    let overview = earshot_runtime::sync::sync_overview(services, &*host.vault())?;
    Ok(view_of(overview, host.running()))
}

/// One device of the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct SyncDeviceView {
    /// Whether it is this computer.
    pub this_device: bool,
    /// Its name from its presence (`None` until it sends one this computer can read).
    pub name: Option<String>,
    /// Whether it is online now (its presence is at most 150 s old and does not say gone).
    pub online: bool,
    /// Whether it is recording now.
    pub recording: bool,
    /// Whether it writes summaries for the other computers (T11.3db).
    pub offers_summaries: bool,
    /// The kind of writer it uses, as the page names it (fixed copy,
    /// [`crate::offload::computer_writer_label`]); `None` when it does not offer summaries.
    pub writer: Option<String>,
    /// Its whole id (hyphenated UUID, as the summary helper list gives it): what
    /// the desktop's `remove_other_sync_device` command names. Not a secret (the server lists it to every device of
    /// the vault).
    pub id: String,
    /// The first eight hex digits of its id.
    pub short_id: String,
    /// When it joined (Unix seconds, the server's clock).
    pub joined_unix_s: u64,
    /// Seconds since it last reached the server.
    pub seen_s_ago: u64,
}

/// The page's row for `d`.
#[must_use]
pub fn device_view(d: SyncDevice) -> SyncDeviceView {
    SyncDeviceView {
        this_device: d.this_device,
        name: d.name,
        online: d.online,
        recording: d.recording,
        offers_summaries: d.offers_summaries,
        writer: d
            .writer_kind
            .map(|k| computer_writer_label(k, d.model_place).to_owned()),
        id: d.device.to_string(),
        short_id: d.short_id,
        joined_unix_s: d.joined_unix_s,
        seen_s_ago: d.seen_s_ago,
    }
}

/// The refusal of an id that is not another computer of the vault (the table's
/// `remove_other.not_another`, `fixtures/ui/sync_copy_cases.json`).
pub const NOT_ANOTHER_DEVICE: &str =
    "That is not another of your computers. To remove this computer, use Remove this computer.";

/// The refusal of a name over [`MAX_DEVICE_NAME`](earshot_runtime::sync::MAX_DEVICE_NAME)
/// characters (the table's `device_name_too_long`, `fixtures/ui/sync_copy_cases.json`).
pub const DEVICE_NAME_TOO_LONG: &str = "The name can have at most 64 characters.";

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
