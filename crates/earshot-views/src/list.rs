//! The meeting list (T7.2, T14.13, T14.64): every live meeting, newest first, with what is
//! happening to it.

use std::collections::{BTreeMap, BTreeSet};

use earshot_core::identity::EntityId;
use earshot_core::model::Meeting;
use earshot_runtime::{MeetingActivity, Services};
use serde::Serialize;
use specta::Type;

use crate::{DamageReport, DamageScope, ViewError};

/// Where a meeting is in its life ([`Services::meeting_activity`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum MeetingState {
    /// Being recorded.
    Recording,
    /// Recorded; the work after the meeting (final pass, summary) is running.
    Processing,
    /// Recorded; the work after the meeting waits for an older meeting's to end.
    Waiting,
    /// Recorded on another device and not finished there yet (T10.8h): that device may still
    /// be recording it or may have stopped without saving. Its rows synced in, its length not
    /// yet; it reads as any other meeting once its length arrives through sync.
    UnfinishedElsewhere,
    /// The recording never finished (the app or the computer stopped during the meeting);
    /// the live transcript up to then is kept.
    Interrupted,
    /// Recorded to the end, but the cleanup after the meeting did not run or did not finish:
    /// only the live draft exists.
    Unprocessed,
    /// Recorded and processed.
    Ready,
}

impl MeetingState {
    /// The state of a meeting with this activity.
    #[must_use]
    pub fn of(activity: MeetingActivity) -> Self {
        match activity {
            MeetingActivity::Recording => Self::Recording,
            MeetingActivity::Processing => Self::Processing,
            MeetingActivity::Waiting => Self::Waiting,
            MeetingActivity::UnfinishedElsewhere => Self::UnfinishedElsewhere,
            MeetingActivity::Interrupted => Self::Interrupted,
            MeetingActivity::Unprocessed => Self::Unprocessed,
            MeetingActivity::Ready => Self::Ready,
        }
    }
}

/// One row of the meeting list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MeetingListItem {
    /// Meeting id (hyphenated UUID).
    pub id: String,
    /// Title; empty until the user or a summary gives one.
    pub title: String,
    /// Start (Unix ms).
    pub started_at_ms: i64,
    /// Length in ms; `None` while recording (and for an interrupted recording).
    pub duration_ms: Option<u64>,
    /// Where it is in its life.
    pub state: MeetingState,
    /// The folder it is in (folder id), resolved by `earshot_runtime::folders`: `None` for no
    /// folder and for one that is deleted or unknown.
    pub folder_id: Option<String>,
    /// It has a current summary this device has not opened (T12.76,
    /// `earshot_runtime::summary_seen`).
    pub new_summary: bool,
    /// Its summary is being written on another computer: this device asked and the request is
    /// open, with no summary since (T14.66, `offload::meetings_waiting_shown`).
    pub summary_elsewhere: bool,
}

impl MeetingListItem {
    fn of(
        m: &Meeting,
        state: MeetingState,
        folder: Option<EntityId>,
        new_summary: bool,
        summary_elsewhere: bool,
    ) -> Self {
        Self {
            id: m.id.to_string(),
            title: m.title.clone(),
            started_at_ms: i64::try_from(m.started_unix_ms).unwrap_or(i64::MAX),
            duration_ms: m.duration_ms,
            state,
            folder_id: folder.map(|f| f.to_string()),
            new_summary,
            summary_elsewhere,
        }
    }
}

/// The meeting list (T14.64): the meetings. A damaged meeting or folder row on this computer is
/// left out and reported to the damage scans (T14.65, docs/sync-spec.md 17.3), which decide
/// the banner. Never names a damaged row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MeetingListView {
    /// The live meetings, newest first.
    pub meetings: Vec<MeetingListItem>,
}

/// The live meetings, newest first, each with its activity and resolved folder: one read of
/// the store under one lock (`Services::live_meetings`, T14.13), so a long list waits for the
/// store once and every row is from the same state of it. A meeting row that does not read is
/// left out and reported to `damage` (T14.64, T14.65), never failing the list.
///
/// # Errors
/// Store errors.
pub fn meeting_list(
    services: &Services,
    damage: &dyn DamageReport,
) -> Result<MeetingListView, ViewError> {
    // Every meeting's folder, read once with the first meeting, in the same lock, by the
    // one rule (`folders::meeting_folders_in`): never the raw `Meeting::folder_id`, so a
    // deleted or unknown folder reads as none.
    // A folder row that does not read is left out and counted (T14.64), so a meeting in it reads
    // as in no folder and the list says something was left out.
    let mut folders: Option<BTreeMap<EntityId, EntityId>> = None;
    let mut damaged_folders = 0;
    // The meetings written on another computer (T14.66), read once with the first meeting
    // through guarded readers: its damaged rows never fail the list.
    let mut elsewhere: Option<BTreeSet<EntityId>> = None;
    let mut damaged_requests = 0;
    let me = services.store().device();
    let read = services.live_meetings(|store, m| {
        let elsewhere = elsewhere.get_or_insert_with(|| {
            let (set, damaged) =
                earshot_runtime::offload::meetings_waiting_shown(&store.guarded_read(), me);
            damaged_requests = damaged;
            set
        });
        let away = elsewhere.contains(&m.id);
        let folders = match &mut folders {
            Some(read) => read,
            None => {
                let (map, damaged) = earshot_runtime::folders::meeting_folders_counted_in(store)?;
                damaged_folders = damaged;
                folders.insert(map)
            }
        };
        let folder = folders.get(&m.id).copied();
        let new_summary = earshot_runtime::summary_seen::has_new_summary(store, m.id)?;
        Ok((folder, new_summary, away))
    })?;
    let mut items: Vec<(u64, MeetingListItem)> = read
        .meetings
        .iter()
        .map(|(m, activity, (folder, new_summary, away))| {
            (
                m.started_unix_ms,
                MeetingListItem::of(m, MeetingState::of(*activity), *folder, *new_summary, *away),
            )
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
    if folders.is_none() {
        // No meeting was listed, so the folders were not read with one: read their count now.
        damaged_folders = services
            .store()
            .live_folders_or_damaged()
            .map_err(earshot_runtime::RuntimeError::from)?
            .1;
    }
    damage.report(
        DamageScope::MeetingsAndFolders,
        read.damaged.saturating_add(damaged_folders),
    );
    // Request and summary rows are not meeting or folder rows: against the total, so a damaged
    // row the last scan already counted asks for no new scan at every list read (T14.66).
    damage.report(DamageScope::Total, damaged_requests);
    Ok(MeetingListView {
        meetings: items.into_iter().map(|(_, i)| i).collect(),
    })
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
