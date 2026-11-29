//! Finishing a meeting whose cleanup did not complete (T10.4m): a recording the app stopped
//! during, whose audio start-up recovery adopted, or a meeting whose cleanup was stopped, failed
//! or left. The meeting's page offers Finish while the meeting reads Unprocessed and nothing on
//! the phone cleans it up now; Finish runs the in-person cleanup again on the stored meeting,
//! under the rules a recording's cleanup runs by (the phone's `Finisher`, `phone_meeting.rs`: the
//! queue, the watch, the phone's readings, no summary, its models taken through
//! `ModelJobs::without_removal`).
//!
//! Everything here is tested on the host through the [`Finisher`] and spawn seams:
//! - [`Cleaning`] is the one record of which meetings a cleanup runs on now, a recording's
//!   (claimed from its start) or a finish's, so a second finish of one meeting is never started
//!   and the page shows the finish while either runs;
//! - [`FinishJobs::start`] prepares the finish on the caller's thread (a refusal answers the
//!   press: [`finish_refusal`]), then runs the cleanup on a thread of its own and keeps how it
//!   ended for [`FinishJobs::view`], written before the claim ends, so a view never reads the
//!   finish ended with its result still to come.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use earshot_core::identity::EntityId;
use earshot_runtime::RuntimeError;
use serde::Serialize;

use crate::record_screen::{CleanupEnd, CleanupFn, cleanup_note};
use crate::{PhoneError, Spawn};

/// What the phone says when a meeting is already finished or another job is on it.
pub const FINISH_NOT_NEEDED_COPY: &str = "This meeting does not need finishing now.";
/// What the phone says when the models a finish needs are not all on the phone.
pub const FINISH_MODELS_MISSING_COPY: &str = "Earshot needs its speech models to finish this \
     meeting. Download them in Settings, under Models, then try again.";
/// What the phone says when a finish could not start for any other reason.
pub const FINISH_FAILED_COPY: &str = "Earshot could not finish this meeting. Try again.";
/// What a finish command answers on a build without the phone's meetings.
pub const FINISH_NOT_HERE_COPY: &str = "Finishing a meeting works only on the phone.";

/// The meetings a cleanup runs on now (module docs).
#[derive(Debug, Default)]
pub struct Cleaning(Mutex<BTreeSet<EntityId>>);

impl Cleaning {
    /// Claims `meeting` until the claim is dropped; `None` while another claim holds it.
    pub fn claim(self: &Arc<Self>, meeting: EntityId) -> Option<CleaningClaim> {
        let fresh = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(meeting);
        fresh.then(|| CleaningClaim {
            cleaning: Arc::clone(self),
            meeting,
        })
    }

    /// Whether a cleanup runs on `meeting` now.
    pub fn holds(&self, meeting: EntityId) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&meeting)
    }
}

/// A meeting's place in [`Cleaning`], given back when dropped.
#[derive(Debug)]
pub struct CleaningClaim {
    cleaning: Arc<Cleaning>,
    meeting: EntityId,
}

impl Drop for CleaningClaim {
    fn drop(&mut self) {
        self.cleaning
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.meeting);
    }
}

/// What prepares a finish (the phone's meetings; tests' fakes).
pub trait Finisher: Send + Sync + 'static {
    /// Checks that `meeting` is unfinished, plans it on the phone's readings, takes its models
    /// in use and its place in the queue, and gives the cleanup to run; a refusal in fixed copy.
    ///
    /// # Errors
    /// Fixed copy ([`finish_refusal`], [`FINISH_NOT_NEEDED_COPY`]).
    fn prepare_finish(&self, meeting: EntityId) -> Result<CleanupFn, PhoneError>;
}

/// What the meeting's page shows of its finish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneFinishView {
    /// A cleanup runs on the meeting now (a finish, or the cleanup after its recording).
    pub finishing: bool,
    /// How this app's last finish of it ended, when it did not finish it (fixed copy).
    pub problem: Option<String>,
}

/// A refusal to finish in the phone's words: missing models, an unknown meeting, else a failed
/// finish (retryable when the error is).
#[must_use]
pub fn finish_refusal(e: &RuntimeError) -> PhoneError {
    if e.is_missing_models() {
        return PhoneError::new("models_missing", FINISH_MODELS_MISSING_COPY, false);
    }
    if let RuntimeError::Edit(earshot_runtime::edit::EditError::MeetingNotFound(_)) = e {
        return PhoneError::new(
            earshot_views::MEETING_NOT_FOUND_KIND,
            earshot_views::MEETING_NOT_FOUND_COPY,
            false,
        );
    }
    PhoneError::new("internal", FINISH_FAILED_COPY, e.is_retryable())
}

/// The refusal of a meeting that is not unfinished now.
#[must_use]
pub fn not_needed() -> PhoneError {
    PhoneError::new("not_unfinished", FINISH_NOT_NEEDED_COPY, false)
}

/// The phone's finishes (module docs).
pub struct FinishJobs {
    cleaning: Arc<Cleaning>,
    /// How each meeting's last finish ended, when it left something to say.
    ended: Arc<Mutex<BTreeMap<EntityId, &'static str>>>,
    spawn: Spawn,
}

impl FinishJobs {
    /// Finishes over `cleaning` (shared with the recordings' cleanups), each run on a thread
    /// started by `spawn`.
    #[must_use]
    pub fn new(cleaning: Arc<Cleaning>, spawn: Spawn) -> Self {
        Self {
            cleaning,
            ended: Arc::default(),
            spawn,
        }
    }

    /// What the page shows of `meeting`'s finish now.
    #[must_use]
    pub fn view(&self, meeting: EntityId) -> PhoneFinishView {
        // The result is written before the claim ends: read the claim first, so a view that
        // reads it ended also reads its result.
        let finishing = self.cleaning.holds(meeting);
        let problem = self
            .ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&meeting)
            .map(|p| (*p).to_owned());
        PhoneFinishView {
            finishing,
            problem: if finishing { None } else { problem },
        }
    }

    /// Starts finishing `meeting` with `finisher`: prepared here, run on a thread of its own.
    /// A meeting a cleanup already runs on starts nothing and answers that it is finishing.
    ///
    /// # Errors
    /// The finisher's refusal (nothing runs).
    pub fn start(
        &self,
        finisher: &dyn Finisher,
        meeting: EntityId,
    ) -> Result<PhoneFinishView, PhoneError> {
        let Some(claim) = self.cleaning.claim(meeting) else {
            return Ok(self.view(meeting));
        };
        self.forget(meeting);
        let cleanup = finisher.prepare_finish(meeting)?;
        let ended = Arc::clone(&self.ended);
        let note = move |end: CleanupEnd| {
            if let Some(text) = cleanup_note(end) {
                ended
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(meeting, text);
            }
        };
        let failed = note.clone();
        // The claim ends after the result is written, on the thread or, when the thread cannot
        // start, here.
        let held = Arc::new(Mutex::new(Some(claim)));
        let release = Arc::clone(&held);
        let body = Box::new(move || {
            let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup))
                .unwrap_or(CleanupEnd::Failed);
            note(end);
            release
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        });
        if (self.spawn)("earshot-meeting-finish", body).is_err() {
            // The body (with the cleanup's models) is gone with the refusal.
            failed(CleanupEnd::Failed);
            held.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
        Ok(self.view(meeting))
    }

    fn forget(&self, meeting: EntityId) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&meeting);
    }
}

#[cfg(test)]
#[path = "finish_meeting/tests.rs"]
mod tests;
