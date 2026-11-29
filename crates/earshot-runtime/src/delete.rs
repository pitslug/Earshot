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

/// What this device knows of sync for [`stuck_case`] (T10.8t), read by [`sync_facts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFacts {
    /// Sync is off here, or this device is not set up for sync.
    Off,
    /// The vault's registered devices (revoked ones are not listed), each with the seconds
    /// since it last called the relay (the relay's clock: a presence beat, a push or a pull).
    Devices(Vec<(earshot_core::identity::DeviceId, u64)>),
    /// The list could not be read (the relay did not answer, a store or vault error): no case
    /// applies, so the refusal stays.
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

/// The rule (T10.8t), clock-free: `origin` is the meeting's recording device. A device missing
/// from a list that was read was revoked; one listed whose last call is at least
/// [`STUCK_AFTER_S`] ago has not synced for a week; unknown is never either.
#[must_use]
pub fn stuck_case(
    origin: earshot_core::identity::DeviceId,
    facts: &SyncFacts,
) -> Option<StuckCase> {
    match facts {
        SyncFacts::Off => Some(StuckCase::SyncOff),
        SyncFacts::Unknown => None,
        SyncFacts::Devices(devices) => match devices.iter().find(|(d, _)| *d == origin) {
            None => Some(StuckCase::Removed),
            Some((_, seen_s_ago)) if *seen_s_ago >= STUCK_AFTER_S => Some(StuckCase::NotSeen),
            Some(_) => None,
        },
    }
}

/// What sync says now, for [`stuck_case`]: [`SyncFacts::Off`] when sync is off or `vault` holds
/// no secrets, else the relay's device list from `devices` (the host's
/// `SyncHost::list_devices`); any error is [`SyncFacts::Unknown`]. Takes the store lock briefly
/// and holds none while `devices` asks the relay.
pub fn sync_facts(
    services: &Services,
    vault: &dyn crate::sync::SyncVault,
    devices: impl FnOnce() -> Result<Vec<crate::sync::SyncDevice>, crate::sync::SyncProblem>,
) -> SyncFacts {
    let on = {
        let db = services.store();
        crate::sync::sync_settings(&db).map(|s| s.on)
    };
    match (on, vault.has()) {
        (Ok(false), _) | (Ok(true), Ok(false)) => SyncFacts::Off,
        (Ok(true), Ok(true)) => match devices() {
            Ok(list) => {
                SyncFacts::Devices(list.into_iter().map(|d| (d.device, d.seen_s_ago)).collect())
            }
            Err(_) => SyncFacts::Unknown,
        },
        _ => SyncFacts::Unknown,
    }
}

impl Services {
    /// Whether `meeting` is not finished on another device yet may be deleted here (T10.8t), and
    /// why: only for a meeting [`Services::deletion_activity`] reads as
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
