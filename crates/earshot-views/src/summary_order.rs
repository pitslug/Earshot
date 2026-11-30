//! The account of a run of the order of summary writers as a meeting shows it (T12.63b;
//! docs/summary-order.md sections 4.3 and 4.4), shared by the desktop and the phone (T10.2b1b;
//! moved from the desktop's `summary_order`, which keeps the banners, probes and page and
//! re-exports this).
//!
//! All copy is fixed, from `fixtures/ui/summary_order_cases.json` ([`COPY`], read by the UI and
//! its mock too). A computer's name is the user's own, from its presence, given by the app
//! ([`StepContext::of`]); the endpoint's host is the user's own setting; no meeting content
//! appears here.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use earshot_core::identity::DeviceId;
use earshot_runtime::Services;
use earshot_runtime::offload::WriterKind;
use earshot_runtime::summary_order::run::{
    OutcomeWord, RunOrigin, RunStepView, RunView, StepResult,
};
use earshot_runtime::summary_order::{OrderStep, WriterStep};
use earshot_runtime::summary_settings::{EndpointProvider, SummarySettings};
use serde::Deserialize;

// ---- copy ----

/// One text per kind of step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepTexts {
    /// The local model.
    pub local: String,
    /// The endpoint on Anthropic.
    pub endpoint_anthropic: String,
    /// The endpoint on a model server (`{host}`).
    pub endpoint_server: String,
    /// The endpoint before one is set.
    pub endpoint_unset: String,
    /// Claude through Claude Code.
    pub claude_code: String,
    /// OpenAI through Codex.
    pub codex: String,
    /// A computer (`{device}`, `{writer}`).
    pub computer: String,
    /// A computer whose writer kind is not known (`{device}`).
    pub computer_no_writer: String,
}

/// One banner subject per kind of step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriterTexts {
    /// The local model.
    pub local: String,
    /// The endpoint on Anthropic.
    pub endpoint_anthropic: String,
    /// The endpoint on a model server (`{host}`).
    pub endpoint_server: String,
    /// The endpoint before one is set.
    pub endpoint_unset: String,
    /// Claude through Claude Code.
    pub claude_code: String,
    /// OpenAI through Codex.
    pub codex: String,
    /// A computer (`{device}`).
    pub computer: String,
}

/// The Summaries page's texts (the UI reads them from the table; parsed here so the table's shape
/// is pinned on both sides).
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageTexts {
    /// "Write a summary".
    pub write: String,
    /// "No summary".
    pub no_summary: String,
    /// What no summary means.
    pub no_summary_why: String,
    /// The list of writers' accessible name (T12.68).
    pub list: String,
    /// "Step {n}": a ticked writer's rank.
    pub step: String,
    /// A writer's tick box (`{writer}` its label).
    pub r#use: String,
    /// A ticked writer's up button (`{writer}`).
    pub move_up: String,
    /// A ticked writer's down button (`{writer}`).
    pub move_down: String,
    /// A tick refused because the order is full (`{n}` the most steps).
    pub too_many: String,
    /// A writer that cannot be ticked until it is set up.
    pub not_set_up: String,
    /// The local model while no summary model is installed (it cannot be ticked then).
    pub not_downloaded: String,
    /// What the order does.
    pub explained: String,
    /// What a meeting kept on this computer does with the order (under the list).
    pub kept_local: String,
    /// While the order is read.
    pub reading: String,
    /// The order could not be read.
    pub not_read: String,
    /// The Online service row with no service picked (T14.72).
    pub online_service: String,
    /// Its hint while no service is picked.
    pub choose_service: String,
    /// The picker's label.
    pub service_label: String,
    /// The note of a stored order that held more than one online service.
    pub second_online_dropped: String,
    /// The note of a stored service this version does not know.
    pub unknown_service: String,
    /// The refusal of an online writer that is not the one picked.
    pub not_the_service: String,
    /// The refusal of settings read before the service changed.
    pub settings_changed: String,
}

/// The re-summarise button's texts (`order` and `choose` are the UI's).
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResummariseTexts {
    /// "Use my order".
    pub order: String,
    /// Why a remote writer is disabled for a meeting kept on this computer.
    pub kept_local: String,
    /// The menu button's accessible name (`{label}`).
    pub choose: String,
    /// While the menu reads the writers.
    pub looking: String,
    /// A re-summary that wrote nothing.
    pub no_summary_title: String,
    /// A re-summary that asked another computer.
    pub offloaded_title: String,
}

/// The waiting banner's Stop (T14.66).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopTexts {
    /// The button (the UI's).
    #[allow(dead_code)]
    pub button: String,
    /// Its accessible name (`{device}`; the UI's).
    #[allow(dead_code)]
    pub label: String,
    /// The computer had already written it (`{device}`).
    pub already_written: String,
    /// A summary had already arrived, from a computer not known.
    pub already_summarised: String,
    /// Nothing waits on another computer.
    pub not_waiting: String,
    /// The stop could not be stored (the UI's).
    #[allow(dead_code)]
    pub failed: String,
}

/// The header line while a new summary is written (T14.66; the UI's).
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InProgressTexts {
    /// Written here.
    pub here: String,
    /// Written on another computer (`{device}`).
    pub on: String,
}

/// One sentence per kind of local summary failure (T14.66), by `LocalFailureKind::word`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFailureTexts {
    /// Too long for the model.
    pub too_long: String,
    /// The reply could not be used.
    pub reply_unusable: String,
    /// The graphics card's process stopped.
    pub card_stopped: String,
    /// It stopped making progress.
    pub stalled: String,
    /// The model could not load.
    pub load_failed: String,
    /// An earlier load is stuck.
    pub load_stuck: String,
    /// It did not load where asked.
    pub wrong_backend: String,
    /// The CUDA files changed.
    pub cuda_changed: String,
}

/// The copy table (`fixtures/ui/summary_order_cases.json`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Copy {
    #[serde(rename = "_comment")]
    _comment: String,
    /// Each step's label.
    pub steps: StepTexts,
    /// Where each step sends the transcript.
    pub destinations: StepTexts,
    /// Each step as a banner's subject.
    pub writers: WriterTexts,
    /// Each outcome word, by the runtime's `OutcomeWord` serialised.
    pub words: BTreeMap<String, String>,
    /// A writer and its word (`{writer}`, `{word}`).
    pub step_outcome: String,
    /// Between step outcomes.
    pub joiner: String,
    /// A later step wrote it (`{writer}`, `{steps}`).
    pub later_writer: String,
    /// Every step failed (`{steps}`).
    pub no_summary: String,
    /// A step known to fail at the start, with a later step (`{writer}`, `{word}`, `{next}`).
    pub start_check: String,
    /// The same, with no later step.
    pub start_check_last: String,
    /// A run that did not end.
    pub interrupted: String,
    /// A named computer handed it back (`{device}`, `{word}`).
    pub named_hand_back: String,
    /// A re-summary going on with the next step (`{device}`).
    pub continue_note: String,
    /// A local step skipped while a newer meeting needed this computer.
    pub not_now: String,
    /// The Summaries page (the UI's).
    #[allow(dead_code)]
    pub page: PageTexts,
    /// The re-summarise button.
    pub resummarise: ResummariseTexts,
    /// A refused order, by `SummaryOrderError` (pinned to [`order_error`] by its test; the UI
    /// mock reads them).
    #[allow(dead_code)]
    pub refusals: BTreeMap<String, String>,
    /// A computer whose name is not known.
    pub unnamed: String,
    /// The steps already left, under the waiting banner (`{steps}`, T14.66).
    pub earlier: String,
    /// The run note while a run goes on after a step was left (`{steps}`, `{next}`).
    pub moving: String,
    /// The run note after Stop (`{device}`).
    pub stopped_note: String,
    /// The waiting banner's Stop.
    pub stop: StopTexts,
    /// The header line while a new summary is written (the UI's).
    #[allow(dead_code)]
    pub in_progress: InProgressTexts,
    /// The meeting list's word for a summary written on another computer (the UI's).
    #[allow(dead_code)]
    pub list_elsewhere: String,
    /// The sentence for each kind of local summary failure.
    pub local_failures: LocalFailureTexts,
    /// A header button's tooltip while the meeting finishes (`{label}`; the UI's).
    #[allow(dead_code)]
    pub finishing_tip: String,
    /// The phone's Summaries section, meeting page and run note (T10.9b).
    pub phone: PhoneTexts,
}

/// The phone's copy for its order of summary writers (T10.9b, approved by the owner
/// 2026-11-30).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneTexts {
    /// The Summaries section's intro.
    pub intro: String,
    /// Nothing is ticked.
    pub nothing_chosen: String,
    /// A meeting's page when no writer is chosen.
    pub no_writer: String,
    /// The API key field's hint.
    pub key_hint: String,
    /// The stored pick is Claude Code or Codex.
    pub agent_cli: String,
    /// The run note's word for a Claude Code or Codex step the phone refused.
    pub not_on_this_phone: String,
    /// Android Keystore could not be read.
    pub key_unreadable: String,
    /// The run note after Stop (`{device}`; the phone has no Re-summarise).
    pub stopped_note: String,
    /// The own server's address hint (the UI's).
    pub server_hint: String,
    /// The disclosure of an endpoint off the local network (`{host}`; the UI's).
    pub remote_warning: String,
    /// The refusal of the user's own server over plain http to the phone itself.
    pub loopback_http: String,
}

/// The moved steps of `views` before `upto`, joined (`step_outcome`, `joiner`).
pub fn moved_text(views: &[RunStepView], upto: usize, cx: &StepContext) -> String {
    views[..upto.min(views.len())]
        .iter()
        .filter_map(|v| match v.result {
            StepResult::Moved(w) if w != OutcomeWord::SkippedKeptLocal => Some(fill(
                &COPY.step_outcome,
                &[
                    ("writer", &writer_name(v.step, cx)),
                    ("word", &step_word(v.step, w, cx)),
                ],
            )),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(&COPY.joiner)
}

/// What the waiting banner adds when the waiting run already left steps (T14.66): "Tried first:
/// ...", or `None`.
#[must_use]
pub fn earlier_text(view: &RunView, cx: &StepContext) -> Option<String> {
    let RunView::Waiting(run) = view else {
        return None;
    };
    let views = earshot_runtime::summary_order::run::views(run);
    let steps = moved_text(&views, views.len(), cx);
    (!steps.is_empty()).then(|| fill(&COPY.earlier, &[("steps", &steps)]))
}

/// The copy table, parsed once.
pub static COPY: LazyLock<Copy> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../fixtures/ui/summary_order_cases.json"
    ))
    .expect("the summary order copy table parses (pinned by its test)")
});

/// `template` with each `{name}` replaced (literally: a name holding `$` stays as written).
pub fn fill(template: &str, pairs: &[(&str, &str)]) -> String {
    pairs.iter().fold(template.to_owned(), |text, (k, v)| {
        text.replace(&format!("{{{k}}}"), v)
    })
}

/// `text` as a sentence: its first letter upper case, a full stop at the end (moved from the
/// desktop for the phone's Summaries section, T10.9b: a runtime refusal shown as the desktop
/// shows it).
#[must_use]
pub fn sentence(text: &str) -> String {
    let mut c = text.chars();
    let mut out: String = c
        .next()
        .map(|f| f.to_uppercase().collect())
        .unwrap_or_default();
    out.push_str(c.as_str());
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// The table key of `word` (its serialised name).
#[must_use]
pub fn word_key(word: OutcomeWord) -> String {
    serde_json::to_value(word)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The words the user reads for `word`.
#[must_use]
pub fn word(word: OutcomeWord) -> String {
    COPY.words.get(&word_key(word)).cloned().unwrap_or_default()
}

/// The words the user reads for `w` left by `step`, where `cx` is shown: on the phone a Claude
/// Code or Codex step refused as not installed is "not on this phone" (T10.9b; the phone's run
/// refuses them that way, T10.10a); everything else is [`word`].
#[must_use]
pub fn step_word(step: OrderStep, w: OutcomeWord, cx: &StepContext) -> String {
    match (cx.here, step, w) {
        (
            Here::Phone,
            OrderStep::Writer(WriterStep::ClaudeCode | WriterStep::Codex),
            OutcomeWord::NotInstalled,
        ) => COPY.phone.not_on_this_phone.clone(),
        _ => word(w),
    }
}

// ---- naming steps ----

/// What is known of one of the user's other computers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    /// Its name, from its presence.
    pub name: Option<String>,
    /// Its writer kind, from its presence.
    pub writer: Option<WriterKind>,
    /// Where its own local model runs, for a summary worker whose writer is its local model
    /// (from its presence, T11.6a).
    pub place: Option<earshot_runtime::sync::ModelPlace>,
}

/// Which device the copy is for: a step's word can differ there (T10.9b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Here {
    /// One of the user's computers.
    #[default]
    Computer,
    /// The phone, where Claude Code and Codex cannot run.
    Phone,
}

/// What a step's copy needs: the endpoint's provider and host, the computers' names and the
/// device the copy is shown on.
#[derive(Debug, Clone)]
pub struct StepContext {
    /// The endpoint's provider.
    pub provider: EndpointProvider,
    /// The endpoint's host, when one is set.
    pub host: Option<String>,
    /// The computers known now.
    pub names: BTreeMap<DeviceId, Named>,
    /// The device the copy is shown on.
    pub here: Here,
}

impl StepContext {
    /// The context of `settings` and `names`, the computers the app has heard of.
    #[must_use]
    pub fn of(settings: &SummarySettings, names: BTreeMap<DeviceId, Named>) -> Self {
        Self {
            provider: settings.provider,
            host: settings
                .has_endpoint()
                .then(|| settings.endpoint_host())
                .flatten(),
            names,
            here: Here::Computer,
        }
    }

    /// This context on `here`.
    #[must_use]
    pub fn on(self, here: Here) -> Self {
        Self { here, ..self }
    }

    /// The context of the settings in `services`' store (defaults when they cannot be read) and
    /// `names`.
    #[must_use]
    pub fn read(services: &Services, names: BTreeMap<DeviceId, Named>) -> Self {
        let settings = earshot_runtime::summary_settings::summary_settings(&services.store())
            .map(|(s, _)| s)
            .unwrap_or_default();
        Self::of(&settings, names)
    }

    /// `device`'s name mid-sentence: its name, or "your other computer" in lower case.
    pub fn device_inline(&self, device: DeviceId) -> String {
        self.names
            .get(&device)
            .and_then(|n| n.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| crate::offload::waiting_device_name_in(None))
    }

    /// `device`'s name at the start of a sentence: its name, or "Your other computer".
    pub fn device(&self, device: DeviceId) -> String {
        self.names
            .get(&device)
            .and_then(|n| n.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| COPY.unnamed.clone())
    }

    /// `device`'s writer kind, when its presence said.
    pub fn writer_kind(&self, device: DeviceId) -> Option<WriterKind> {
        self.names.get(&device).and_then(|n| n.writer)
    }

    /// Where `device`'s own local model runs, when its presence said.
    pub fn model_place(&self, device: DeviceId) -> Option<earshot_runtime::sync::ModelPlace> {
        self.names.get(&device).and_then(|n| n.place)
    }
}

/// The answer to the waiting banner's Stop (T14.66): `None` when it stopped (the page reads the
/// meeting again and its run note says so), else fixed copy to show.
#[must_use]
pub fn stop_copy(
    answer: earshot_runtime::summary_order::run::StopAnswer,
    cx: &StepContext,
) -> Option<String> {
    use earshot_runtime::summary_order::run::StopAnswer;
    match answer {
        StopAnswer::Stopped { .. } => None,
        StopAnswer::AlreadyWritten {
            device: Some(device),
        } => Some(fill(
            &COPY.stop.already_written,
            &[("device", &cx.device(device))],
        )),
        // Another device may have written it: no device is named.
        StopAnswer::AlreadyWritten { device: None } => Some(COPY.stop.already_summarised.clone()),
        StopAnswer::NotWaiting => Some(COPY.stop.not_waiting.clone()),
    }
}

fn texts_of(texts: &StepTexts, step: OrderStep, cx: &StepContext) -> String {
    match step {
        OrderStep::Writer(WriterStep::Local) => texts.local.clone(),
        OrderStep::Writer(WriterStep::Endpoint) => match (cx.provider, &cx.host) {
            (_, None) => texts.endpoint_unset.clone(),
            (EndpointProvider::Anthropic, Some(_)) => texts.endpoint_anthropic.clone(),
            (EndpointProvider::OpenAiCompatible, Some(host)) => {
                fill(&texts.endpoint_server, &[("host", host)])
            }
        },
        OrderStep::Writer(WriterStep::ClaudeCode) => texts.claude_code.clone(),
        OrderStep::Writer(WriterStep::Codex) => texts.codex.clone(),
        OrderStep::Computer(d) => match cx.writer_kind(d) {
            Some(k) => fill(
                &texts.computer,
                &[
                    ("device", &cx.device(d)),
                    (
                        "writer",
                        crate::offload::computer_writer_label(k, cx.model_place(d)),
                    ),
                ],
            ),
            None => fill(&texts.computer_no_writer, &[("device", &cx.device(d))]),
        },
    }
}

/// A step's label (the Summaries page and the re-summarise menu; moved from the desktop for the
/// phone's Summaries section, T10.9b).
#[must_use]
pub fn step_label(step: OrderStep, cx: &StepContext) -> String {
    texts_of(&COPY.steps, step, cx)
}

/// Where a step sends the transcript.
#[must_use]
pub fn destination(step: OrderStep, cx: &StepContext) -> String {
    texts_of(&COPY.destinations, step, cx)
}

/// A step as a banner's subject.
#[must_use]
pub fn writer_name(step: OrderStep, cx: &StepContext) -> String {
    let w = &COPY.writers;
    match step {
        OrderStep::Writer(WriterStep::Local) => w.local.clone(),
        OrderStep::Writer(WriterStep::Endpoint) => match (cx.provider, &cx.host) {
            (_, None) => w.endpoint_unset.clone(),
            (EndpointProvider::Anthropic, Some(_)) => w.endpoint_anthropic.clone(),
            (EndpointProvider::OpenAiCompatible, Some(host)) => {
                fill(&w.endpoint_server, &[("host", host)])
            }
        },
        OrderStep::Writer(WriterStep::ClaudeCode) => w.claude_code.clone(),
        OrderStep::Writer(WriterStep::Codex) => w.codex.clone(),
        OrderStep::Computer(d) => fill(&w.computer, &[("device", &cx.device(d))]),
    }
}

/// How many steps of a run a meeting could use: every step but those dropped for a meeting kept
/// on this computer. A run of one such step is a one-step order (or a named run): today's
/// banners and refusals say what became of it (docs/summary-order.md 4.4).
#[must_use]
pub fn tried_steps(views: &[RunStepView]) -> usize {
    views
        .iter()
        .filter(|v| v.result != StepResult::Moved(OutcomeWord::SkippedKeptLocal))
        .count()
}

/// The `summary-steps` text of a run with `views` (docs/summary-order.md 4.4): `None` for a
/// one-step run (today's banners say it), a summary written by step 1, a run still waiting or a
/// run that stopped before every step was tried.
#[must_use]
pub fn steps_text(views: &[RunStepView], cx: &StepContext) -> Option<String> {
    // The phone has no banner that says what became of a one-step run, so it shows the "No
    // summary" note for one too (T10.9c ruling).
    let one_step_on_phone = cx.here == Here::Phone
        && tried_steps(views) == 1
        && views
            .iter()
            .all(|v| matches!(v.result, StepResult::Moved(_)));
    if tried_steps(views) < 2 && !one_step_on_phone {
        return None;
    }
    let moved = |upto: usize| -> String {
        views[..upto]
            .iter()
            .filter_map(|v| match v.result {
                StepResult::Moved(w) => Some(fill(
                    &COPY.step_outcome,
                    &[
                        ("writer", &writer_name(v.step, cx)),
                        ("word", &step_word(v.step, w, cx)),
                    ],
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(&COPY.joiner)
    };
    match views.iter().position(|v| v.result == StepResult::Wrote) {
        Some(0) => None,
        Some(i) => {
            let steps = moved(i);
            (!steps.is_empty()).then(|| {
                fill(
                    &COPY.later_writer,
                    &[
                        ("writer", &writer_name(views[i].step, cx)),
                        ("steps", &steps),
                    ],
                )
            })
        }
        // Every step was tried and left: no summary.
        None if views
            .iter()
            .all(|v| matches!(v.result, StepResult::Moved(_))) =>
        {
            Some(fill(&COPY.no_summary, &[("steps", &moved(views.len()))]))
        }
        None => None,
    }
}

/// A named computer that handed its request back.
#[must_use]
pub fn named_hand_back(device: DeviceId, w: OutcomeWord, cx: &StepContext) -> String {
    fill(
        &COPY.named_hand_back,
        &[("device", &cx.device(device)), ("word", &word(w))],
    )
}

/// The meeting detail's account of the last run (docs/summary-order.md 4.3, 4.4): interrupted
/// (a run that did not end while nothing works on the meeting, or a record that cannot be read),
/// a named computer's hand-back, or the steps; `None` otherwise.
#[must_use]
pub fn run_note(view: &RunView, working: bool, cx: &StepContext) -> Option<String> {
    run_note_stopped(view, working, true, cx)
}

/// [`run_note`], with `stop_stands`: whether a stopped run's note still holds (no summary
/// created after the request it was stopped on, `run::stop_stands`).
#[must_use]
pub fn run_note_stopped(
    view: &RunView,
    working: bool,
    stop_stands: bool,
    cx: &StepContext,
) -> Option<String> {
    match view {
        RunView::Unreadable => Some(COPY.interrupted.clone()),
        RunView::Unfinished(_) if !working => Some(COPY.interrupted.clone()),
        // A run going on after a step was left (T14.66): what became of the steps so far, and
        // the step it tries now.
        RunView::Unfinished(run) => {
            let views = earshot_runtime::summary_order::run::views(run);
            let steps = moved_text(&views, views.len(), cx);
            if steps.is_empty() {
                return None;
            }
            let next = (run.cursor..run.steps.len())
                .find(|i| run.outcome_of(*i).is_none())
                .map(|i| writer_name(run.steps[i], cx));
            Some(match next {
                Some(next) => fill(&COPY.moving, &[("steps", &steps), ("next", &next)]),
                None => fill(&COPY.earlier, &[("steps", &steps)]),
            })
        }
        // Stopped by the user (T14.66), before the named hand-back: a stopped named computer is
        // not a hand-back.
        RunView::Ended(run) if run.stopped.is_some() => {
            if !stop_stands {
                return None;
            }
            let device = run
                .outcomes
                .iter()
                .find(|o| o.word == OutcomeWord::Stopped)
                .and_then(|o| match run.steps.get(o.step) {
                    Some(OrderStep::Computer(d)) => Some(*d),
                    _ => None,
                });
            // Mid-sentence: a computer not known is named in lower case.
            // The phone's own words: it has no Re-summarise (T10.9b).
            let template = match cx.here {
                Here::Computer => &COPY.stopped_note,
                Here::Phone => &COPY.phone.stopped_note,
            };
            let mut note = fill(
                template,
                &[(
                    "device",
                    &device.map_or_else(
                        || crate::offload::waiting_device_name_in(None),
                        |d| cx.device_inline(d),
                    ),
                )],
            );
            let views = earshot_runtime::summary_order::run::views(run);
            let before = moved_text(
                &views
                    .iter()
                    .copied()
                    .filter(|v| v.result != StepResult::Moved(OutcomeWord::Stopped))
                    .collect::<Vec<_>>(),
                views.len(),
                cx,
            );
            if !before.is_empty() {
                note = format!("{note} {}", fill(&COPY.earlier, &[("steps", &before)]));
            }
            Some(note)
        }
        RunView::Ended(run) => {
            if run.origin == RunOrigin::Named
                && run.writer.is_none()
                && let [OrderStep::Computer(d)] = run.steps[..]
                && let Some(w) = run.outcome_of(0)
            {
                return Some(named_hand_back(d, w, cx));
            }
            steps_text(&earshot_runtime::summary_order::run::views(run), cx)
        }
        _ => None,
    }
}
