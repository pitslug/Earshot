//! What the Sync page reads (T11.3a; docs/sync.md section 7), shared by the desktop and the
//! phone (T10.8b; moved from the desktop's `sync_settings`, which keeps its commands and
//! re-exports what its own code uses).
//!
//! No view carries the vault key, the device token, the setup secret, or a pairing code once it
//! is used: the page gets counts, times, fixed copy and the device names the user gave. Errors
//! reach a window only as fixed copy chosen by the problem's word ([`problem_copy`],
//! [`command_copy`]), pinned to `fixtures/ui/sync_copy_cases.json`, which the UI mock reads.
//!
//! The copy says "this computer". The phone (T10.8d) chooses [`Wording::Phone`]: the same copy
//! wherever it names no device, and the table's `phone` entries where it does
//! ([`problem_copy_in`], [`command_copy_in`], [`refused_note_in`], [`address_copy_in`]).

use earshot_runtime::Services;
use earshot_runtime::sync::{AddressRefused, SyncDevice, SyncHost, SyncOverview, SyncProblem};
use serde::Serialize;
use specta::Type;

use crate::offload::computer_writer_label;

/// Shown when the last sync left one queued item unsent because it cannot be sealed (T14.43:
/// over the size limit, or holding an audio file's signature); names no content
/// (`refused_note.one` in `fixtures/ui/sync_copy_cases.json`).
pub const REFUSED_NOTE_ONE: &str = "1 item on this computer cannot be synced because it is too large or looks like audio, so it was not sent. Your other computers do not get it. Everything else syncs as usual.";

/// [`REFUSED_NOTE_ONE`] for more than one item; `{count}` is the number (`refused_note.many`).
pub const REFUSED_NOTE_MANY: &str = "{count} items on this computer cannot be synced because they are too large or look like audio, so they were not sent. Your other computers do not get them. Everything else syncs as usual.";

/// Which device the copy speaks of: the desktop's "this computer" or the phone's "this phone"
/// (T10.8d). The app chooses; nothing else differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wording {
    /// The desktop app.
    Computer,
    /// The phone app.
    Phone,
}

/// [`REFUSED_NOTE_ONE`] on the phone (`phone.refused_note.one`).
pub const PHONE_REFUSED_NOTE_ONE: &str = "1 item on this phone cannot be synced because it is too large or looks like audio, so it was not sent. Your other devices do not get it. Everything else syncs as usual.";

/// [`REFUSED_NOTE_MANY`] on the phone (`phone.refused_note.many`).
pub const PHONE_REFUSED_NOTE_MANY: &str = "{count} items on this phone cannot be synced because they are too large or look like audio, so they were not sent. Your other devices do not get them. Everything else syncs as usual.";

/// The note for `count` queued items the last sync could not seal ([`REFUSED_NOTE_ONE`],
/// [`REFUSED_NOTE_MANY`]); `None` for none. Fixed copy and a count, never what an item holds.
#[must_use]
pub fn refused_note(count: u64) -> Option<String> {
    refused_note_in(count, Wording::Computer)
}

/// [`refused_note`] in `wording`.
#[must_use]
pub fn refused_note_in(count: u64, wording: Wording) -> Option<String> {
    let (one, many) = match wording {
        Wording::Computer => (REFUSED_NOTE_ONE, REFUSED_NOTE_MANY),
        Wording::Phone => (PHONE_REFUSED_NOTE_ONE, PHONE_REFUSED_NOTE_MANY),
    };
    match count {
        0 => None,
        1 => Some(one.to_owned()),
        n => Some(many.replace("{count}", &n.to_string())),
    }
}

/// The phone's words for the problems whose copy names the device (`phone.problems`); `None`
/// where the shared copy names none.
fn phone_problem(problem: SyncProblem) -> Option<&'static str> {
    Some(match problem {
        SyncProblem::UnknownDevice => {
            "This phone was removed from sync. Remove it here, then join again with a pairing code."
        }
        SyncProblem::UpdateNeeded => {
            "Another device uses a newer Earshot. Update Earshot on this phone to keep syncing."
        }
        SyncProblem::ClockAhead => {
            "Some changes on this phone are dated more than a day in the future, so they were not sent. Check the date and time on this phone and on the sync server. Earshot will try again."
        }
        SyncProblem::DeviceExists => {
            "This phone is already registered with the server. Remove it from sync on one of your computers, then join again with a new pairing code."
        }
        SyncProblem::Address => {
            "The sync server's address is not usable. Remove this phone from sync, then join again with a pairing code."
        }
        SyncProblem::Vault => {
            "This phone's sync key is missing. Remove this phone from sync, then join again with a pairing code."
        }
        _ => return None,
    })
}

/// [`problem_copy`] in `wording`.
#[must_use]
pub fn problem_copy_in(problem: SyncProblem, wording: Wording) -> &'static str {
    match wording {
        Wording::Phone => phone_problem(problem).unwrap_or_else(|| problem_copy(problem)),
        Wording::Computer => problem_copy(problem),
    }
}

/// [`command_copy`] in `wording` (`phone.command_problems`).
#[must_use]
pub fn command_copy_in(problem: SyncProblem, wording: Wording) -> &'static str {
    match (wording, problem) {
        (Wording::Phone, SyncProblem::ClockAhead) => {
            "Some changes on this phone are dated more than a day in the future, so they were not sent. Check the date and time on this phone and on the sync server, then try again."
        }
        (Wording::Phone, p) => phone_problem(p).unwrap_or_else(|| command_copy(p)),
        (Wording::Computer, p) => command_copy(p),
    }
}

/// An address refusal's copy in `wording` (`phone.address_not_https`): the runtime's
/// [`AddressRefused::copy`], except the http rule, which on the phone names no device.
#[must_use]
pub fn address_copy_in(refused: AddressRefused, wording: Wording) -> &'static str {
    match (wording, refused) {
        (Wording::Phone, AddressRefused::NotHttps) => "The address must start with https://.",
        (_, r) => r.copy(),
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
    view_of_in(o, running, Wording::Computer)
}

/// [`view_of`] in `wording`.
#[must_use]
pub fn view_of_in(o: SyncOverview, running: bool, wording: Wording) -> SyncView {
    let (address, address_problem) = match o.settings.address {
        Some(Ok(url)) => (Some(url.as_str().trim_end_matches('/').to_owned()), None),
        Some(Err(why)) => (None, Some(address_copy_in(why, wording).to_owned())),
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
        problem: o
            .status
            .problem
            .map(|p| problem_copy_in(p, wording).to_owned()),
        stopped: o.status.problem.is_some_and(SyncProblem::stops),
        unreadable: o.status.unreadable,
        waiting: o.waiting,
        refused_note: refused_note_in(o.status.refused, wording),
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
    view_in(services, host, Wording::Computer)
}

/// [`view`] in `wording`.
///
/// # Errors
/// As [`view`].
pub fn view_in(
    services: &Services,
    host: &SyncHost,
    wording: Wording,
) -> Result<SyncView, SyncProblem> {
    let overview = earshot_runtime::sync::sync_overview(services, &*host.vault())?;
    Ok(view_of_in(overview, host.running(), wording))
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

/// The one length rule for a device's own name (T11.3db, shared with the phone since T10.8q):
/// [`DEVICE_NAME_TOO_LONG`] when the trimmed name has more than
/// [`MAX_DEVICE_NAME`](earshot_runtime::sync::MAX_DEVICE_NAME) characters, else `None` (an empty
/// name is accepted: it goes back to the device's own name). The name itself is stored only
/// through [`earshot_runtime::sync::set_device_name`].
#[must_use]
pub fn device_name_refusal(name: &str) -> Option<&'static str> {
    (name.trim().chars().count() > earshot_runtime::sync::MAX_DEVICE_NAME)
        .then_some(DEVICE_NAME_TOO_LONG)
}

/// Why a device's name was not stored ([`set_device_name_then_read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameRefused {
    /// Over the length limit: [`DEVICE_NAME_TOO_LONG`].
    TooLong,
    /// The view read before the write, or the write itself, failed.
    Sync(SyncProblem),
}

/// A device's rename, the desktop's and the phone's (T11.3db, T10.8q): the shared length rule,
/// the view read before the write, the runtime's own setting (empty goes back to the device's own
/// name), then the view read again. A stored name answers success even when that last read fails:
/// the view read before, carrying the name the setting reads back. Each app passes its own `read`
/// and maps the refusal to its own error.
///
/// The name reaches the other devices with the next presence beat; nothing here asks for a tick,
/// because a tick sends no presence and a rename puts nothing in the outbox.
///
/// # Errors
/// [`RenameRefused`] through `refused`, or `read`'s own error before the write; nothing is stored
/// either way.
pub fn set_device_name_then_read<E>(
    services: &Services,
    name: &str,
    read: impl Fn() -> Result<SyncView, E>,
    refused: impl Fn(RenameRefused) -> E,
) -> Result<SyncView, E> {
    if device_name_refusal(name).is_some() {
        return Err(refused(RenameRefused::TooLong));
    }
    let before = read()?;
    earshot_runtime::sync::set_device_name(services, name)
        .map_err(|p| refused(RenameRefused::Sync(p)))?;
    Ok(read().unwrap_or_else(|_| SyncView {
        // What `sync_settings` reads back for the name just stored.
        device_name: earshot_runtime::sync::clean_name(name)
            .unwrap_or_else(earshot_runtime::sync::computer_name),
        ..before
    }))
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
