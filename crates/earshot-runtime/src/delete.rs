//! Deleting a meeting (T6.26), the explicit command the UI calls.
//!
//! [`Services::delete_meeting`] removes, through [`earshot_store::Store::delete_meeting`]:
//! - the audio files (each file before its row) and any stray `.part` in the meeting's
//!   audio folder;
//! - every syncable row of the meeting, as tombstones with their content cleared (the
//!   deletion syncs; transcript text, names and summaries do not survive it);
//! - its export records (the Obsidian note itself is the user's and stays in the vault);
//! - every device-local record keyed by it (any [`crate::local::MeetingRecord`]: live speech
//!   stretches, live speaker windows, echo locks and reports, pass backends, export
//!   fingerprints), and the same records of other meetings that are already deleted or
//!   gone (a withdrawn session, a meeting deleted before its cleanup ran) unless a job holds
//!   them;
//! - its summary requests' offload clock readings in the `offload-times` record (T12.70);
//! - then a truncating checkpoint, so with `secure_delete` none of it survives in free pages
//!   or the WAL.
//!
//! People and their voiceprints are shared across meetings and stay (the owner, T9.1u): only
//! [`crate::edit::remove_person`], from the Speakers page, deletes a name and a voice, and
//! [`crate::edit::forget_person_voices`] a voice alone. The meeting's own record of speaker
//! centroids goes with it.
//!
//! # Concurrency
//!
//! Live sessions, final passes and exports hold a [`crate::MeetingLease`] on their meeting;
//! a deletion while one is held is refused with the retryable
//! [`RuntimeError::MeetingBusy`], and a job cannot start on a meeting while its deletion
//! runs. Across processes (no shared lease table) the store is the guard: the final pass's
//! write transaction refuses a deleted meeting, the summary's already does, and an export
//! skips one; a device-local record written by another process just after a deletion is
//! swept by the next deletion.

use std::collections::BTreeSet;
use std::sync::Arc;

use earshot_core::identity::EntityId;
use earshot_core::model::MeetingRepo;
use earshot_store::MeetingDeletion;

use crate::{RuntimeError, Services};

impl Services {
    /// Deletes `meeting` (module docs). Deleting a meeting that is already deleted cleans
    /// up anything left behind (a zero report when nothing was).
    ///
    /// # Errors
    /// [`RuntimeError::MeetingBusy`] (retryable) while a live session, final pass or export
    /// holds the meeting or another deletion of it runs; [`RuntimeError::Store`] for an
    /// unknown meeting (`Repo(MissingParent)`), a file that cannot be removed, or a
    /// checkpoint blocked by another connection (`Busy`, retryable: the deletion is
    /// committed).
    pub fn delete_meeting(&self, meeting: EntityId) -> Result<MeetingDeletion, RuntimeError> {
        let _claim = self.begin_deletion(meeting)?;
        let clock = Arc::clone(&self.clock);
        let mut db = self.store();
        // Leases are read under the store lock on purpose: a job cannot lease a meeting and
        // write its records between this snapshot and the sweep below. The activity lock is a
        // leaf lock (nothing takes another lock while holding it), so taking it here, inside the
        // store lock, cannot deadlock.
        let leased = self.leased_meetings();
        // Records of other meetings whose rows are deleted or missing and that no job holds.
        let mut gone = BTreeSet::new();
        for key in db.local_keys()? {
            if let Some(m) = crate::local::meeting_of(&key)
                && m != meeting
                && !leased.contains(&m)
                && !gone.contains(&m)
                // A row that does not read is judged by its `deleted` column alone (T14.26), so
                // another meeting's damage never stops this deletion.
                && match db.meeting(m) {
                    Ok(row) => row.is_none_or(|row| row.meta.deleted),
                    Err(_) => db.meeting_reads_deleted(m)?,
                }
            {
                gone.insert(m);
            }
        }
        let (store, hlc) = db.parts();
        let deleted = store.delete_meeting(&self.data, meeting, hlc, &*clock, &mut |key| {
            crate::local::meeting_of(key).is_some_and(|m| m == meeting || gone.contains(&m))
        });
        // Offload's clock readings of its requests live in one device record for every meeting,
        // so they go here, once the meeting reads deleted: after a deletion that worked, or one
        // whose checkpoint was `Busy` after its commit. A deletion that failed before its
        // transaction keeps them: a meeting still there must not lose them (a closed request
        // would be handed again). A step that read them earlier cannot write them back
        // (`offload::store_step_times`).
        if deleted.is_ok() || db.meeting_reads_deleted(meeting)? {
            db.transaction(|tx| crate::offload::forget_meeting_times(tx, meeting))?;
        }
        Ok(deleted?)
    }
}

/// How long the device that recorded a meeting may go without calling the relay before a meeting
/// it has not finished can be deleted here (T10.8t, the owner, 2026-11-30): a judgement, chosen
/// because a phone sends nothing while Earshot is not in front, even mid-recording. In seconds,
/// the relay's clock.
pub const STUCK_AFTER_S: u64 = 7 * 24 * 60 * 60;

/// The most this device's own row in the relay's list may say it was last seen, in seconds. The
/// relay stamps the caller before it answers, so this device's own age is always about 0 in a
/// list it has just fetched: the check guards only against a list that does not hold this
/// device, or one fetched before a stamp (T10.8t review). A judgement, with room for a slow
/// answer and a second boundary.
pub const OWN_SEEN_BOUND_S: u64 = 60;

/// How far the recording device's age may exceed the time since it registered before the age
/// counts as implausible, in seconds (T10.8t re-review): a judgement, one day, for the gap
/// between this device's clock and the relay's. An implausible age counts as seen.
pub const REGISTERED_SLACK_S: u64 = 24 * 60 * 60;

/// One device as the relay listed it (T10.8t).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    /// The device.
    pub device: earshot_core::identity::DeviceId,
    /// Seconds since it last called the relay (the relay's clock).
    pub seen_s_ago: u64,
    /// When it registered (Unix seconds, the relay's clock); 0 when unreadable.
    pub joined_unix_s: u64,
}

/// What this device knows of sync for [`stuck_case`] (T10.8t), read by [`sync_facts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFacts {
    /// Sync is off here, or this device is not set up for sync.
    Off,
    /// The vault's registered devices as the relay listed them (revoked ones are not listed),
    /// with this device's own id and its clock when the list was read.
    Devices {
        /// This device.
        here: earshot_core::identity::DeviceId,
        /// This device's clock when the list was read (Unix seconds).
        now_unix_s: u64,
        /// Each listed device.
        list: Vec<Listed>,
    },
    /// The list could not be read (the relay did not answer, it did not parse, a store or vault
    /// error): no case applies, so the refusal stays.
    Unknown,
}

/// Why a meeting not finished on another device can be deleted here after all (T10.8t); each is
/// a question with "Delete" and "Keep". `None` from [`stuck_case`]: the refusal stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckCase {
    /// The device that recorded it was removed from sync (revoked).
    Removed,
    /// The device that recorded it has not called the relay for [`STUCK_AFTER_S`] or more.
    NotSeen,
    /// Sync is off here, or this device is not set up.
    SyncOff,
}

/// The rule (T10.8t), clock-free: `origin` is the meeting's recording device. A list is credible
/// only when it holds this device with an age of at most [`OWN_SEEN_BOUND_S`]; any other list is
/// unknown. On a credible list a device missing from it was revoked, and one listed whose last
/// call is at least [`STUCK_AFTER_S`] ago has not synced for a week, unless that age is
/// implausible: an unreadable (0) or future registration, or an age above the time since it
/// registered plus [`REGISTERED_SLACK_S`], counts as seen (the coordinator's rule: an implausible
/// age refuses the deletion; it only ever turns NotSeen into no case). Unknown is never a case.
/// A computer that was itself removed from sync cannot read the list, so it gets
/// [`SyncFacts::Unknown`] and keeps the refusal until sync is turned off here.
#[must_use]
pub fn stuck_case(
    origin: earshot_core::identity::DeviceId,
    facts: &SyncFacts,
) -> Option<StuckCase> {
    match facts {
        SyncFacts::Off => Some(StuckCase::SyncOff),
        SyncFacts::Unknown => None,
        SyncFacts::Devices {
            here,
            now_unix_s,
            list,
        } => {
            let credible = list
                .iter()
                .any(|d| d.device == *here && d.seen_s_ago <= OWN_SEEN_BOUND_S);
            if !credible {
                return None;
            }
            match list.iter().find(|d| d.device == origin) {
                None => Some(StuckCase::Removed),
                Some(d) if d.seen_s_ago >= STUCK_AFTER_S && plausible(d, *now_unix_s) => {
                    Some(StuckCase::NotSeen)
                }
                Some(_) => None,
            }
        }
    }
}

/// Whether `d`'s age can be believed: registered at a readable time not after `now_unix_s`, and
/// not seen longer ago than it has been registered, give or take [`REGISTERED_SLACK_S`].
fn plausible(d: &Listed, now_unix_s: u64) -> bool {
    d.joined_unix_s != 0
        && d.joined_unix_s <= now_unix_s
        && d.seen_s_ago <= (now_unix_s - d.joined_unix_s).saturating_add(REGISTERED_SLACK_S)
}

/// What sync says now, for [`stuck_case`]: [`SyncFacts::Off`] when sync is off or `vault` holds
/// no secrets, else the relay's device list from `devices` (the host's
/// `SyncHost::list_devices`) with this device's clock (the services clock, Unix seconds); any
/// error is [`SyncFacts::Unknown`] ([`facts_of`]). Takes the store lock briefly and holds none
/// while `devices` asks the relay.
///
/// The host's `list_devices` (`SyncClient::vault_devices`) makes two requests to the relay, the
/// device list and then presence, one after the other. Each is bounded by the sync client's
/// request timeout (60 s) per hop over at most earshot-net's `MAX_REDIRECTS + 1` (11) hops, so a
/// relay that accepts connections and never answers can hold the deletion question for up to
/// 2 x 11 x 60 s (22 minutes) in the worst case, about 2 minutes with no redirects; a relay
/// that refuses connections, or a name that does not resolve, answers at once with
/// [`SyncFacts::Unknown`].
pub fn sync_facts(
    services: &Services,
    vault: &dyn crate::sync::SyncVault,
    devices: impl FnOnce() -> Result<Vec<crate::sync::SyncDevice>, crate::sync::SyncProblem>,
) -> SyncFacts {
    let (here, on) = {
        let db = services.store();
        (db.device(), crate::sync::sync_settings(&db).map(|s| s.on))
    };
    let now_unix_s = services.clock.now_unix_ms() / 1000;
    facts_of(here, now_unix_s, on, vault.has(), devices)
}

/// [`sync_facts`]' decision over what it read (a seam for tests): sync off, or on with no
/// secrets, is [`SyncFacts::Off`]; on and set up reads the list; any error, the switch's or
/// the vault's or the list's (one that does not parse included), is [`SyncFacts::Unknown`],
/// never [`SyncFacts::Off`].
pub fn facts_of<E1, E2>(
    here: earshot_core::identity::DeviceId,
    now_unix_s: u64,
    on: Result<bool, E1>,
    has: Result<bool, E2>,
    devices: impl FnOnce() -> Result<Vec<crate::sync::SyncDevice>, crate::sync::SyncProblem>,
) -> SyncFacts {
    match (on, has) {
        (Ok(false), _) | (Ok(true), Ok(false)) => SyncFacts::Off,
        (Ok(true), Ok(true)) => match devices() {
            Ok(list) => SyncFacts::Devices {
                here,
                now_unix_s,
                list: list
                    .into_iter()
                    .map(|d| Listed {
                        device: d.device,
                        seen_s_ago: d.seen_s_ago,
                        joined_unix_s: d.joined_unix_s,
                    })
                    .collect(),
            },
            Err(_) => SyncFacts::Unknown,
        },
        _ => SyncFacts::Unknown,
    }
}
impl Services {
    /// Whether `meeting` is not finished on another device yet may be deleted here, through its own
    /// question only (T10.8t; a folder's delete-with-meetings never asks this), and why: only for a meeting [`Services::deletion_activity`] reads as
    /// [`crate::MeetingActivity::UnfinishedElsewhere`], by [`stuck_case`] over its recording
    /// device and `facts` (asked only then, so no other deletion asks the relay).
    ///
    /// # Errors
    /// Store errors.
    pub fn stuck_deletion(
        &self,
        meeting: EntityId,
        facts: &dyn Fn() -> SyncFacts,
    ) -> Result<Option<StuckCase>, RuntimeError> {
        if self.deletion_activity(meeting)? != Some(crate::MeetingActivity::UnfinishedElsewhere) {
            return Ok(None);
        }
        let Some(origin) = self
            .store()
            .meeting(meeting)?
            .map(|m| m.meta.origin_device_id)
        else {
            return Ok(None);
        };
        Ok(stuck_case(origin, &facts()))
    }
}

#[cfg(test)]
#[path = "delete_tests.rs"]
mod tests;
