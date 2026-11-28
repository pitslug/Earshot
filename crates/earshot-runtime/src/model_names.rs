//! The names the user sees for models and summary writers (T10.2b1b: moved out of the
//! engines-gated `catalogue` and `summary`, which re-export them, so the meeting views build
//! without the engines; AGENTS.md T11.6b).

use crate::claude_code::HandoverCli;

/// The catalogue name of the speech helpers: Silero VAD, segmentation, CAM++ and ONNX Runtime,
/// which every meeting needs (T9.1f). One item, because a user has no choice to make about
/// any one of them.
pub const HELPERS_MODEL: &str = "speech-helpers";

/// The names the app shows for catalogue models (manifest id, display name). Every text
/// for the user names a model through [`display_name`], never by its manifest id; the
/// catalogue tests pin this list to the catalogue (one entry per model, no other; the NPU
/// versions as an ARM64 build lists them).
pub const DISPLAY_NAMES: &[(&str, &str)] = &[
    ("tiny.en", "Whisper tiny.en"),
    ("base.en", "Whisper base.en"),
    ("small.en", "Whisper small.en"),
    ("small.en-q5_1", "Whisper small.en (compact)"),
    ("large-v3-turbo", "Whisper large-v3-turbo"),
    ("large-v3-turbo-q5_0", "Whisper large-v3-turbo (compact)"),
    ("parakeet-ctc-110m", "Parakeet CTC 110M"),
    ("parakeet-tdt-110m", "Parakeet 110M"),
    ("parakeet-tdt-0.6b-v2", "Parakeet 0.6B v2"),
    ("parakeet-tdt-0.6b-v3", "Parakeet 0.6B v3"),
    ("qwen3.5-9b-q4_k_m", "Qwen 3.5 9B"),
    ("qwen3.5-4b-q4_k_m", "Qwen 3.5 4B"),
    (HELPERS_MODEL, "Speech helpers"),
    ("parakeet-tdt-0.6b-v2-npu", "Parakeet 0.6B v2 (NPU version)"),
    ("parakeet-tdt-110m-npu", "Parakeet 110M (NPU version)"),
];

/// The name the user sees for model `id` ([`DISPLAY_NAMES`]); an id the list does not
/// know (a stored value of another version) is shown as it is.
#[must_use]
pub fn display_name(id: &str) -> &str {
    DISPLAY_NAMES
        .iter()
        .find(|(m, _)| *m == id)
        .map_or(id, |(_, name)| name)
}

/// The name the user sees for what wrote a summary, from the model name stored with it
/// (T12.43): "Claude (Claude Code)" for Claude Code and "Codex" for Codex, whatever model
/// the CLI was given ([`crate::claude_code::stored_model_name`],
/// [`crate::codex::stored_model_name`]); a local model's display name
/// ([`display_name`]); anything else is the model name an endpoint was sent,
/// shown as it is. The one rule for showing a summary's writer.
///
/// A stored name carries no marker an endpoint's model name cannot have, so an agent CLI is
/// named only when the name is exactly one of that CLI's stored forms (`claude-code`,
/// `claude-code/<model>`, `codex`, `codex/<model>`) and the meeting has a handover to that CLI
/// (`handed_to`, from its `summary-handovers` record, which every agent-CLI summary writes
/// before any text reaches the CLI). An endpoint model literally named `codex` therefore shows
/// as `codex`. What remains ambiguous: an endpoint model with such a name in a meeting that was
/// also handed to that CLI, which reads as the CLI.
#[must_use]
pub fn writer_name(stored: &str, handed_to: &[HandoverCli]) -> String {
    let is_cli = |cli: HandoverCli, bare: &str| {
        handed_to.contains(&cli)
            && (stored == bare
                || stored
                    .strip_prefix(bare)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .is_some_and(|model| !model.is_empty()))
    };
    if is_cli(
        HandoverCli::ClaudeCode,
        &crate::claude_code::stored_model_name(None),
    ) {
        "Claude (Claude Code)".to_owned()
    } else if is_cli(HandoverCli::Codex, &crate::codex::stored_model_name(None)) {
        "Codex".to_owned()
    } else {
        display_name(stored).to_owned()
    }
}
