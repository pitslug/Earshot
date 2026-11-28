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
//! meeting has; hot or on battery, the same rule's two-track budget instead (what a call gives
//! each of its tracks; a judgement). That budget is fewer threads only where the rule's cap of
//! [`crate::backends::MAX_LIVE_THREADS_PER_TRACK`] does not bind: on 8 cores 4 becomes 2, on 16
//! or more both are 4. Warm and unknown change neither the model nor the threads.
//!
//! The rule has no memory: it is called once per meeting, at its start, with the host's own
//! choice as [`InPersonInputs::chosen`], never an earlier answer of this rule. A model change
//! during a meeting would break the final pass's reuse of the live stretches, which keys on the
//! exact model id (`post::reusable`).
//!
//! # The cleanup ([`CleanupScheduler`])
//!
//! The T6.8 design as T6.13 settled it: the live words are the transcript, and what is left at
//! the end is best effort in order of value.
//! 1. Speakers first: the final pass (meeting-wide clustering and naming over the live speaker
//!    windows, the store write) runs at once, whatever the thermal state: it is what makes the
//!    meeting's transcript final. The scheduler sets it no bound of its own: the caller runs it
//!    under the after-meeting watch (`run_after_watched`, `left_unprocessed`, T9.22) and reports a
//!    left or failed pass as [`RunReport::Failed`], which ends the cleanup.
//! 2. Re-transcription only with spare capacity ([`Capacity::spare`]): a run is cancelled when
//!    capacity stops being spare (hot, warm, on battery, a live backlog behind). A cancelled run
//!    is waited for ([`CleanupAction::Wait`] until it reports) before another may start, and
//!    each run carries its own [`RunId`], so a late report is never taken as another run's. The
//!    caller watches each run the same way as the final pass and reports a left run as
//!    [`RunReport::Failed`]: a run that never reports would leave the cleanup waiting for good.
//!    Only a run that stopped on its cancel ([`RunReport::Cancelled`]) may be followed by
//!    another; a failure is never retried.
//!
//! T10.4's driver needs a "never blocks the next" test (T9.22): a cleanup left waiting on a
//! stuck step must not hold back the next meeting.
//! 3. Never more than [`CLEANUP_DEADLINE`] (30 minutes, D20's rule, [`STRETCH_MAX_BACKLOG`])
//!    after the end: past it nothing starts and a running re-transcription is cancelled. A run
//!    that still completed (and so wrote) counts as done; otherwise the live words stand. There
//!    is no deferred queue.
//!
//! The deadline is about the user's time, so it is read on a [`DeadlineClock`], which counts
//! time asleep (unlike a stall rule's clock of time awake, [`earshot_proc::AwakeClock::system`]):
//! a phone that slept an hour after the meeting has nothing left to re-transcribe.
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
    /// The model the host would use without this rule (module docs); never an earlier answer
    /// of this rule, so calling it again cannot step down twice.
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

/// The in-person model and threads (module docs): once per meeting, at its start.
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

/// The clock the cleanup deadline is read on: elapsed time that counts time asleep (module
/// docs). Its one shipped constructor is [`DeadlineClock::system`] (the field is private and the
/// other constructor exists only in test builds).
#[derive(Debug, Clone)]
pub struct DeadlineClock(AwakeClock);

impl DeadlineClock {
    /// This computer's, from std only (no OS call of its own):
    /// - on Windows `Instant` (`QueryPerformanceCounter`, which counts sleep and hibernation);
    /// - elsewhere [`combine`] of wall time since this clock was made and `Instant` (which on
    ///   Linux and Android leaves out suspend). A wall clock stepped forward ends the deadline
    ///   early (the conservative side: the re-transcription is dropped). After one stepped back,
    ///   time asleep is not counted until the wall clock has made up the step: sleep shorter than
    ///   the step is missed, until T10.4 reads `CLOCK_BOOTTIME` instead.
    #[must_use]
    pub fn system() -> Self {
        let origin = std::time::Instant::now();
        #[cfg(windows)]
        {
            Self(AwakeClock::from_fn(move || origin.elapsed()))
        }
        #[cfg(not(windows))]
        {
            use std::sync::atomic::{AtomicU64, Ordering};
            let wall_origin = std::time::SystemTime::now();
            let last_ms = AtomicU64::new(0);
            Self(AwakeClock::from_fn(move || {
                let wall = std::time::SystemTime::now()
                    .duration_since(wall_origin)
                    .unwrap_or(Duration::ZERO);
                let last = Duration::from_millis(last_ms.load(Ordering::SeqCst));
                let now = combine(wall, origin.elapsed(), last);
                let ms = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
                Duration::from_millis(last_ms.fetch_max(ms, Ordering::SeqCst).max(ms))
            }))
        }
    }

    /// A clock a test moves (`HandClock::wall`, or `HandClock::awake` as a negative control).
    #[cfg(test)]
    pub(crate) fn from_clock(clock: AwakeClock) -> Self {
        Self(clock)
    }
}

/// The off-Windows deadline reading ([`DeadlineClock::system`]): the largest of the wall time
/// since the clock was made (`wall_since`, which counts sleep but can step), the monotonic time
/// since then (`mono_since`, which never steps but may leave out sleep) and the last reading
/// (`last`), so the clock never goes back.
#[must_use]
pub fn combine(wall_since: Duration, mono_since: Duration, last: Duration) -> Duration {
    wall_since.max(mono_since).max(last)
}

/// One re-transcription run: handed out with [`CleanupAction::RunRetranscription`] and given
/// back with [`CleanupStep::Retranscription`]. A report naming another run is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunId(u64);

/// One step of the cleanup, as the caller reports it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupStep {
    /// The final pass: speakers, clustering, naming, the store write.
    Speakers,
    /// A second decode of the recording: the run that ended.
    Retranscription(RunId),
}

/// How a step ended, as the caller reports it ([`CleanupScheduler::finished`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunReport {
    /// It ran to the end and wrote its result.
    Completed,
    /// It failed, or the after-meeting watch left it (module docs). Never retried.
    Failed,
    /// It stopped on its cancel token without writing.
    Cancelled,
}

/// What the caller does next ([`CleanupScheduler::next`]).
#[derive(Debug, Clone)]
pub enum CleanupAction {
    /// Run the final pass, then report it with [`CleanupScheduler::finished`].
    RunSpeakers,
    /// Run the re-transcription under `cancel` (the scheduler cancels it when capacity stops
    /// being spare or the deadline passes), then report it with
    /// `finished(CleanupStep::Retranscription(run), report)`, also after a cancel. The caller
    /// watches the run as it watches the final pass and reports a left run as
    /// [`RunReport::Failed`]: an unreported run keeps the cleanup waiting.
    RunRetranscription {
        /// The run, given back in the report.
        run: RunId,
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
    /// The final pass failed (or was left by the after-meeting watch): nothing more runs.
    SpeakersFailed,
}

/// Why a re-transcription was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The deadline passed before one could finish ([`CLEANUP_DEADLINE`]).
    Deadline,
    /// It failed.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speakers {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
enum Retranscription {
    Pending,
    Running {
        run: RunId,
        cancel: CancelToken,
    },
    /// Cancelled; waiting for that run's own report before anything else starts or ends.
    Stopping {
        run: RunId,
    },
    Over(CleanupOutcome),
}

/// The cleanup of one in-person meeting (module docs). Made at the end of the meeting; the
/// caller asks [`CleanupScheduler::next`] whenever its readings change or a step ends, and at
/// least every few seconds while it waits, so a cancel reaches a running re-transcription.
#[derive(Debug)]
pub struct CleanupScheduler {
    clock: DeadlineClock,
    ended: Duration,
    retranscribe: bool,
    speakers: Speakers,
    retranscription: Retranscription,
    next_run: u64,
}

impl CleanupScheduler {
    /// The cleanup of a meeting that ends now on `clock`; `retranscribe`: whether a
    /// re-transcription is wanted at all.
    #[must_use]
    pub fn new(clock: DeadlineClock, retranscribe: bool) -> Self {
        let ended = clock.0.now();
        Self {
            clock,
            ended,
            retranscribe,
            speakers: Speakers::Pending,
            retranscription: Retranscription::Pending,
            next_run: 0,
        }
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn past_deadline(&self) -> bool {
        self.clock.0.since(self.ended) >= CLEANUP_DEADLINE
    }

    /// What to do next with the device's `capacity` now.
    pub fn next(&mut self, capacity: &Capacity) -> CleanupAction {
        match self.speakers {
            Speakers::Pending => {
                self.speakers = Speakers::Running;
                return CleanupAction::RunSpeakers;
            }
            Speakers::Running => return CleanupAction::Wait,
            Speakers::Failed => return CleanupAction::Done(CleanupOutcome::SpeakersFailed),
            Speakers::Done => {}
        }
        if !self.retranscribe {
            return CleanupAction::Done(CleanupOutcome::Complete {
                retranscribed: false,
            });
        }
        let late = self.past_deadline();
        match &self.retranscription {
            Retranscription::Over(outcome) => CleanupAction::Done(*outcome),
            Retranscription::Stopping { .. } => CleanupAction::Wait,
            Retranscription::Running { run, cancel } => {
                if late || !capacity.spare() {
                    // Cancelled, and waited for: no other run starts until this one reports.
                    cancel.cancel();
                    self.retranscription = Retranscription::Stopping { run: *run };
                }
                CleanupAction::Wait
            }
            Retranscription::Pending if late => {
                let outcome = CleanupOutcome::LiveWordsStand(DropReason::Deadline);
                self.retranscription = Retranscription::Over(outcome);
                CleanupAction::Done(outcome)
            }
            Retranscription::Pending if capacity.spare() => {
                let run = RunId(self.next_run);
                self.next_run += 1;
                let cancel = CancelToken::new();
                self.retranscription = Retranscription::Running {
                    run,
                    cancel: cancel.clone(),
                };
                CleanupAction::RunRetranscription { run, cancel }
            }
            Retranscription::Pending => CleanupAction::Wait,
        }
    }

    /// Reports how `step` ended. A report for a run that is not the current one changes nothing.
    pub fn finished(&mut self, step: CleanupStep, report: RunReport) {
        match step {
            CleanupStep::Speakers => {
                if self.speakers == Speakers::Running {
                    self.speakers = if report == RunReport::Completed {
                        Speakers::Done
                    } else {
                        Speakers::Failed
                    };
                }
            }
            CleanupStep::Retranscription(reported) => {
                self.retranscription = match (&self.retranscription, report) {
                    (
                        Retranscription::Running { run, .. } | Retranscription::Stopping { run },
                        _,
                    ) if *run != reported => self.retranscription.clone(),
                    // Completed, cancelled or not: it has written, so it counts.
                    (
                        Retranscription::Running { .. } | Retranscription::Stopping { .. },
                        RunReport::Completed,
                    ) => Retranscription::Over(CleanupOutcome::Complete {
                        retranscribed: true,
                    }),
                    // A failure is never retried. A run that reports a cancel the scheduler did
                    // not make (the app closing it) counts as failed too.
                    (Retranscription::Running { .. }, _)
                    | (Retranscription::Stopping { .. }, RunReport::Failed) => {
                        Retranscription::Over(CleanupOutcome::LiveWordsStand(DropReason::Failed))
                    }
                    // Stopped on the scheduler's cancel: past the deadline the live words stand,
                    // before it another run may start when capacity returns.
                    (Retranscription::Stopping { .. }, RunReport::Cancelled) => {
                        if self.past_deadline() {
                            Retranscription::Over(CleanupOutcome::LiveWordsStand(
                                DropReason::Deadline,
                            ))
                        } else {
                            Retranscription::Pending
                        }
                    }
                    (other, _) => other.clone(),
                };
            }
        }
    }
}

#[cfg(test)]
#[path = "in_person_tests.rs"]
mod tests;
