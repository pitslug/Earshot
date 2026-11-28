//! Small pieces of a meeting's reading that the desktop's live meeting screen and the meeting
//! views share (moved from the desktop's `meeting_events`, which re-exports them).

use earshot_core::asr::BackendKind;
use earshot_core::diar::SpeakerRole;
use serde::Serialize;
use specta::Type;

/// What a meeting records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Type)]
pub enum CaptureMode {
    /// A call: the mic and the computer's audio (two tracks, echo canceller).
    Call,
    /// In the room: the mic only.
    InRoom,
}

/// A short label for the backend that runs: "CPU", "GPU (CUDA)", "GPU (Vulkan)", "NPU".
#[must_use]
pub fn backend_label(kind: BackendKind) -> &'static str {
    match kind {
        BackendKind::Cpu => "CPU",
        BackendKind::Cuda => "GPU (CUDA)",
        BackendKind::Vulkan => "GPU (Vulkan)",
        BackendKind::Qnn => "NPU",
        BackendKind::Fake => "Test backend",
    }
}

/// Whether a speaker still needs a name: not the user, not linked to a person and not
/// ignored by the user (T12.19, `earshot_runtime::edit::is_ignored`). The one rule behind
/// the summary-ready count, the meeting detail and a re-summary's count.
#[must_use]
pub fn needs_name(role: SpeakerRole, has_person: bool, ignored: bool) -> bool {
    role != SpeakerRole::Me && !has_person && !ignored
}
