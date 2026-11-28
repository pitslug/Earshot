//! The phone's Obsidian vault folder (T10.5bc): choosing it with Android's folder picker,
//! reading whether it can still be used, and clearing it. Compiled on every target so its rules
//! are tested on the host; `vault_plugin.rs` (Android only) is the [`VaultBridge`] over the
//! Kotlin plugin `VaultPlugin` and the [`TreeCheck`] over the vault's documents.
//!
//! The folder is a tree URI with a persisted grant, kept through
//! [`earshot_runtime::phone_vault`]. Its rules:
//!
//! - **Choose**: the picker takes the grant (`takePersistableUriPermission`, read and write)
//!   and hands back the tree URI. The folder's name is read through its documents, off the main
//!   thread. It is kept only when it is a tree URI with a usable name and the grant is held;
//!   otherwise its new grant is released and the answer is fixed copy. Once it is kept, the
//!   previous folder's grant is released. Choosing the folder already kept releases nothing.
//! - **Clear**: the record is removed, then its grant released.
//! - **Read**: the name, and whether the folder can be used now: the plugin is ready
//!   (`SafDocuments.nativeInit` ran), the grant is still held, and the export's
//!   `validate_vault` passes through [`SafVaultFs`](earshot_vault_android::SafVaultFs). The store
//!   is never locked across a call into Android.
//!
//! The tree URI never leaves Rust and Kotlin: no view, error or log holds it.

use std::fmt;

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
pub const SHARE_NOTE: &str = "shareNote";

/// The plugin's rejection codes (`VaultPlugin.kt`'s companion constants).
pub const CANCELLED: &str = "cancelled";
/// See [`CANCELLED`].
pub const FAILED: &str = "failed";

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

/// Why the picker gave no folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickRefusal {
    /// The person closed the picker ([`CANCELLED`]).
    Cancelled,
    /// The picker could not open or its grant could not be taken (anything else).
    Failed,
}

impl PickRefusal {
    /// The refusal a plugin rejection `code` stands for.
    #[must_use]
    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some(CANCELLED) => Self::Cancelled,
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

    /// Opens the share sheet with one note as `text/markdown` text (T10.5 shares through it).
    ///
    /// # Errors
    /// The share sheet could not open.
    fn share(&self, args: ShareArgs) -> Result<(), PickRefusal>;
}

/// The tree's documents, as the steps read them (off the main thread).
pub trait TreeCheck: Send + Sync + 'static {
    /// The tree's root folder name; `None` when it cannot be read.
    fn name(&self, uri: &str) -> Option<String>;

    /// Whether the export's `validate_vault` passes on the tree.
    fn usable(&self, uri: &str) -> bool;
}

/// Whether `validate_vault` passes through `SafVaultFs` over `docs` (the [`TreeCheck::usable`]
/// rule, the same call the export makes first).
pub fn usable_through<D: earshot_vault_android::Documents>(docs: D) -> bool {
    let fs = earshot_vault_android::SafVaultFs::new(VAULT_ROOT, docs);
    earshot_store::validate_vault(&fs, std::path::Path::new(VAULT_ROOT)).is_ok()
}

/// What Settings shows of the vault folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneVaultView {
    /// The chosen folder's name; `None` when none is chosen.
    pub name: Option<String>,
    /// Whether the chosen folder can be written to now (false when none is chosen).
    pub usable: bool,
}

/// What the phone says when a chosen folder cannot be kept.
pub const FOLDER_REFUSED_COPY: &str = "Earshot can't use that folder. Choose another one.";

/// What the phone says when the folder picker could not open.
pub const PICKER_FAILED_COPY: &str = "The folder picker could not open. Try again.";

/// What the phone says when the vault folder could not be read or saved.
pub const FOLDER_FAILED_COPY: &str = "Earshot could not save the vault folder. Try again.";

/// What the phone says on a build without the folder picker (a desktop build of this crate).
pub const NOT_HERE_COPY: &str = "A vault folder can be chosen only on the phone.";

fn store_failed() -> PhoneError {
    PhoneError::new("internal", FOLDER_FAILED_COPY, true)
}

/// The kept folder, read under a short store lock.
fn kept(services: &Services) -> Result<Option<PhoneVault>, PhoneError> {
    phone_vault::phone_vault(&services.store()).map_err(|_| store_failed())
}

/// The view of `vault` (module docs: when it is usable). No store lock is held.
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
            usable: bridge.ready() && bridge.grant_held(v.tree_uri()) && check.usable(v.tree_uri()),
        },
    }
}

/// What Settings shows (module docs, Read).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn read(
    services: &Services,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<PhoneVaultView, PhoneError> {
    let vault = kept(services)?;
    Ok(view_of(vault.as_ref(), bridge, check))
}

/// Opens the picker and keeps the folder chosen (module docs, Choose); `None` when the person
/// closed the picker (nothing changed).
///
/// # Errors
/// [`FOLDER_REFUSED_COPY`] for a folder that cannot be kept, [`PICKER_FAILED_COPY`], or fixed
/// copy of a store failure.
pub fn choose(
    services: &Services,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<Option<PhoneVaultView>, PhoneError> {
    let uri = match bridge.choose() {
        Ok(uri) => uri,
        Err(PickRefusal::Cancelled) => return Ok(None),
        Err(PickRefusal::Failed) => {
            return Err(PhoneError::new("vault_picker", PICKER_FAILED_COPY, true));
        }
    };
    // A record that cannot be read keeps the new grant: without it nothing tells whether that
    // grant is the kept folder's own, and a grant too many is the safe way round.
    let old = kept(services)?;
    let is_kept = old.as_ref().is_some_and(|v| v.tree_uri() == uri);
    // The new grant goes back unless it is the kept folder's own.
    let give_back = || {
        if !is_kept {
            bridge.release(&uri);
        }
    };
    let checked = phone_vault::is_tree_uri(&uri)
        .then(|| check.name(&uri))
        .flatten()
        .and_then(|name| PhoneVault::new(&uri, &name).ok())
        .filter(|_| bridge.grant_held(&uri));
    let Some(vault) = checked else {
        give_back();
        return Err(PhoneError::new("vault_folder", FOLDER_REFUSED_COPY, false));
    };
    if phone_vault::set_phone_vault(&mut services.store(), &vault).is_err() {
        give_back();
        return Err(store_failed());
    }
    if let Some(old) = &old
        && old.tree_uri() != vault.tree_uri()
    {
        bridge.release(old.tree_uri());
    }
    Ok(Some(view_of(Some(&vault), bridge, check)))
}

/// Forgets the folder and releases its grant (module docs, Clear).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn clear(
    services: &Services,
    bridge: &dyn VaultBridge,
    check: &dyn TreeCheck,
) -> Result<PhoneVaultView, PhoneError> {
    let old = kept(services)?;
    phone_vault::clear_phone_vault(&mut services.store()).map_err(|_| store_failed())?;
    if let Some(old) = &old {
        bridge.release(old.tree_uri());
    }
    Ok(view_of(None, bridge, check))
}

#[cfg(test)]
#[path = "vault_folder/tests.rs"]
mod tests;
