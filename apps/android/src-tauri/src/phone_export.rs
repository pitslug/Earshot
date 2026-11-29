//! Exporting one stored meeting from the phone (T10.5c). Compiled on every target so its rules
//! are tested on the host; `vault_plugin.rs` (Android only) gives the [`TreeVault`] over the
//! vault's documents.
//!
//! - **A vault folder is chosen** ([`crate::vault_folder`]): the note is written there through
//!   [`earshot_runtime::export::export_meeting_in`] over
//!   [`SafVaultFs`](earshot_vault_android::SafVaultFs), the export the desktop runs (its record,
//!   fingerprint, lease and every vault rule), into the subfolder [`PHONE_EXPORT_FOLDER`]. One
//!   [`android::Attachment`](earshot_vault_android::android::Attachment) is held for the whole
//!   run, on the command's own thread, never Android's main thread. A folder the plugin cannot
//!   reach now (not ready, the grant taken back) is refused before anything is written.
//! - **No folder is chosen**: the note is rendered
//!   ([`earshot_runtime::export::render_note`]: nothing written, no export record) and handed
//!   to the share sheet ([`VaultBridge::share`]) as the note's file name and its whole Markdown.
//!   No record means no re-export question after a share: sharing replaces no note. The note
//!   goes as text today; T10.5 adds the file route for long notes (a shared file through a
//!   FileProvider), because an Intent's text is bounded by Android's binder limit.
//!
//! Whether to ask the re-export question (T14.63) is the UI's: it asks with the shared copy of
//! `fixtures/ui/reexport_copy_cases.json` when a folder is chosen and the meeting's detail says
//! it was exported. Every refusal here is fixed copy chosen by the error's kind (the desktop's
//! rule, `plain_text::runtime_text`), in the phone's words; never an error's own text or a
//! path. This changes neither the vault record nor any grant, so it holds no
//! [`crate::vault_folder::VaultSteps`]: a folder cleared meanwhile fails the run with the vault
//! copy, because its grant is released. A file failure during the run (the export's
//! `StoreError::Io`, after the vault passed its first check) is the vault copy too, and an
//! unknown or deleted meeting is the shared `meeting_not_found` refusal.

use std::path::Path;

use earshot_core::export::ExportOptions;
use earshot_core::identity::EntityId;
use earshot_runtime::{BoxRng, RuntimeError, Services};
use earshot_store::{ExportReport, StoreError, VaultFs};
use serde::{Deserialize, Serialize};

use crate::PhoneError;
use crate::vault_folder::{Records, ShareArgs, StoreFailed, VaultBridge};

/// The subfolder of the vault folder notes go into: the desktop's default
/// ([`earshot_runtime::export_settings::DEFAULT_FOLDER`], `ExportOptions::default()`). The
/// phone has no subfolder setting.
pub const PHONE_EXPORT_FOLDER: &str = earshot_runtime::export_settings::DEFAULT_FOLDER;

/// What one export run through the vault backend gives.
pub type Exported = Result<ExportReport, RuntimeError>;

/// The chosen tree as a vault backend (a seam: the host tests export into a temp folder).
pub trait TreeVault: Send + Sync + 'static {
    /// Runs `export` once with the tree `uri` as a [`VaultFs`] and the path of its root, the
    /// thread attached to the Java VM for the whole run; `None` when it could not attach
    /// (nothing ran).
    fn run(
        &self,
        uri: &str,
        export: &mut dyn FnMut(&dyn VaultFs, &Path) -> Exported,
    ) -> Option<Exported>;
}

/// What an export did (shape pinned with the TypeScript type by
/// `fixtures/ui/phone_export_done_cases.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneExportDone {
    /// The note's path inside the vault folder; `None` when the note went to the share sheet.
    pub note_path: Option<String>,
}

/// What the phone says when the note could not be written to the vault folder: the desktop's
/// words, with the phone's Settings in place of its page.
pub const EXPORT_VAULT_COPY: &str = "Earshot could not write the note to your Obsidian vault. \
     Check the vault folder in Settings, then try again.";

/// What the phone says while the store or the note was busy (the desktop's words).
pub const EXPORT_TRY_AGAIN_COPY: &str =
    "Earshot was busy with this meeting. Try again in a moment.";

/// What the phone says when the share sheet could not open.
pub const SHARE_FAILED_COPY: &str = "The share sheet could not open. Try again.";

/// What the phone says when an export failed for any other reason.
pub const EXPORT_FAILED_COPY: &str = "Earshot could not export this meeting. Try again.";

/// What the phone says on a build without the plugin (a desktop build of this crate).
pub const EXPORT_NOT_HERE_COPY: &str = "Exporting a meeting works only on the phone.";

fn vault_failed() -> PhoneError {
    PhoneError::new("vault_unusable", EXPORT_VAULT_COPY, false)
}

/// An export's failure in fixed copy, by kind.
fn export_error(e: RuntimeError) -> PhoneError {
    match e {
        RuntimeError::MeetingBusy(_) => {
            PhoneError::new("meeting_busy", crate::MEETING_BUSY_COPY, true)
        }
        RuntimeError::Store(StoreError::SchemaTooNew { .. }) => crate::data_folder_error(Some(&e)),
        RuntimeError::Store(s) if s.is_retryable() => {
            PhoneError::new("busy", EXPORT_TRY_AGAIN_COPY, true)
        }
        RuntimeError::Store(StoreError::Vault(_)) => vault_failed(),
        RuntimeError::Internal(earshot_runtime::export::NO_SUCH_MEETING) => PhoneError::new(
            earshot_views::MEETING_NOT_FOUND_KIND,
            earshot_views::MEETING_NOT_FOUND_COPY,
            false,
        ),
        other => PhoneError::new("internal", EXPORT_FAILED_COPY, other.is_retryable()),
    }
}

/// A failure of the vault run: a file failure there (the folder cleared or its grant taken back
/// after the first check) is the vault copy; anything else as [`export_error`].
fn run_error(e: RuntimeError) -> PhoneError {
    match e {
        RuntimeError::Store(StoreError::Io(_)) => vault_failed(),
        other => export_error(other),
    }
}

/// The note's file name without `.md`: the share's subject.
fn share_title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

/// Exports `meeting` (module docs): into the chosen vault folder, else to the share sheet.
///
/// # Errors
/// Fixed copy: [`EXPORT_VAULT_COPY`] for a folder that cannot be written to now,
/// [`SHARE_FAILED_COPY`], a busy meeting or store, [`EXPORT_FAILED_COPY`] otherwise.
pub fn export(
    services: &Services,
    meeting: EntityId,
    records: &dyn Records,
    bridge: &dyn VaultBridge,
    vault: &dyn TreeVault,
    rng: &mut BoxRng,
) -> Result<PhoneExportDone, PhoneError> {
    let options = ExportOptions {
        folder: PHONE_EXPORT_FOLDER.to_owned(),
        ..ExportOptions::default()
    };
    let kept = records
        .kept()
        .map_err(|StoreFailed| PhoneError::new("internal", EXPORT_FAILED_COPY, true))?;
    let Some(kept) = kept else {
        let note = earshot_runtime::export::render_note(services, meeting, &options)
            .map_err(export_error)?;
        bridge
            .share(ShareArgs {
                title: share_title(note.path.as_str()),
                text: note.to_file(),
            })
            .map_err(|_| PhoneError::new("share_failed", SHARE_FAILED_COPY, true))?;
        return Ok(PhoneExportDone { note_path: None });
    };
    let uri = kept.tree_uri();
    if !bridge.ready() || !bridge.grant_held(uri) {
        return Err(vault_failed());
    }
    let report = vault
        .run(uri, &mut |fs, root| {
            earshot_runtime::export::export_meeting_in(
                services, fs, root, meeting, &options, &mut **rng,
            )
        })
        .ok_or_else(vault_failed)?
        .map_err(run_error)?;
    Ok(PhoneExportDone {
        note_path: Some(report.path.as_str().to_owned()),
    })
}

#[cfg(test)]
#[path = "phone_export/tests.rs"]
mod tests;
