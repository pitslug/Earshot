//! Deleting a meeting (T12.38): what the delete question says, and the deletion itself, which may
//! first stop the meeting's finishing.
//!
//! A meeting whose final pass or summary runs or waits is deleted only after the user agreed to
//! stop that work: [`delete`] cancels it through [`MeetingDriver::cancel_finishing`] (T9.9's one
//! token), then tries `Services::delete_meeting` until the meeting's leases are gone, at most
//! [`STOP_WAIT`]. A thread left behind (T9.22) keeps its `Processing` lease until it ends or the
//! app restarts, so such a meeting is refused with [`NEEDS_RESTART`]: nothing records a deletion
//! for the next start. A meeting still recording is refused ([`RECORDING`]), and so is one not
//! finished on another device ([`UNFINISHED_ELSEWHERE`], T10.8h; a tombstone pulled from it
//! still deletes it, through `Services::delete_meeting`). A re-transcription
//! or re-summary running on it is stopped the same way once the user agreed (T12.41: through
//! [`JobRunner::cancel`], then the job's thread ends); without that agreement the deletion is
//! refused naming the job ([`job_copy`]).

use std::sync::Arc;
use std::time::{Duration, Instant};

use earshot_core::identity::EntityId;
use earshot_runtime::delete::{StuckCase, SyncFacts};
use earshot_runtime::{MeetingActivity, RuntimeError, Services};
use serde::Serialize;
use specta::Type;
use tauri::State;

use crate::detail::parse_id;
use crate::ipc::{AppState, IpcError, blocking};
use crate::jobs::{JobKind, JobRunner};
use crate::meeting::MeetingDriver;
use crate::sync_settings::SyncHost;

/// What deleting a meeting means now, for the delete question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum DeleteAsk {
    /// Nothing works on it: the plain question.
    Free,
    /// Its final pass or summary runs or waits: deleting stops that first.
    StopsFinishing,
    /// It is still recording: not deletable until the recording stops.
    Recording,
    /// A re-transcription runs on it: deleting stops it first (T12.41).
    Retranscribing,
    /// A re-summary runs on it: deleting stops it first (T12.41).
    Resummarising,
    /// Work Earshot gave up on (T9.22) still holds it: not deletable until Earshot restarts.
    NeedsRestart,
    /// It has not finished on another device (T10.8h): not deletable here until its length
    /// arrives through sync; that device can delete it, and its deletion reaches here.
    UnfinishedElsewhere,
    /// Not finished on another device, and that device was removed from sync (T10.8t): asked
    /// with "Delete" and "Keep".
    StuckRemoved,
    /// Not finished on another device, which has not synced for a week (T10.8t): asked.
    StuckNotSeen,
    /// Not finished on another device, and sync is off or not set up here (T10.8t): asked.
    StuckSyncOff,
}

/// The longest [`delete`] waits for a cancelled finishing to let go of the meeting. A judgement:
/// work that answers its cancel ends in well under a second, but a model load cannot be
/// interrupted; past it the deletion is refused as retryable ([`STILL_STOPPING`]), the work
/// already cancelled.
pub const STOP_WAIT: Duration = Duration::from_secs(15);

/// How often [`delete`] tries again while the cancelled work lets go.
const RETRY: Duration = Duration::from_millis(50);

/// The refusal of a meeting still recording.
pub const RECORDING: &str = "This meeting is still recording. Stop the recording first, then \
     delete the meeting.";

/// The refusal of a meeting not finished on another device (T10.8h, the owner's words of
/// 2026-11-30).
pub const UNFINISHED_ELSEWHERE: &str = "This meeting is still being recorded on another \
     device. Delete it there, or after it finishes.";

/// The refusal of a meeting whose finishing runs, when the user did not agree to stop it.
pub const FINISHING: &str = "This meeting is still being finished. Delete it again to stop that \
     work and delete the meeting.";

/// The refusal of a meeting whose cancelled finishing has not let go within [`STOP_WAIT`].
pub const STILL_STOPPING: &str = "Earshot is still stopping the work on this meeting, so it was \
     not deleted yet. Try again in a minute.";

/// The refusal of a meeting a thread left behind still holds (T9.22).
pub const NEEDS_RESTART: &str = "Earshot could not stop earlier work on this meeting, and that \
     work still holds it. Restart Earshot, then delete the meeting.";

/// The refusal of a meeting with a job running, when the user did not agree to stop it.
#[must_use]
pub fn job_copy(job: JobKind) -> &'static str {
    match job {
        JobKind::Retranscribe => {
            "This meeting is being transcribed again. Delete it again to stop that and delete \
             the meeting."
        }
        JobKind::Resummarise => {
            "This meeting is being summarised again. Delete it again to stop that and delete \
             the meeting."
        }
    }
}

/// What deleting `meeting` means now. A deleted or unknown meeting is [`DeleteAsk::Free`]: the
/// deletion itself says so. `facts` (production: [`sync_facts`]) is asked only for a meeting
/// not finished on another device, whose case the runtime decides (T10.8t,
/// `Services::stuck_deletion`).
///
/// # Errors
/// Store errors.
pub fn ask(
    svc: &Services,
    driver: &MeetingDriver,
    jobs: &JobRunner,
    meeting: EntityId,
    facts: &dyn Fn() -> SyncFacts,
) -> Result<DeleteAsk, IpcError> {
    let activity = svc.deletion_activity(meeting)?;
    if activity == Some(MeetingActivity::Recording) {
        return Ok(DeleteAsk::Recording);
    }
    // Not deleted here while it has not finished there (T10.8h), unless a T10.8t case applies;
    // no job can hold it.
    if activity == Some(MeetingActivity::UnfinishedElsewhere) {
        return Ok(match svc.stuck_deletion(meeting, facts)? {
            None => DeleteAsk::UnfinishedElsewhere,
            Some(StuckCase::Removed) => DeleteAsk::StuckRemoved,
            Some(StuckCase::NotSeen) => DeleteAsk::StuckNotSeen,
            Some(StuckCase::SyncOff) => DeleteAsk::StuckSyncOff,
        });
    }
    if let Some(job) = jobs.running_job(meeting) {
        return Ok(match job {
            JobKind::Retranscribe => DeleteAsk::Retranscribing,
            JobKind::Resummarise => DeleteAsk::Resummarising,
        });
    }
    // Not recording, and its thread runs: past its recording, including the moment between the
    // session's lease swap and the thread opening its cancel (review of T12.38).
    if driver.owns(&meeting.to_string()) {
        return Ok(DeleteAsk::StopsFinishing);
    }
    Ok(match activity {
        // No meeting thread and no job, yet something works on it: a thread left behind.
        Some(MeetingActivity::Processing | MeetingActivity::Waiting) => DeleteAsk::NeedsRestart,
        // Recording and not finished elsewhere were answered above.
        None
        | Some(
            MeetingActivity::Recording
            | MeetingActivity::UnfinishedElsewhere
            | MeetingActivity::Interrupted
            | MeetingActivity::Unprocessed
            | MeetingActivity::Ready,
        ) => DeleteAsk::Free,
    })
}

fn refused(kind: &str, message: &str, retryable: bool) -> IpcError {
    IpcError {
        kind: kind.into(),
        message: message.into(),
        retryable,
    }
}

/// What the user agreed to in the delete question, carried by the deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Agreed {
    /// To stop the meeting's finishing or job first ("Stop and delete").
    pub stop_finishing: bool,
    /// To a T10.8t question's "Delete" (the meeting goes from every device).
    pub stuck: bool,
}

/// Deletes `meeting`; when its finishing or a job on it runs and `stop_finishing` is set, cancels
/// that first and waits up to `wait` for it to let go (production: [`STOP_WAIT`]). A meeting not
/// finished on another device is deleted only in a T10.8t case and only with `agreed_stuck`
/// (the user answered that case's own question); otherwise it is refused as T10.8h refuses it.
///
/// # Errors
/// `meeting_recording`, `meeting_unfinished_elsewhere` (T10.8h) and `meeting_needs_restart` as
/// [`ask`] says; `meeting_finishing` and
/// `meeting_job` (retryable) while its finishing or a job runs and `stop_finishing` is not set;
/// `meeting_stopping` (retryable) when the cancelled work has not let go within `wait`; anything
/// `Services::delete_meeting` refuses.
pub fn delete(
    svc: &Services,
    driver: &MeetingDriver,
    jobs: &JobRunner,
    meeting: EntityId,
    agreed: Agreed,
    wait: Duration,
    facts: &dyn Fn() -> SyncFacts,
) -> Result<(), IpcError> {
    let Agreed {
        stop_finishing,
        stuck: agreed_stuck,
    } = agreed;
    match ask(svc, driver, jobs, meeting, facts)? {
        // A T10.8t case, decided again now, deleted only when the user answered that case's own
        // question with "Delete" (`agreed_stuck`): a plain question never deletes a meeting on
        // every device (T10.8t review).
        DeleteAsk::StuckRemoved | DeleteAsk::StuckNotSeen | DeleteAsk::StuckSyncOff
            if agreed_stuck =>
        {
            svc.delete_meeting(meeting)?;
            Ok(())
        }
        DeleteAsk::Free => {
            svc.delete_meeting(meeting)?;
            Ok(())
        }
        DeleteAsk::Recording => Err(refused("meeting_recording", RECORDING, false)),
        DeleteAsk::UnfinishedElsewhere
        | DeleteAsk::StuckRemoved
        | DeleteAsk::StuckNotSeen
        | DeleteAsk::StuckSyncOff => Err(refused(
            earshot_views::speakers::UNFINISHED_ELSEWHERE_KIND,
            UNFINISHED_ELSEWHERE,
            false,
        )),
        DeleteAsk::Retranscribing if !stop_finishing => Err(refused(
            "meeting_job",
            job_copy(JobKind::Retranscribe),
            true,
        )),
        DeleteAsk::Resummarising if !stop_finishing => {
            Err(refused("meeting_job", job_copy(JobKind::Resummarise), true))
        }
        DeleteAsk::NeedsRestart => Err(refused("meeting_needs_restart", NEEDS_RESTART, false)),
        DeleteAsk::StopsFinishing if !stop_finishing => {
            Err(refused("meeting_finishing", FINISHING, true))
        }
        DeleteAsk::StopsFinishing | DeleteAsk::Retranscribing | DeleteAsk::Resummarising => {
            // Bounded, not cancellable: a window closed meanwhile does not end it early, and the
            // command returns within `wait` plus one try whatever happens (review of T12.38).
            let id = meeting.to_string();
            let started = Instant::now();
            loop {
                // Again on every round: in the moment before the meeting's thread opens its
                // cancel there is nothing to reach yet, and a second cancel changes nothing.
                driver.cancel_finishing(&id);
                // A job is cancelled the same way (T12.41); a job's thread lets go of its lease
                // before it ends.
                jobs.cancel(meeting);
                // Only once the meeting's thread and any job's have ended: it may not hold a lease
                // yet, and it lets go of its own leases before it ends.
                if !driver.owns(&id) && jobs.running_job(meeting).is_none() {
                    match svc.delete_meeting(meeting) {
                        Ok(_) => return Ok(()),
                        Err(RuntimeError::MeetingBusy(_)) => {}
                        Err(e) => return Err(e.into()),
                    }
                    // Work that still holds it was left behind: no need to wait any longer.
                    if matches!(
                        svc.deletion_activity(meeting)?,
                        Some(MeetingActivity::Processing | MeetingActivity::Waiting)
                    ) {
                        return Err(refused("meeting_needs_restart", NEEDS_RESTART, false));
                    }
                }
                if started.elapsed() >= wait {
                    return Err(refused("meeting_stopping", STILL_STOPPING, true));
                }
                std::thread::sleep(RETRY);
            }
        }
    }
}

/// What deleting `meeting` means now, for the delete question.
#[tauri::command]
#[specta::specta]
pub async fn meeting_deletion(
    state: State<'_, AppState>,
    driver: State<'_, MeetingDriver>,
    jobs: State<'_, JobRunner>,
    sync: State<'_, Arc<SyncHost>>,
    meeting: String,
) -> Result<DeleteAsk, IpcError> {
    let services = state.services()?;
    let meeting = parse_id(&meeting)?;
    let (driver, jobs) = (driver.inner().clone(), jobs.inner().clone());
    let host: Arc<SyncHost> = Arc::clone(&sync);
    blocking(move || {
        ask(&services, &driver, &jobs, meeting, &|| {
            sync_facts(&services, &host)
        })
    })
    .await
}

/// Deletes `meeting` with its audio, transcript and summaries. With `stop_finishing`, a final
/// pass, summary, re-transcription or re-summary that runs on it is stopped first
/// (`meeting_finishing` or `meeting_job` without it). Refused while it records
/// (`meeting_recording`), while it has not finished on another device
/// (`meeting_unfinished_elsewhere`, also for a T10.8t case without `stuck`, the agreement to that
/// case's own question) and while work given up on still holds it (`meeting_needs_restart`).
#[tauri::command]
#[specta::specta]
pub async fn delete_meeting(
    state: State<'_, AppState>,
    driver: State<'_, MeetingDriver>,
    jobs: State<'_, JobRunner>,
    sync: State<'_, Arc<SyncHost>>,
    meeting: String,
    stop_finishing: bool,
    stuck: bool,
) -> Result<(), IpcError> {
    let services = state.services()?;
    let meeting = parse_id(&meeting)?;
    let (driver, jobs) = (driver.inner().clone(), jobs.inner().clone());
    let host: Arc<SyncHost> = Arc::clone(&sync);
    blocking(move || {
        delete(
            &services,
            &driver,
            &jobs,
            meeting,
            Agreed {
                stop_finishing,
                stuck,
            },
            STOP_WAIT,
            &|| sync_facts(&services, &host),
        )
    })
    .await
}

/// What sync says now for a T10.8t case (`earshot_runtime::delete::sync_facts`): the sync
/// switch, this computer's vault and the server's device list through the host's page client.
#[must_use]
pub fn sync_facts(services: &Services, host: &SyncHost) -> SyncFacts {
    earshot_runtime::delete::sync_facts(services, &*host.vault(), || host.list_devices(services))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The questions of T10.8t are shown by the UI from the shared table alone; Rust pins the
    // owner's words to that table here.
    /// The question for [`DeleteAsk::StuckRemoved`] (T10.8t, the owner's words of 2026-11-30).
    const STUCK_REMOVED: &str = "The device that recorded this meeting was removed from sync, so \
         it can't finish here. If you delete it here, it is also deleted on that device if it rejoins \
         sync, recording included. Delete it?";

    /// The question for [`DeleteAsk::StuckNotSeen`] (T10.8t, the owner's words).
    const STUCK_NOT_SEEN: &str = "The device that recorded this meeting hasn't synced for over a \
         week. If you delete it here, it is also deleted on that device the next time it syncs, \
         recording included. Delete it?";

    /// The question for [`DeleteAsk::StuckSyncOff`] (T10.8t, the owner's words).
    const STUCK_SYNC_OFF: &str = "Sync is off, so this meeting can't finish here. If you delete \
         it and turn sync on again, it is also deleted on the device that recorded it, recording \
         included. Delete it?";

    #[test]
    fn delete_copy_matches_the_shared_table() {
        // The UI's question and the mock check the same table (`deleteQuestion.test.ts`).
        let table: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/ui/delete_copy_cases.json"
        ))
        .unwrap();
        let copy = |key: &str| table[key].as_str().unwrap().to_owned();
        assert_eq!(copy("recording"), RECORDING);
        assert_eq!(copy("unfinished_elsewhere"), UNFINISHED_ELSEWHERE);
        assert_eq!(copy("stuck_removed"), STUCK_REMOVED);
        assert_eq!(copy("stuck_not_seen"), STUCK_NOT_SEEN);
        assert_eq!(copy("stuck_sync_off"), STUCK_SYNC_OFF);
        assert_eq!(copy("finishing"), FINISHING);
        assert_eq!(copy("still_stopping"), STILL_STOPPING);
        assert_eq!(copy("needs_restart"), NEEDS_RESTART);
        assert_eq!(copy("retranscribing"), job_copy(JobKind::Retranscribe));
        assert_eq!(copy("resummarising"), job_copy(JobKind::Resummarise));
    }
}
