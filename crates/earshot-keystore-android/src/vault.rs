//! The phone's [`SyncVault`] ([`KeystoreVault`], T10.8d wires it) and API key store
//! ([`KeystoreApiKeys`], for T10.10), both over [`Secrets`].
//!
//! [`KeystoreVault`] keeps the desktop's rules (`sync_vault.rs`) and one more: a save deletes the
//! old token before it writes the new key, then the token, and a save that cannot keep the token
//! removes the key, so whenever a save stops (a failure or the app killed) what is left is the
//! old pair, the new pair or "not set up", never a new key with the old token. Each save, load,
//! has and removal holds the secrets once for all its calls ([`Secrets::hold`]), so a load in
//! this process never reads half of a save; a key that is not 32 bytes, a
//! token that is not UTF-8 or over [`MAX_TOKEN_BYTES`], or a damaged file reads as not set up
//! (`Ok(None)`), so the person can pair again; a store that fails to answer is
//! [`VaultError::Store`], which the sync loop retries. Before the Kotlin side's init (and off
//! Android) every call fails with `Store`.

use earshot_runtime::summary_settings::{
    ApiKeyError, ApiKeyStore, KeyRecord, SavedKey, read_key_record,
};
use earshot_runtime::sync::{DeviceToken, SyncSecrets, SyncVault, VaultError, VaultKey};

use zeroize::Zeroize;

use crate::secrets::{Calls, Item, KEYSTORE_FAILED, Read, Secrets};

/// Longest token accepted when read back (the relay's are 44 characters; the desktop's limit).
pub const MAX_TOKEN_BYTES: usize = 256;

/// Longest API key kept (the secrets' own limit is larger; T10.10's caller checks the key's
/// form first).
pub const MAX_API_KEY_BYTES: usize = 1024;

/// The vault key and token in Android Keystore.
#[derive(Debug)]
pub struct KeystoreVault<C> {
    secrets: Secrets<C>,
}

impl<C: Calls> KeystoreVault<C> {
    /// The vault over `secrets`.
    #[must_use]
    pub fn new(secrets: Secrets<C>) -> Self {
        Self { secrets }
    }

    /// The secrets (tests).
    #[must_use]
    pub fn secrets(&self) -> &Secrets<C> {
        &self.secrets
    }
}

impl<C: Calls> SyncVault for KeystoreVault<C> {
    fn save(&self, key: &VaultKey, token: &DeviceToken) -> Result<(), VaultError> {
        let held = self.secrets.hold();
        // The old token goes first: from here until the new token is written, nothing reads as
        // set up, so a stop in between never pairs the new key with the old token.
        held.remove(Item::SyncToken)
            .map_err(|_| VaultError::Store)?;
        held.put(Item::SyncKey, key.as_bytes())
            .map_err(|_| VaultError::Store)?;
        if held
            .put(Item::SyncToken, token.as_str().as_bytes())
            .is_err()
        {
            // Never leave a key without its token.
            let _ = held.remove(Item::SyncKey);
            return Err(VaultError::Store);
        }
        Ok(())
    }

    fn has(&self) -> Result<bool, VaultError> {
        Ok(self.load()?.is_some())
    }

    fn remove(&self) -> Result<(), VaultError> {
        let held = self.secrets.hold();
        // Both are tried, the token first (a key alone reads as not set up).
        let token = held.remove(Item::SyncToken);
        let key = held.remove(Item::SyncKey);
        token.and(key).map_err(|_| VaultError::Store)
    }

    fn load(&self) -> Result<Option<SyncSecrets>, VaultError> {
        let held = self.secrets.hold();
        let Read::Secret(key) = held.get(Item::SyncKey).map_err(|_| VaultError::Store)? else {
            return Ok(None);
        };
        let Read::Secret(token) = held.get(Item::SyncToken).map_err(|_| VaultError::Store)? else {
            return Ok(None);
        };
        drop(held);
        // Something else wrote these files: treated as not set up. `key` and `token` are wiped
        // when dropped, and so is the array copy of the key.
        let Ok(mut bytes) = <[u8; 32]>::try_from(key.as_slice()) else {
            return Ok(None);
        };
        let key = VaultKey::from_bytes(bytes);
        bytes.zeroize();
        if token.len() > MAX_TOKEN_BYTES {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&token) else {
            return Ok(None);
        };
        Ok(Some(SyncSecrets {
            key,
            token: DeviceToken::new(text.to_owned()),
        }))
    }
}

/// Where the phone keeps the online summary service's API key (T10.10): the desktop's
/// `KeyVault` shape, never read back by a window.
pub trait ApiKeyVault: ApiKeyStore + Send + Sync {
    /// Stores `key` (trimmed), replacing an earlier one, as saved for `address`
    /// (`summary_settings::anthropic_key_address`), in one record ([`KeyRecord`], T10.10c).
    ///
    /// # Errors
    /// [`ApiKeyError::Invalid`] for an empty key, one over [`MAX_API_KEY_BYTES`] or one
    /// `summary_settings::checked_key` refuses (nothing stored); [`ApiKeyError::Store`] with
    /// fixed words.
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError>;
    /// Whether a key that reads is stored.
    ///
    /// # Errors
    /// [`ApiKeyError::Store`] with fixed words.
    fn has(&self) -> Result<bool, ApiKeyError>;
    /// Removes the stored key; no key is not an error.
    ///
    /// # Errors
    /// [`ApiKeyError::Store`] with fixed words.
    fn remove(&self) -> Result<(), ApiKeyError>;
}

/// The API key in Android Keystore.
#[derive(Debug)]
pub struct KeystoreApiKeys<C> {
    secrets: Secrets<C>,
}

impl<C: Calls> KeystoreApiKeys<C> {
    /// The store over `secrets`.
    #[must_use]
    pub fn new(secrets: Secrets<C>) -> Self {
        Self { secrets }
    }

    /// The secrets (tests).
    #[must_use]
    pub fn secrets(&self) -> &Secrets<C> {
        &self.secrets
    }
}

/// The store failing, in fixed words (never the key).
fn store_failed() -> ApiKeyError {
    ApiKeyError::Store(KEYSTORE_FAILED.to_owned())
}

impl<C: Calls> ApiKeyStore for KeystoreApiKeys<C> {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        let Read::Secret(bytes) = self.secrets.get(Item::ApiKey).map_err(|_| store_failed())?
        else {
            return Ok(None);
        };
        // A record that does not read (not UTF-8, a blank key, another version): no key, as a
        // damaged item (`bytes` is wiped when dropped; `ApiKey::new` wipes the copy it is
        // given).
        Ok(read_key_record(&bytes).ok().flatten())
    }
}

impl<C: Calls> ApiKeyVault for KeystoreApiKeys<C> {
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(ApiKeyError::Invalid("the key is empty"));
        }
        if key.len() > MAX_API_KEY_BYTES {
            return Err(ApiKeyError::Invalid("the key is too long"));
        }
        // The key and its address in one record (T10.10c), wrapped as the item `api-key` with
        // the item's name bound as before; the record is wiped when dropped.
        let record = KeyRecord::new(address, key)?;
        self.secrets
            .put(Item::ApiKey, record.as_bytes())
            .map_err(|_| store_failed())
    }

    fn has(&self) -> Result<bool, ApiKeyError> {
        Ok(self.anthropic_key()?.is_some())
    }

    fn remove(&self) -> Result<(), ApiKeyError> {
        self.secrets
            .remove(Item::ApiKey)
            .map_err(|_| store_failed())
    }
}
