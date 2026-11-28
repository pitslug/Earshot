//! The in-person policy (T10.4b, host side of T10.4): which model and how many threads an
//! in-person meeting (one mic track, no canceller, single-track diarisation) transcribes
//! with, and the order and limits of its cleanup after the end. Both are pure: the phone's
//! readings (thermal, power, the live worker's backlog) come in as values, and T10.4 wires
//! them and [`choose_in_person`] into [`crate::host::choose_model`]. Nothing here runs in the
//! desktop app today.
//!
//! # The model rule ([`choose_in_person`])
//!
//! It starts from the model the host would use anyway ([`InPersonInputs::chosen`]: the model
//! check's answer, or [`crate::host::FALLBACK_MODEL`]) and only ever steps down its ladder
//! ([`InPersonInputs::ladder`], best first, as [`crate::model_check::candidates`] lists it
//! for the backend, installed models only), one rung per condition, as the model check's
//! automatic fallback does ([`crate::model_check::Recommendation`]):
//! - the device is hot ([`ThermalState::Hot`]);
//! - the live worker is falling behind: its backlog is at least
//!   [`crate::live::CAUGHT_UP_BACKLOG`] (5 s, the hold's own rule for "decoding keeps up").
//!
//! Past the last rung the last rung stays ([`InPersonReason::NoLowerRung`]). Threads follow
//! the T6.10b rule ([`crate::backends::live_whisper_threads`]) for the one track an in-person
//! meeting has; hot or on battery, the rule's two-track budget instead (the budget a call
//! gives each track): a judgement, so a warm phone in a pocket shares its cores as a call
//! would. Warm and unknown change nothing here: only hot is named by the plan.
//!
//! # The cleanup ([`CleanupScheduler`])
//!
//! The T6.8 design as T6.13 settled it: the live words are the transcript, and what is left at
//! the end is best effort in order of value.
//! 1. Speakers first: the final pass (meeting-wide clustering and naming over the live speaker
//!    windows, the store write) runs at once, whatever the thermal state: it is what makes the
//!    meeting's transcript final.
//! 2. Re-transcription only with spare capacity ([`Capacity::spare`]) and never when hot; a run
//!    the device grows hot during is cancelled and may start again later.
//! 3. Never more than [`CLEANUP_DEADLINE`] (30 minutes, D20's rule, [`STRETCH_MAX_BACKLOG`])
//!    after the end: past it the re-transcription is dropped (a running one is cancelled) and
//!    the live words stand. There is no deferred queue.
//!
//! The deadline is about the user's time, so it is read on a clock that counts time asleep
//! (unlike a stall rule, which reads time awake, [`earshot_proc::AwakeClock::system`]): a
//! phone that slept an hour after the meeting has nothing left to re-transcribe. T10.4 passes
//! such a clock (on Android `CLOCK_BOOTTIME`; Rust's `Instant` there leaves out suspend).
//!
//! Needs the `engines` feature (the thread rule lives in [`crate::backends`]).

use std::num::NonZeroUsize;
use std::time::Duration;

use earshot_core::asr::{BackendKind, CancelToken};
use earshot_proc::AwakeClock;

use crate::backends::live_whisper_threads;
use crate::live::{CAUGHT_UP_BACKLOG, STRETCH_MAX_BACKLOG};
use crate::power::PowerSupply;
use crate::thermal::ThermalState;

/// How long after the end of an in-person meeting a re-transcription may still start or run
/// (T6.8: a cleanup more than 30 minutes after the meeting is worthless). D20's 30-minute rule,
/// the same constant that bounds a stretch worker's backlog.
pub const CLEANUP_DEADLINE: Duration = STRETCH_MAX_BACKLOG;

/// What the model rule reads.
#[derive(Debug, Clone, Copy)]
pub struct InPersonInputs<'a> {
    /// How hot the device runs.
    pub thermal: ThermalState,
    /// Where the power comes from.
    pub power: PowerSupply,
    /// The live worker's backlog (audio sent minus decoded); zero at the start.
    pub backlog: Duration,
    /// The backend the model runs on.
    pub backend: BackendKind,
    /// Logical CPU cores.
    pub cores: usize,
    /// The backend's installed models, best first (module docs).
    pub ladder: &'a [&'a str],
    /// The model the host would use without this rule (module docs).
    pub chosen: &'a str,
}

/// Why the rule moved off the chosen model or its thread count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InPersonReason {
    /// The device is hot: one rung down, the two-track thread budget.
    Hot,
    /// The live worker is falling behind: one rung down.
    FallingBehind,
    /// On battery: the two-track thread budget.
    OnBattery,
    /// A step down was wanted and no lower rung exists (or the chosen model is not on the
    /// ladder): the model stays.
    NoLowerRung,
}

/// What the model rule chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPersonChoice {
    /// The model to transcribe with.
    pub model: String,
    /// Its CPU threads.
    pub threads: NonZeroUsize,
    /// How many rungs below the chosen model it is.
    pub steps_down: usize,
    /// Why, in the order the rule looked (empty: the chosen model as is).
    pub reasons: Vec<InPersonReason>,
}

/// Whether a live worker this far behind is falling behind (module docs).
#[must_use]
pub fn falling_behind(backlog: Duration) -> bool {
    backlog >= CAUGHT_UP_BACKLOG
}

/// The in-person model and threads (module docs).
#[must_use]
pub fn choose_in_person(inputs: &InPersonInputs<'_>) -> InPersonChoice {
    let mut reasons = Vec::new();
    let hot = inputs.thermal.is_hot();
    let behind = falling_behind(inputs.backlog);
    let battery = inputs.power == PowerSupply::Battery;
    if hot {
        reasons.push(InPersonReason::Hot);
    }
    if behind {
        reasons.push(InPersonReason::FallingBehind);
    }
    if battery {
        reasons.push(InPersonReason::OnBattery);
    }
    let wanted = usize::from(hot) + usize::from(behind);
    let (model, steps_down) = match inputs.ladder.iter().position(|m| *m == inputs.chosen) {
        Some(at) => {
            let to = (at + wanted).min(inputs.ladder.len() - 1);
            (inputs.ladder[to], to - at)
        }
        None => (inputs.chosen, 0),
    };
    if steps_down < wanted {
        reasons.push(InPersonReason::NoLowerRung);
    }
    let tracks = if hot || battery { 2 } else { 1 };
    InPersonChoice {
        model: model.to_owned(),
        threads: live_whisper_threads(inputs.backend, inputs.cores, tracks),
        steps_down,
        reasons,
    }
}

/// What the device has to spare for optional cleanup work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    /// How hot the device runs.
    pub thermal: ThermalState,
    /// Where the power comes from.
    pub power: PowerSupply,
    /// The largest live backlog of any meeting recording now (zero when none records).
    pub live_backlog: Duration,
}

impl Capacity {
    /// Whether the device has spare capacity for a re-transcription: cool (or unknown), not on
    /// battery, and no live transcription behind ([`falling_behind`]). The conservative
    /// reading of T6.8's "spare capacity": warm and battery are not spare (a judgement; the
    /// plan names only hot as a hard stop).
    #[must_use]
    pub fn spare(&self) -> bool {
        self.thermal.counts_as_cool()
            && self.power != PowerSupply::Battery
            && !falling_behind(self.live_backlog)
    }
}

/// One step of the cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupStep {
    /// The final pass: speakers, clustering, naming, the store write.
    Speakers,
    /// A second decode of the recording.
    Retranscription,
}

/// What the caller does next ([`CleanupScheduler::next`]).
#[derive(Debug, Clone)]
pub enum CleanupAction {
    /// Run the final pass, then report it with [`CleanupScheduler::finished`].
    RunSpeakers,
    /// Run the re-transcription under `cancel` (the scheduler cancels it when the device
    /// grows hot or the deadline passes), then report it with [`CleanupScheduler::finished`].
    RunRetranscription {
        /// The run's cancel token.
        cancel: CancelToken,
    },
    /// Nothing to start now: ask again later.
    Wait,
    /// The cleanup is over.
    Done(CleanupOutcome),
}

/// How the cleanup ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupOutcome {
    /// The final pass ran and the re-transcription with it (or none was wanted).
    Complete {
        /// Whether a re-transcription ran to the end.
        retranscribed: bool,
    },
    /// The final pass ran; the re-transcription did not, and the live words stand.
    LiveWordsStand(DropReason),
    /// The final pass failed: nothing more runs.
    SpeakersFailed,
}

/// Why a re-transcription was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The deadline passed before it could finish ([`CLEANUP_DEADLINE`]).
    Deadline,
    /// It failed.
    Failed,
}

#[derive(Debug, Clone)]
enum Stage {
    Pending,
    Running(Option<CancelToken>),
    Over(CleanupOutcome),
}

/// The cleanup of one in-person meeting (module docs). Made at the end of the meeting; the
/// caller asks [`CleanupScheduler::next`] whenever its readings change or a step ends, and at
/// least every few seconds while it waits, so a cancel reaches a running re-transcription.
#[derive(Debug)]
pub struct CleanupScheduler {
    clock: AwakeClock,
    ended: Duration,
    retranscribe: bool,
    speakers: Stage,
    retranscription: Stage,
}

impl CleanupScheduler {
    /// The cleanup of a meeting that ends now on `clock` (a clock that counts time asleep,
    /// module docs); `retranscribe`: whether a re-transcription is wanted at all.
    #[must_use]
    pub fn new(clock: AwakeClock, retranscribe: bool) -> Self {
        let ended = clock.now();
        Self {
            clock,
            ended,
            retranscribe,
            speakers: Stage::Pending,
            retranscription: Stage::Pending,
        }
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn past_deadline(&self) -> bool {
        self.clock.since(self.ended) >= CLEANUP_DEADLINE
    }

    /// What to do next with the device's `capacity` now.
    pub fn next(&mut self, capacity: &Capacity) -> CleanupAction {
        match &self.speakers {
            Stage::Pending => {
                self.speakers = Stage::Running(None);
                return CleanupAction::RunSpeakers;
            }
            Stage::Running(_) => return CleanupAction::Wait,
            Stage::Over(CleanupOutcome::SpeakersFailed) => {
                return CleanupAction::Done(CleanupOutcome::SpeakersFailed);
            }
            Stage::Over(_) => {}
        }
        if !self.retranscribe {
            return CleanupAction::Done(CleanupOutcome::Complete {
                retranscribed: false,
            });
        }
        if let Stage::Over(outcome) = self.retranscription {
            return CleanupAction::Done(outcome);
        }
        if self.past_deadline() {
            self.stop_running();
            let outcome = CleanupOutcome::LiveWordsStand(DropReason::Deadline);
            self.retranscription = Stage::Over(outcome);
            return CleanupAction::Done(outcome);
        }
        match &self.retranscription {
            Stage::Running(_) if capacity.thermal.is_hot() => {
                // Never when hot: cancelled, and back to waiting for capacity.
                self.stop_running();
                self.retranscription = Stage::Pending;
                CleanupAction::Wait
            }
            Stage::Running(_) => CleanupAction::Wait,
            Stage::Pending if capacity.spare() => {
                let cancel = CancelToken::new();
                self.retranscription = Stage::Running(Some(cancel.clone()));
                CleanupAction::RunRetranscription { cancel }
            }
            Stage::Pending => CleanupAction::Wait,
            Stage::Over(outcome) => CleanupAction::Done(*outcome),
        }
    }

    /// Reports that `step` ended, `ok` or not. A report for a step that is not running (one
    /// the scheduler cancelled) changes nothing.
    pub fn finished(&mut self, step: CleanupStep, ok: bool) {
        match step {
            CleanupStep::Speakers => {
                if matches!(self.speakers, Stage::Running(_)) {
                    self.speakers = Stage::Over(if ok {
                        CleanupOutcome::Complete {
                            retranscribed: false,
                        }
                    } else {
                        CleanupOutcome::SpeakersFailed
                    });
                }
            }
            CleanupStep::Retranscription => {
                if matches!(self.retranscription, Stage::Running(_)) {
                    self.retranscription = Stage::Over(if ok {
                        CleanupOutcome::Complete {
                            retranscribed: true,
                        }
                    } else {
                        CleanupOutcome::LiveWordsStand(DropReason::Failed)
                    });
                }
            }
        }
    }

    /// Cancels a running re-transcription. Only `cancel()`: never `is_cancelled()`, which
    /// counts as the run's own sign of life.
    fn stop_running(&mut self) {
        if let Stage::Running(Some(cancel)) = &self.retranscription {
            cancel.cancel();
        }
    }
}

#[cfg(test)]
#[path = "in_person_tests.rs"]
mod tests;
