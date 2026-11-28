//! A meeting kept on this computer (T12.13) as the meeting detail shows it, shared by the
//! desktop and the phone (T10.2b1b; moved from the desktop's `keep_local`, which keeps the one
//! way back to the summary writer). The rule and the record live in
//! `earshot_runtime::keep_local`; this module only maps them to the IPC types.

use earshot_runtime::keep_local::{SummaryPrivacy, summary_privacy};
use earshot_runtime::summary_settings::{SummaryWriter, summary_settings};
use earshot_store::Store;
use serde::Serialize;
use specta::Type;

/// A meeting whose summary is kept on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct KeptLocalView {
    /// The writer the Summaries page names when it would send the meeting elsewhere ("Claude
    /// Code", "Codex", "your own server"): what "Allow" lets summarise it. `None` while the
    /// writer is this computer or no summary, when allowing would change nothing today.
    pub writer: Option<String>,
}

/// The name the detail gives a writer that sends text off this computer, `None` for the others.
#[must_use]
pub fn remote_writer_name(writer: SummaryWriter) -> Option<&'static str> {
    match writer {
        SummaryWriter::ClaudeCode => Some("Claude Code"),
        SummaryWriter::Codex => Some("Codex"),
        SummaryWriter::OwnEndpoint => Some("your own server"),
        SummaryWriter::OnThisComputer | SummaryWriter::NoSummary => None,
    }
}

/// Whether `meeting` is kept on this computer, read under the caller's store lock. A record
/// that cannot be read counts as kept (`summary_privacy`); unreadable settings name no writer.
#[must_use]
pub fn kept_local_view(
    db: &Store,
    meeting: earshot_core::identity::EntityId,
) -> Option<KeptLocalView> {
    if summary_privacy(db, meeting) == SummaryPrivacy::Writer {
        return None;
    }
    let writer = summary_settings(db)
        .ok()
        .and_then(|(s, _)| remote_writer_name(s.writer))
        .map(str::to_owned);
    Some(KeptLocalView { writer })
}
