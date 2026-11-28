//! The phone's Obsidian vault folder (T10.5bc): the Storage Access Framework tree URI the person
//! chose with Android's folder picker, and its display name. One device-local record
//! ([`PHONE_VAULT_KEY`], `version u32 LE | JSON`, never synced), written only here.
//!
//! The tree URI is a grant to one folder on this phone: it means nothing on another device and
//! names the person's own folder, so it is never logged, shown or put into an error, and
//! [`PhoneVault`]'s `Debug` leaves it out, and the folder's name with it. What is stored is checked first ([`PhoneVault::new`]:
//! the shape of a tree URI and a usable name); whether the app still holds the grant is
//! Android's to answer, so the phone checks it before it stores and every time it reads.
//!
//! A record this version cannot read reads as no folder chosen: the person chooses again.

use std::fmt;

use earshot_store::Store;
use serde::{Deserialize, Serialize};

use crate::RuntimeError;
use crate::local::DeviceRecord;

#[cfg(test)]
#[path = "phone_vault_tests.rs"]
mod tests;

/// `local_state` key of the phone's vault folder.
pub const PHONE_VAULT_KEY: &str = "settings/phone-vault";

/// The record's version, stored outside the payload.
const RECORD_VERSION: u32 = 1;

/// The longest tree URI kept (bytes; a picker's URI is far shorter).
pub const MAX_TREE_URI_BYTES: usize = 2048;

/// The longest folder name kept (characters).
pub const MAX_NAME_CHARS: usize = 255;

/// Why a chosen folder cannot be kept. Carries nothing of the URI or the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneVaultRefusal {
    /// Not a Storage Access Framework tree URI (`content://<authority>/tree/<document id>`).
    NotATree,
    /// The name is empty, too long or holds a control or format (Unicode Cf) character.
    BadName,
}

/// A chosen vault folder: a checked tree URI and its display name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneVault {
    tree_uri: String,
    name: String,
}

impl fmt::Debug for PhoneVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The tree URI and the folder's name are left out (module docs).
        f.debug_struct("PhoneVault").finish_non_exhaustive()
    }
}

/// Whether `uri` has the shape of a tree URI as Android's folder picker gives it:
/// `content://<authority>/tree/<document id>`, the authority and the (percent-encoded) id each
/// one non-empty path segment, with no query, fragment, white space or control character.
#[must_use]
pub fn is_tree_uri(uri: &str) -> bool {
    if uri.len() > MAX_TREE_URI_BYTES
        || uri
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '?' || c == '#')
    {
        return false;
    }
    let Some(rest) = uri.strip_prefix("content://") else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(authority), Some(tree), Some(id), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !authority.is_empty() && tree == "tree" && !id.is_empty()
}

impl PhoneVault {
    /// A folder to keep, checked: `tree_uri` must be a tree URI ([`is_tree_uri`]) and `name`
    /// (trimmed) non-empty, at most [`MAX_NAME_CHARS`] characters, with no control or format
    /// (Unicode Cf, `earshot_core::prompt::has_format_char`) character.
    ///
    /// # Errors
    /// The first rule broken.
    pub fn new(tree_uri: &str, name: &str) -> Result<Self, PhoneVaultRefusal> {
        if !is_tree_uri(tree_uri) {
            return Err(PhoneVaultRefusal::NotATree);
        }
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
            || earshot_core::prompt::has_format_char(name)
        {
            return Err(PhoneVaultRefusal::BadName);
        }
        Ok(PhoneVault {
            tree_uri: tree_uri.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The tree URI (never shown, logged or put into an error).
    #[must_use]
    pub fn tree_uri(&self) -> &str {
        &self.tree_uri
    }

    /// The folder's display name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

fn encode(vault: &PhoneVault) -> Result<Vec<u8>, RuntimeError> {
    earshot_store::encode_versioned(RECORD_VERSION, vault)
        .map_err(|_| RuntimeError::Internal("the vault folder record could not be written"))
}

/// The record's folder, re-checked; `None` for anything this version cannot read.
fn decode(bytes: &[u8]) -> Option<PhoneVault> {
    let (version, json) = earshot_store::split_version(bytes)?;
    if version != RECORD_VERSION {
        return None;
    }
    let stored: PhoneVault = serde_json::from_slice(json).ok()?;
    PhoneVault::new(&stored.tree_uri, &stored.name).ok()
}

/// The chosen folder; `None` when none is chosen or the record cannot be read.
///
/// # Errors
/// Store errors.
pub fn phone_vault(store: &Store) -> Result<Option<PhoneVault>, RuntimeError> {
    Ok(store
        .local_value(PHONE_VAULT_KEY)?
        .and_then(|bytes| decode(&bytes)))
}

/// Keeps `vault` as the chosen folder, replacing any earlier one.
///
/// # Errors
/// Store errors.
pub fn set_phone_vault(store: &mut Store, vault: &PhoneVault) -> Result<(), RuntimeError> {
    crate::local::set(store, &DeviceRecord::PhoneVault.key(), &encode(vault)?)?;
    Ok(())
}

/// Forgets the chosen folder (nothing chosen is fine).
///
/// # Errors
/// Store errors.
pub fn clear_phone_vault(store: &mut Store) -> Result<(), RuntimeError> {
    store.delete_local_value(DeviceRecord::PhoneVault.key().as_str())?;
    Ok(())
}
