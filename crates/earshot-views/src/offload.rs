//! A meeting's waiting banner while another computer writes its summary (T11.3db, T12.81),
//! shared by the desktop and the phone (T10.2b1b; moved from the desktop's `offload`, which
//! keeps the rest of the offload copy and re-exports this).
//!
//! All copy is fixed, from `fixtures/ui/offload_copy_cases.json`. A device name is the user's
//! own, from the device's presence, given by the app; no meeting content appears here.

use std::collections::BTreeMap;

use earshot_core::identity::DeviceId;
use earshot_runtime::offload::WriterKind;
use earshot_runtime::sync::ModelPlace;

use crate::summary_order::Named;

/// What the page calls each writer kind (the table's `writers`).
#[must_use]
pub const fn writer_label(kind: WriterKind) -> &'static str {
    match kind {
        WriterKind::Local => "local model",
        WriterKind::Anthropic => "Claude with an API key",
        WriterKind::OpenaiCompatible => "own server",
        WriterKind::ClaudeCode => "Claude Code",
        WriterKind::Codex => "Codex",
    }
}

/// What the page calls a summary worker's own local model by where it runs (the table's
/// `local_model_places`, T11.6a).
#[must_use]
pub const fn local_model_place_label(place: ModelPlace) -> &'static str {
    match place {
        ModelPlace::Processor => "local model, processor",
        ModelPlace::GraphicsCard => "local model, graphics card",
    }
}

/// The label of another computer's writer: its writer kind ([`writer_label`]), or for a summary
/// worker's own local model with a known place, that place ([`local_model_place_label`]).
/// The place is used only with [`WriterKind::Local`].
#[must_use]
pub const fn computer_writer_label(kind: WriterKind, place: Option<ModelPlace>) -> &'static str {
    match (kind, place) {
        (WriterKind::Local, Some(p)) => local_model_place_label(p),
        _ => writer_label(kind),
    }
}

/// `{device}` inside a sentence when the name is not known (the table's `unnamed_inline`).
pub const UNNAMED_INLINE: &str = "your other computer";

/// `name`, or `unnamed` when it is not known.
#[must_use]
pub fn named(name: Option<&str>, unnamed: &str) -> String {
    name.filter(|n| !n.trim().is_empty())
        .unwrap_or(unnamed)
        .to_owned()
}

/// The template of the meeting's line while a request is open (the table's `waiting`).
pub const WAITING_TEMPLATE: &str = "Waiting for {device} to write the summary.";

/// The meeting's line while it waits for `name`'s summary.
#[must_use]
pub fn waiting_copy(name: Option<&str>) -> String {
    WAITING_TEMPLATE.replace("{device}", &named(name, UNNAMED_INLINE))
}

/// `name` mid-sentence, or "your other computer" when it is not known (`UNNAMED_INLINE`).
#[must_use]
pub fn waiting_device_name_in(name: Option<&str>) -> String {
    named(name, UNNAMED_INLINE)
}

/// What happens to a meeting's summary if the computer it waits for does not answer (T12.81).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfNoAnswer {
    /// The next step is a writer here, or the request is from before the order (whose hand-back
    /// writes here).
    WritesHere,
    /// The next step asks another computer.
    NextComputer,
    /// Nothing follows: a re-summarise "On <device>", or the order's last step.
    Nothing,
}

/// The sentence for `then` (the table's `if_no_answer`).
#[must_use]
pub const fn if_no_answer_copy(then: IfNoAnswer) -> &'static str {
    match then {
        IfNoAnswer::WritesHere => "If it does not answer, this computer writes it.",
        IfNoAnswer::NextComputer => {
            "If it does not answer, the next computer in your summary order is asked."
        }
        IfNoAnswer::Nothing => {
            "If it does not answer, no summary is written. Re-summarise to try again."
        }
    }
}

/// What follows a waiting run's computer step: the first step after it not yet tried.
#[must_use]
pub fn if_no_answer(view: &earshot_runtime::summary_order::run::RunView) -> IfNoAnswer {
    use earshot_runtime::summary_order::OrderStep;
    use earshot_runtime::summary_order::run::{RunOrigin, RunView};
    match view {
        RunView::Waiting(run) if run.origin == RunOrigin::Named => IfNoAnswer::Nothing,
        RunView::Waiting(run) => match (run.cursor..run.steps.len())
            .find(|i| run.outcome_of(*i).is_none())
            .and_then(|i| run.steps.get(i))
        {
            Some(OrderStep::Writer(_)) => IfNoAnswer::WritesHere,
            Some(OrderStep::Computer(_)) => IfNoAnswer::NextComputer,
            None => IfNoAnswer::Nothing,
        },
        // A record that cannot be read promises nothing.
        RunView::Unreadable => IfNoAnswer::Nothing,
        // No run waits on it: a request asked before the order, whose hand-back writes here.
        RunView::None | RunView::Ended(_) | RunView::Unfinished(_) => IfNoAnswer::WritesHere,
    }
}

/// The one banner of a meeting waiting for another computer's summary (T12.81): who, and what
/// happens if it does not answer.
#[must_use]
pub fn waiting_banner(name: Option<&str>, then: IfNoAnswer) -> String {
    format!("{} {}", waiting_copy(name), if_no_answer_copy(then))
}

/// The name of the computer a meeting waits for, as the waiting banner names it, for the header
/// line (T14.66): its name in `names`, or "your other computer".
#[must_use]
pub fn waiting_device_name_of(names: &BTreeMap<DeviceId, Named>, device: DeviceId) -> String {
    waiting_device_name_in(names.get(&device).and_then(|n| n.name.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T11.3db, T11.6a (moved from the desktop's offload copy test with the labels in T10.8b):
    /// the writer labels are the shared table's.
    #[test]
    fn offload_writer_labels_are_the_shared_tables() {
        let t: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/ui/offload_copy_cases.json"))
                .unwrap();
        let writers = t["writers"].as_object().unwrap();
        assert_eq!(writers.len(), WriterKind::ALL.len());
        for k in WriterKind::ALL {
            assert_eq!(writers[k.word()].as_str(), Some(writer_label(k)), "{k:?}");
        }
        // T11.6a: a summary worker's own local model by where it runs, keyed by the presence word.
        let places = t["local_model_places"].as_object().unwrap();
        assert_eq!(places.len(), ModelPlace::ALL.len());
        for p in ModelPlace::ALL {
            assert_eq!(
                places[&p.word().replace('-', "_")].as_str(),
                Some(local_model_place_label(p)),
                "{p:?}"
            );
            assert_eq!(
                computer_writer_label(WriterKind::Local, Some(p)),
                local_model_place_label(p)
            );
            // A place never labels another writer kind.
            for k in WriterKind::ALL
                .into_iter()
                .filter(|k| *k != WriterKind::Local)
            {
                assert_eq!(computer_writer_label(k, Some(p)), writer_label(k), "{k:?}");
            }
        }
        for k in WriterKind::ALL {
            assert_eq!(computer_writer_label(k, None), writer_label(k), "{k:?}");
        }
    }

    /// T10.2b1b: the moved waiting copy is the shared table's (`fixtures/ui/offload_copy_cases.json`,
    /// which the desktop's tests and the UI mock read too), here so a build without the desktop
    /// checks it.
    #[test]
    fn offload_waiting_copy_is_the_shared_tables() {
        let t: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/ui/offload_copy_cases.json"))
                .unwrap();
        assert_eq!(t["waiting"].as_str(), Some(WAITING_TEMPLATE));
        assert_eq!(t["unnamed_inline"].as_str(), Some(UNNAMED_INLINE));
        let after = t["if_no_answer"].as_object().unwrap();
        assert_eq!(after.len(), 3);
        for (word, then) in [
            ("writes_here", IfNoAnswer::WritesHere),
            ("next_computer", IfNoAnswer::NextComputer),
            ("nothing", IfNoAnswer::Nothing),
        ] {
            assert_eq!(
                after[word].as_str(),
                Some(if_no_answer_copy(then)),
                "{word}"
            );
        }
    }
    /// T10.2b1b: the waiting computer is named from the names the app gives, or "your other
    /// computer" when it gave none (or a blank one).
    #[test]
    fn offload_waiting_device_is_named_from_the_given_names() {
        let known = DeviceId::from_bytes([1; 16]);
        let blank = DeviceId::from_bytes([2; 16]);
        let names = BTreeMap::from([
            (
                known,
                Named {
                    name: Some("Invented Desk".into()),
                    ..Named::default()
                },
            ),
            (
                blank,
                Named {
                    name: Some("  ".into()),
                    ..Named::default()
                },
            ),
        ]);
        assert_eq!(waiting_device_name_of(&names, known), "Invented Desk");
        assert_eq!(waiting_device_name_of(&names, blank), UNNAMED_INLINE);
        let unknown = DeviceId::from_bytes([3; 16]);
        assert_eq!(waiting_device_name_of(&names, unknown), UNNAMED_INLINE);
        assert_eq!(
            waiting_device_name_of(&BTreeMap::new(), known),
            UNNAMED_INLINE
        );
    }
}
