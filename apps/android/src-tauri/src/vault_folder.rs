//! The phone's Obsidian vault folder (T10.5bc): choosing it with Android's folder picker,
//! reading whether it can still be used, and clearing it. Compiled on every target so its rules
//! are tested on the host; `vault_plugin.rs` (Android only) is the [`VaultBridge`] over the
//! Kotlin plugin `VaultPlugin` and the [`TreeCheck`] over the vault's documents.
//!
//! The folder is a tree URI with a persisted grant, kept through
//! [`earshot_runtime::phone_vault`] ([`Records`]). Its rules:
//!
//! - **Choose** (one at a time, [`VaultSteps`]): refused at once when the plugin is not ready.
//!   The picker takes the grant (`takePersistableUriPermission`, read and write) and hands back
//!   the tree URI. The folder is kept only when it is a tree URI, its root reads as a folder
//!   with a usable name, the grant is held and the export's `validate_vault` passes through
//!   [`SafVaultFs`](earshot_vault_android::SafVaultFs) (the one step here that writes to the
//!   vault: a probe, deleted again). Otherwise its new grant is released, unless it is the kept
//!   folder's own, and the answer is fixed copy. Once it is kept, every other persisted grant is
//!   released (`releaseOthers`), so a grant left by a crash between the picker and the store is
//!   gone at the next choose.
//! - **Clear** (one at a time): the record is removed, then every persisted grant released.
//! - **Read** never writes to the vault: the name, and whether the folder can be used now: the
//!   plugin is ready (`SafDocuments.nativeInit` ran), the grant is still held, and the tree's
//!   root reads as a folder (one read-only query). A folder passed `validate_vault` when it was
//!   chosen, and the export runs it again first (T10.5).
//!
//! The store is never locked across a call into Android. The tree URI never leaves Rust and
//! Kotlin: no view, error or log holds it.

use std::fmt;
use std::sync::{Mutex, MutexGuard, TryLockError};

use earshot_runtime::Services;
use earshot_runtime::phone_vault::{self, PhoneVault};
use serde::{Deserialize, Serialize};

use crate::PhoneError;

/// The Tauri plugin's name.
pub const PLUGIN_NAME: &str = "vault";
/// The Kotlin class of the plugin (`VaultPlugin.kt`, in `recording::PLUGIN_PACKAGE`).
pub const PLUGIN_CLASS: &str = "VaultPlugin";

/// The plugin's commands (method names of `VaultPlugin.kt`).
pub const IS_READY: &str = "isReady";
/// See [`IS_READY`].
pub const CHOOSE_FOLDER: &str = "chooseFolder";
/// See [`IS_READY`].
pub const GRANT_HELD: &str = "grantHeld";
/// See [`IS_READY`].
pub const RELEASE_GRANT: &str = "releaseGrant";
/// See [`IS_READY`].
pub const RELEASE_OTHERS: &str = "releaseOthers";
/// See [`IS_READY`].
pub const SHARE_NOTE: &str = "shareNote";
/// See [`IS_READY`].
pub const SHARE_NOTE_FILE: &str = "shareNoteFile";

/// The folder of the app's private cache long notes are written to for the share sheet
/// (`VaultPlugin.kt`'s `SHARED_DIR`, the FileProvider's one `cache-path` in `file_paths.xml`).
/// Each file share writes its note into a subfolder of its own with a random name
/// (`UUID.randomUUID()`), so each share has its own URI: a later share never deletes a file an
/// app chosen earlier may still be reading, and an earlier grant never reads a newer note.
/// Subfolders older than [`SHARED_NOTE_MAX_AGE_MS`] (either way round, for a clock moved) are
/// swept when the plugin loads and before each file share; a share that fails deletes its own
/// at once. Anything that later deletes a meeting on the phone must also sweep this folder
/// (a shared copy of its note may still be there).
pub const SHARED_NOTES_DIR: &str = "shared-notes";
/// How long a shared note's subfolder is kept (`VaultPlugin.kt`'s `SHARED_MAX_AGE_MS`): 24 hours,
/// a judgement long enough for an app that reads a shared file late (a mail draft).
pub const SHARED_NOTE_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// The FileProvider's authority after the application id (`AndroidManifest.xml`'s
/// `${applicationId}.fileprovider`, `VaultPlugin.kt`'s `AUTHORITY_SUFFIX`).
pub const FILE_PROVIDER_SUFFIX: &str = ".fileprovider";

/// The plugin's rejection codes (`VaultPlugin.kt`'s companion constants), each raised on one
/// path only.
///
/// The person closed the picker.
pub const CANCELLED: &str = "cancelled";
/// The person chose a folder but its grant could not be kept (`takePersistableUriPermission`
/// refused it).
pub const NOT_KEPT: &str = "not_kept";
/// The picker or the share sheet could not open.
pub const FAILED: &str = "failed";
/// A long note could not be written to [`SHARED_NOTES_DIR`] for sharing (`shareNoteFile`).
pub const NOT_WRITTEN: &str = "not_written";

/// The path that stands for the tree's root folder in the export's paths (any absolute path
/// does: `SafVaultFs` maps it to the tree).
pub const VAULT_ROOT: &str = "/vault";

/// What a grant command names (`VaultPlugin.kt`'s `GrantArgs`).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct GrantArgs {
    /// The tree URI.
    pub uri: String,
}

/// Leaves the tree URI out.
impl fmt::Debug for GrantArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrantArgs").finish_non_exhaustive()
    }
}

/// What `releaseOthers` keeps (`VaultPlugin.kt`'s `KeepArgs`): every other persisted grant goes.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct KeepArgs {
    /// The tree URI whose grant stays; `None` releases every grant.
    pub keep: Option<String>,
}

/// Leaves the tree URI out.
impl fmt::Debug for KeepArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeepArgs")
            .field("keeps_one", &self.keep.is_some())
            .finish()
    }
}

/// What a share names (`VaultPlugin.kt`'s `ShareArgs`): one note as text.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ShareArgs {
    /// The note's title (the share's subject).
    pub title: String,
    /// The note's Markdown.
    pub text: String,
}

/// Leaves the note out (meeting content).
impl fmt::Debug for ShareArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareArgs").finish_non_exhaustive()
    }
}

/// What a file share names (`VaultPlugin.kt`'s `ShareFileArgs`): one long note, written to
/// [`SHARED_NOTES_DIR`] as `file_name` and shared through the FileProvider.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareFileArgs {
    /// The note's title (the share's subject).
    pub title: String,
    /// The note's file name: one plain name, no folder.
    pub file_name: String,
    /// The note's Markdown.
    pub text: String,
}

/// Leaves the note out (meeting content).
impl fmt::Debug for ShareFileArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareFileArgs").finish_non_exhaustive()
    }
}

/// The picker's answer (`chooseFolder` resolves with `uri`).
#[derive(Deserialize)]
pub struct Picked {
    /// The tree URI, its grant taken.
    pub uri: String,
}

/// `isReady`'s answer.
#[derive(Deserialize)]
pub struct Ready {
    /// Whether `SafDocuments.nativeInit` answered true in the plugin's `load`.
    pub ready: bool,
}

/// `grantHeld`'s answer.
#[derive(Deserialize)]
pub struct Held {
    /// Whether a persisted read and write grant is held for the URI.
    pub held: bool,
}

/// Why the plugin gave no folder (or no share).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickRefusal {
    /// [`CANCELLED`].
    Cancelled,
    /// [`NOT_KEPT`].
    NotKept,
    /// [`FAILED`], or anything else (an unknown code, a bridge failure).
    Failed,
    /// [`NOT_WRITTEN`]: a long note's file could not be written (only a file share gives it).
    NotWritten,
}

impl PickRefusal {
    /// The refusal a plugin rejection `code` stands for.
    #[must_use]
    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some(CANCELLED) => Self::Cancelled,
            Some(NOT_KEPT) => Self::NotKept,
            Some(NOT_WRITTEN) => Self::NotWritten,
            _ => Self::Failed,
        }
    }
}

/// The plugin, as the vault folder's steps reach it. Every call blocks until the plugin answers,
/// so none runs on Android's main thread.
pub trait VaultBridge: Send + Sync + 'static {
    /// Whether the plugin's `load` made the vault's JNI ready.
    fn ready(&self) -> bool;

    /// Opens the folder picker; the tree URI chosen, its grant taken.
    ///
    /// # Errors
    /// Why there is none.
    fn choose(&self) -> Result<String, PickRefusal>;

    /// Whether a persisted read and write grant is held for `uri` (false when it cannot be
    /// told).
    fn grant_held(&self, uri: &str) -> bool;

    /// Releases the persisted grant of `uri` (nothing when none is held).
    fn release(&self, uri: &str);

    /// Releases every persisted grant but `keep`'s (every one with `None`).
    fn release_others(&self, keep: Option<&str>);

    /// Opens the share sheet with one note as `text/markdown` text.
    ///
    /// # Errors
    /// The share sheet could not open.
    fn share(&self, args: ShareArgs) -> Result<(), PickRefusal>;

    /// Opens the share sheet with one long note as a `text/markdown` file (T10.5): written to
    /// the app's private [`SHARED_NOTES_DIR`] and shared through the FileProvider, read
    /// permission granted only to the app chosen.
    ///
    /// # Errors
    /// [`PickRefusal::NotWritten`] when the note could not be written, else the share sheet
    /// could not open.
    fn share_file(&self, args: ShareFileArgs) -> Result<(), PickRefusal>;
}

/// The tree's documents, as the steps read them (off the main thread).
pub trait TreeCheck: Send + Sync + 'static {
    /// The name of the tree's root when it reads as a folder (one read-only query); `None` when
    /// it cannot be read or is not a folder.
    fn folder_name(&self, uri: &str) -> Option<String>;

    /// Whether the export's `validate_vault` passes on the tree (it writes and deletes a probe:
    /// run only when a folder is chosen).
    fn validates(&self, uri: &str) -> bool;
}

/// The root's name when it reads as a folder (the [`TreeCheck::folder_name`] rule).
pub fn folder_name_through<D: earshot_vault_android::Documents>(docs: &D) -> Option<String> {
    docs.root()
        .ok()
        .filter(|doc| doc.is_dir)
        .map(|doc| doc.name)
}

/// Whether `validate_vault` passes through `SafVaultFs` over `docs` (the
/// [`TreeCheck::validates`] rule, the same call the export makes first).
pub fn validates_through<D: earshot_vault_android::Documents>(docs: D) -> bool {
    let fs = earshot_vault_android::SafVaultFs::new(VAULT_ROOT, docs);
    earshot_store::validate_vault(&fs, std::path::Path::new(VAULT_ROOT)).is_ok()
}

/// A failure of the store (which one is not told: the phone says only fixed copy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreFailed;

/// The kept folder's record ([`earshot_runtime::phone_vault`] on the app's store; a seam, so the
/// tests can make the store fail).
pub trait Records {
    /// The kept folder.
    ///
    /// # Errors
    /// The store failed.
    fn kept(&self) -> Result<Option<PhoneVault>, StoreFailed>;
    /// Keeps `vault`.
    ///
    /// # Errors
    /// The store failed.
    fn keep(&self, vault: &PhoneVault) -> Result<(), StoreFailed>;
    /// Forgets the kept folder.
    ///
    /// # Errors
    /// The store failed.
    fn forget(&self) -> Result<(), StoreFailed>;
}

/// Each step locks the store briefly, never across a call into Android.
impl Records for Services {
    fn kept(&self) -> Result<Option<PhoneVault>, StoreFailed> {
        phone_vault::phone_vault(&self.store()).map_err(|_| StoreFailed)
    }
    fn keep(&self, vault: &PhoneVault) -> Result<(), StoreFailed> {
        phone_vault::set_phone_vault(&mut self.store(), vault).map_err(|_| StoreFailed)
    }
    fn forget(&self) -> Result<(), StoreFailed> {
        phone_vault::clear_phone_vault(&mut self.store()).map_err(|_| StoreFailed)
    }
}

/// What Settings shows of the vault folder (shape pinned with the TypeScript type by
/// `fixtures/ui/phone_vault_view_cases.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneVaultView {
    /// The chosen folder's name; `None` when none is chosen.
    pub name: Option<String>,
    /// Whether the chosen folder can be written to now (false when none is chosen).
    pub usable: bool,
}

/// What the phone says when a chosen folder cannot be kept: not a folder Earshot can write to,
/// or its grant could not be kept.
pub const FOLDER_REFUSED_COPY: &str = "Earshot can't use that folder. Choose another one.";

/// What the phone says when the folder picker could not open.
pub const PICKER_FAILED_COPY: &str = "The folder picker could not open. Try again.";

/// What the phone says when the vault folder could not be read or saved.
pub const FOLDER_FAILED_COPY: &str = "Earshot could not save the vault folder. Try again.";

/// What the phone says when its vault access did not start (the plugin is not ready).
pub const NOT_READY_COPY: &str =
    "Earshot can't reach folders on this phone right now. Close Earshot and open it again.";

/// What the phone says to a second choose or clear while one is still going.
pub const STEP_BUSY_COPY: &str =
    "Earshot is still changing the vault folder. Try again in a moment.";

/// What the phone says on a build without the folder picker (a desktop build of this crate).
pub const NOT_HERE_COPY: &str = "A vault folder can be chosen only on the phone.";

fn store_failed() -> PhoneError {
    PhoneError::new("internal", FOLDER_FAILED_COPY, true)
}

fn refused() -> PhoneError {
    PhoneError::new("vault_folder", FOLDER_REFUSED_COPY, false)
}

/// Lets one choose or clear run at a time: Tauri keeps one activity-result slot per plugin, so
/// a second picker opened while one is showing would leave the first unanswered.
#[derive(Debug, Default)]
pub struct VaultSteps(Mutex<()>);

impl VaultSteps {
    /// The right to run a choose or clear, held until the guard drops.
    ///
    /// # Errors
    /// Kind `busy` ([`STEP_BUSY_COPY`], retryable) while another runs.
    pub fn begin(&self) -> Result<MutexGuard<'_, ()>, PhoneError> {
        match self.0.try_lock() {
            Ok(guard) => Ok(guard),
            // A step that panicked held nothing a later one depends on.
            Err(TryLockError::Poisoned(p)) => Ok(p.into_inner()),
            Err(TryLockError::WouldBlock) => Err(PhoneError::new("busy", STEP_BUSY_COPY, true)),
        }
    }
}

/// The view of `vault` (module docs, Read). No store lock is held.
fn view_of(
    vault: Option<&PhoneVault>,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> PhoneVaultView {
    match vault {
        None => PhoneVaultView {
            name: None,
            usable: false,
        },
        Some(v) => PhoneVaultView {
            name: Some(v.name().to_owned()),
            usable: bridge.ready()
                && bridge.grant_held(v.tree_uri())
                && check.folder_name(v.tree_uri()).is_some(),
        },
    }
}

/// What Settings shows (module docs, Read). Writes nothing anywhere.
///
/// # Errors
/// Fixed copy of a store failure.
pub fn read(
    records: &dyn Records,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<PhoneVaultView, PhoneError> {
    let vault = records.kept().map_err(|StoreFailed| store_failed())?;
    Ok(view_of(vault.as_ref(), bridge, check))
}

/// Opens the picker and keeps the folder chosen (module docs, Choose); `None` when the person
/// closed the picker (nothing changed). The caller holds [`VaultSteps::begin`].
///
/// # Errors
/// [`NOT_READY_COPY`], [`PICKER_FAILED_COPY`], [`FOLDER_REFUSED_COPY`] for a folder that cannot
/// be kept, or fixed copy of a store failure.
pub fn choose(
    records: &dyn Records,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<Option<PhoneVaultView>, PhoneError> {
    if !bridge.ready() {
        return Err(PhoneError::new("vault_not_ready", NOT_READY_COPY, false));
    }
    let uri = match bridge.choose() {
        Ok(uri) => uri,
        Err(PickRefusal::Cancelled) => return Ok(None),
        Err(PickRefusal::NotKept) => return Err(refused()),
        // Only a file share gives `NotWritten`: from the picker it is just a failure.
        Err(PickRefusal::Failed | PickRefusal::NotWritten) => {
            return Err(PhoneError::new("vault_picker", PICKER_FAILED_COPY, true));
        }
    };
    // A record that cannot be read keeps the new grant: without it nothing tells whether that
    // grant is the kept folder's own, and a grant too many is the safe way round (the next
    // choose or clear releases it).
    let old = records.kept().map_err(|StoreFailed| store_failed())?;
    let is_kept = old.as_ref().is_some_and(|v| v.tree_uri() == uri);
    // The new grant goes back unless it is the kept folder's own.
    let give_back = || {
        if !is_kept {
            bridge.release(&uri);
        }
    };
    let checked = phone_vault::is_tree_uri(&uri)
        .then(|| check.folder_name(&uri))
        .flatten()
        .and_then(|name| PhoneVault::new(&uri, &name).ok())
        .filter(|_| bridge.grant_held(&uri))
        .filter(|_| check.validates(&uri));
    let Some(vault) = checked else {
        give_back();
        return Err(refused());
    };
    if records.keep(&vault).is_err() {
        give_back();
        return Err(store_failed());
    }
    bridge.release_others(Some(vault.tree_uri()));
    Ok(Some(view_of(Some(&vault), bridge, check)))
}

/// Forgets the folder and releases every grant (module docs, Clear). The caller holds
/// [`VaultSteps::begin`].
///
/// # Errors
/// Fixed copy of a store failure (nothing is released then).
pub fn clear(
    records: &dyn Records,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<PhoneVaultView, PhoneError> {
    records.forget().map_err(|StoreFailed| store_failed())?;
    bridge.release_others(None);
    Ok(view_of(None, bridge, check))
}

#[cfg(test)]
#[path = "vault_folder/tests.rs"]
mod tests;
