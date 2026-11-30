//! Finishing a meeting whose cleanup did not complete (T10.4m): a recording the app stopped
//! during, whose audio start-up recovery adopted, or a meeting whose cleanup was stopped, failed
//! or left. The meeting's page offers Finish while the meeting reads Unprocessed, its recording
//! is on the phone and nothing on the phone cleans it up now; Finish runs the in-person cleanup
//! again on the stored meeting, under the rules a recording's cleanup runs by (the phone's
//! `Finisher`, `phone_meeting.rs`: the queue, the watch, the phone's readings, no summary, its
//! models taken through `ModelJobs::without_removal`, and the model the meeting was recorded
//! with, never a smaller one).
//!
//! Everything here is tested on the host through the [`Finisher`] and spawn seams:
//! - [`Cleaning`] is the one record of which meetings a cleanup runs on now, with its phase: a
//!   recording claims its meeting from its start ([`Phase::Recording`], so no finish can start on
//!   it) and moves to [`Phase::Cleaning`] once its recording has ended; a finish claims it in
//!   [`Phase::Cleaning`]. A second finish of one meeting is never started, and the page reads a
//!   meeting as finishing only in [`Phase::Cleaning`];
//! - [`FinishJobs::start`] prepares the finish on the caller's thread (a refusal answers the
//!   press), then runs the cleanup on a thread of its own and keeps how it ended for
//!   [`FinishJobs::view`], written before the claim ends, so a view never reads the finish ended
//!   with its result still to come.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use earshot_core::identity::EntityId;
use earshot_runtime::RuntimeError;
use serde::Serialize;

use crate::record_screen::{CleanupEnd, CleanupFn, LIBRARY_FALLBACK_COPY, cleanup_note, once_said};
use crate::{PhoneError, Spawn};

/// What the phone says when a meeting is already finished or another job is on it.
pub const FINISH_NOT_NEEDED_COPY: &str = "This meeting does not need finishing now.";
/// What the phone says when the models a finish needs are not all on the phone.
pub const FINISH_MODELS_MISSING_COPY: &str = "Earshot needs its speech models to finish this \
     meeting. Download them in Settings, under Models, then try again.";
/// What the phone says when the model the meeting was recorded with is not on the phone (a
/// finish never decodes it again with another model in its place).
pub const FINISH_RECORDED_MODEL_MISSING_COPY: &str = "Earshot needs the speech model this \
     meeting was recorded with to finish it. Download it in Settings, under Models, then try \
     again.";
/// What the phone says of a meeting that is not an in-person meeting (a call recorded elsewhere).
pub const FINISH_NOT_IN_PERSON_COPY: &str =
    "Earshot can finish only meetings recorded in the room on this phone.";
/// What the phone says of a meeting whose recording is not on the phone.
pub const FINISH_NO_AUDIO_COPY: &str =
    "This meeting's recording is not on this phone, so Earshot cannot finish it.";
/// What the phone says when a finish could not start for any other reason.
pub const FINISH_FAILED_COPY: &str = "Earshot could not finish this meeting. Try again.";
/// What a finish command answers on a build without the phone's meetings.
pub const FINISH_NOT_HERE_COPY: &str = "Finishing a meeting works only on the phone.";

/// Where a claimed meeting is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// It records: nothing finishes it, and the page shows no finish.
    Recording,
    /// Its cleanup runs (after its recording, or a finish).
    Cleaning,
}

/// The meetings a cleanup runs on now, or will once they stop recording (module docs).
/// The second field counts meetings starting (T10.8va): a recording before its meeting has an
/// id ([`Cleaning::starting`]).
#[derive(Debug, Default)]
pub struct Cleaning(Mutex<BTreeMap<EntityId, Phase>>, AtomicUsize);

impl Cleaning {
    /// Claims `meeting` in `phase` until the claim is dropped; `None` while another claim holds
    /// it.
    pub fn claim(self: &Arc<Self>, meeting: EntityId, phase: Phase) -> Option<CleaningClaim> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held.contains_key(&meeting) {
            return None;
        }
        held.insert(meeting, phase);
        Some(CleaningClaim {
            cleaning: Arc::clone(self),
            meeting,
        })
    }

    /// Whether any claim holds `meeting` now.
    pub fn holds(&self, meeting: EntityId) -> bool {
        self.phase(meeting).is_some()
    }

    /// Whether any claim holds any meeting now: a meeting records or is cleaned up (T10.8va: the
    /// background sync pass waits for the next run instead of competing with it).
    /// A meeting starting counts from [`Cleaning::starting`], before it has an id.
    pub fn any(&self) -> bool {
        self.1.load(Ordering::SeqCst) > 0
            || !self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
    }

    /// A meeting is starting (its microphone may be live already), until the guard is dropped:
    /// taken before the meeting starts and dropped once its Recording claim is held, or on a
    /// failed start, so [`Cleaning::any`] holds from the start on (T10.8va).
    pub fn starting(self: &Arc<Self>) -> StartingClaim {
        self.1.fetch_add(1, Ordering::SeqCst);
        StartingClaim(Arc::clone(self))
    }

    /// The phase of `meeting`'s claim, if any.
    pub fn phase(&self, meeting: EntityId) -> Option<Phase> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&meeting)
            .copied()
    }
}

/// A meeting starting, counted in [`Cleaning`] until dropped.
#[derive(Debug)]
pub struct StartingClaim(Arc<Cleaning>);

impl Drop for StartingClaim {
    fn drop(&mut self) {
        self.0.1.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A meeting's place in [`Cleaning`], given back when dropped.
#[derive(Debug)]
pub struct CleaningClaim {
    cleaning: Arc<Cleaning>,
    meeting: EntityId,
}

impl CleaningClaim {
    /// The meeting's recording has ended: its cleanup is what holds it now.
    pub fn recording_ended(&self) {
        if let Some(phase) = self
            .cleaning
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.meeting)
        {
            *phase = Phase::Cleaning;
        }
    }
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

/// A prepared finish: the cleanup to run, and a note to show beside it (fixed copy: a speech
/// library replaced by the processor's, as a recording start says).
pub struct Prepared {
    /// The cleanup.
    pub cleanup: CleanupFn,
    /// The note, if any.
    pub note: Option<&'static str>,
}

/// What prepares a finish (the phone's meetings; tests' fakes).
pub trait Finisher: Send + Sync + 'static {
    /// Checks that `meeting` is an unfinished in-person meeting with its recording here, plans it
    /// on the phone's readings, takes its models in use and its place in the queue, and gives the
    /// cleanup to run; a refusal in fixed copy.
    ///
    /// # Errors
    /// Fixed copy ([`finish_refusal`] and the other refusals here).
    fn prepare_finish(&self, meeting: EntityId) -> Result<Prepared, PhoneError>;
}

/// What a meeting's page shows of its finish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneFinishView {
    /// Its cleanup runs now (a finish, or the cleanup after its recording; never while it
    /// records).
    pub finishing: bool,
    /// How this app's last finish of it ended, when it did not finish it (fixed copy; only once
    /// nothing runs).
    pub problem: Option<String>,
    /// A note about this app's last finish of it (fixed copy).
    pub note: Option<String>,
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

/// The refusal of a meeting that is not an in-person meeting.
#[must_use]
pub fn not_in_person() -> PhoneError {
    PhoneError::new("not_in_person", FINISH_NOT_IN_PERSON_COPY, false)
}

/// The refusal of a meeting whose recording is not on the phone.
#[must_use]
pub fn no_audio() -> PhoneError {
    PhoneError::new("no_audio", FINISH_NO_AUDIO_COPY, false)
}

/// The refusal of a meeting whose recorded model is not on the phone.
#[must_use]
pub fn recorded_model_missing() -> PhoneError {
    PhoneError::new("models_missing", FINISH_RECORDED_MODEL_MISSING_COPY, false)
}

/// What this app last said of a meeting's finish.
#[derive(Debug, Default, Clone, Copy)]
struct Account {
    problem: Option<&'static str>,
    note: Option<&'static str>,
}

/// The phone's finishes (module docs).
pub struct FinishJobs {
    cleaning: Arc<Cleaning>,
    /// What each meeting's last finish left to say.
    accounts: Arc<Mutex<BTreeMap<EntityId, Account>>>,
    spawn: Spawn,
}

impl FinishJobs {
    /// Finishes over `cleaning` (shared with the recordings' cleanups), each run on a thread
    /// started by `spawn`.
    #[must_use]
    pub fn new(cleaning: Arc<Cleaning>, spawn: Spawn) -> Self {
        Self {
            cleaning,
            accounts: Arc::default(),
            spawn,
        }
    }

    /// What the page shows of `meeting`'s finish now.
    #[must_use]
    pub fn view(&self, meeting: EntityId) -> PhoneFinishView {
        // The result is written before the claim ends: read the claim first, so a view that
        // reads it ended also reads its result.
        let finishing = self.cleaning.phase(meeting) == Some(Phase::Cleaning);
        let account = self
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&meeting)
            .copied()
            .unwrap_or_default();
        PhoneFinishView {
            finishing,
            problem: account.problem.filter(|_| !finishing).map(str::to_owned),
            note: account.note.map(str::to_owned),
        }
    }

    /// Starts finishing `meeting` with `finisher`: prepared here, run on a thread of its own.
    /// A meeting a claim already holds (recording, or a cleanup running) starts nothing and
    /// answers as it is.
    ///
    /// # Errors
    /// The finisher's refusal (nothing runs).
    pub fn start(
        &self,
        finisher: &dyn Finisher,
        meeting: EntityId,
    ) -> Result<PhoneFinishView, PhoneError> {
        let Some(claim) = self.cleaning.claim(meeting, Phase::Cleaning) else {
            return Ok(self.view(meeting));
        };
        self.accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&meeting);
        let Prepared { cleanup, note } = finisher.prepare_finish(meeting)?;
        if note.is_some() {
            self.accounts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(meeting)
                .or_default()
                .note = note;
        }
        let accounts = Arc::clone(&self.accounts);
        // A replaced library is said once: the finish's note, when it said it, stands for both.
        let library_said = note == Some(LIBRARY_FALLBACK_COPY);
        let ended = move |end: CleanupEnd| {
            if let Some(text) = cleanup_note(once_said(end, library_said)) {
                accounts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(meeting)
                    .or_default()
                    .problem = Some(text);
            }
        };
        let failed = ended.clone();
        // The claim ends after the result is written, on the thread or, when the thread cannot
        // start, here.
        let held = Arc::new(Mutex::new(Some(claim)));
        let release = Arc::clone(&held);
        let body = Box::new(move || {
            let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup))
                .unwrap_or(CleanupEnd::Failed);
            ended(end);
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
}

#[cfg(test)]
#[path = "finish_meeting/tests.rs"]
mod tests;
