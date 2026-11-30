//! The Anthropic API key in Windows Credential Manager (T7.4g).
//!
//! The key is pasted once on the Summaries page and kept as a generic credential of the
//! Windows account (encrypted to it, local-machine persistence: never roaming), never in
//! Earshot's database, logs, events or IPC responses. The UI can only store it, ask whether
//! one is stored and remove it ([`KeyVault`]); the runtime reads it when a summary service
//! is built ([`ApiKeyStore`]) as `earshot_llm`'s redacted [`ApiKey`]. The Win32 calls and
//! all their `unsafe` live in `credentials_win.rs`; this file is portable.
//!
//! The blob is the runtime's key record ([`KeyRecord`], T10.10c): the key together with the
//! address it was saved for, so a read can never pair the key with another save's address. A
//! blob saved before T10.10c is the key's text alone and reads as a key with no address
//! ([`earshot_runtime::summary_settings::SavedKey::unaddressed`]).
//!
//! What is wiped (zeroed before it is freed): the record handed to `CredWriteW` and the copy
//! `credentials_win::write` makes of it, the blob `CredReadW` returns (before `CredFree`) and
//! the copy made of it, and the IPC argument of `set_api_key` ([`wipe_string`]). What is not:
//! the [`ApiKey`] built from a read is wiped on drop by `earshot_llm`, but `ApiKey::new` and
//! the request header values the earshot-llm client builds from it make copies, and anything
//! Tauri's IPC layer buffered stays. Those are ordinary heap memory freed without zeroing.

use earshot_runtime::summary_settings::{
    ApiKeyError, ApiKeyStore, KeyRecord, SavedKey, read_key_record,
};

/// The Credential Manager target of the Anthropic API key.
pub const ANTHROPIC_KEY_TARGET: &str = "Earshot/anthropic-api-key";
/// The user name stored with it (Credential Manager shows it; not a secret).
const KEY_USER: &str = "Earshot";

/// What the Summaries page may do with the key: store it, ask whether one is stored,
/// remove it. Reading it is only [`ApiKeyStore`] (the runtime, at use time).
pub trait KeyVault: ApiKeyStore + Send + Sync {
    /// Stores `key` (replacing an earlier one), after `summary_settings::checked_key` (inside
    /// [`KeyRecord::new`]), as saved for `address` (`summary_settings::anthropic_key_address`),
    /// in one record ([`KeyRecord`]).
    ///
    /// # Errors
    /// [`ApiKeyError::Invalid`] (nothing stored); the store failing.
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError>;
    /// Whether a key is stored.
    ///
    /// # Errors
    /// The store failing.
    fn has(&self) -> Result<bool, ApiKeyError>;
    /// Removes the stored key; no key is not an error.
    ///
    /// # Errors
    /// The store failing.
    fn remove(&self) -> Result<(), ApiKeyError>;
}

/// Zeroes and drops a string that held the key (the IPC argument), where the platform code
/// can wipe; elsewhere it is only dropped.
pub fn wipe_string(s: String) {
    #[cfg(windows)]
    crate::credentials_win::wipe(s.into_bytes());
    #[cfg(not(windows))]
    drop(s);
}

/// The key and address of a stored credential blob ([`read_key_record`]), `None` for an
/// empty one.
///
/// # Errors
/// A blob that is not a key record (the wording from before T10.10c, which already asked for
/// the key again).
fn key_of(blob: &[u8]) -> Result<Option<SavedKey>, ApiKeyError> {
    read_key_record(blob).map_err(|_| ApiKeyError::Store(KEY_UNREADABLE.to_owned()))
}

/// The window's words for a stored key that cannot be read (T10.10c review, the coordinator's
/// ruling). Every [`ApiKeyError::Store`] this module makes holds the whole text the window shows
/// (`summaries::key_error`), never Windows' own message.
pub const KEY_UNREADABLE: &str =
    "Windows Credential Manager failed: the saved key cannot be read; remove it and save it again";

/// The window's words for a Credential Manager call that failed, on a read, a save or a
/// removal (the owner's copy, word for word): `code` is the call's HRESULT, written as the
/// capture copy writes one (`follow::windows_error_detail`: `0x` and eight hex digits).
#[must_use]
pub fn store_failed(code: i32) -> String {
    // The HRESULT's bits as hex, as the capture copy does.
    let bits = u32::from_ne_bytes(code.to_ne_bytes());
    format!("Windows Credential Manager failed (error {bits:#010x}). Try again.")
}

/// Windows Credential Manager under one target name.
#[derive(Debug, Clone)]
pub struct CredentialManager {
    target: String,
}

impl CredentialManager {
    /// The Anthropic API key ([`ANTHROPIC_KEY_TARGET`]).
    #[must_use]
    pub fn anthropic() -> Self {
        Self::with_target(ANTHROPIC_KEY_TARGET)
    }

    /// Under `target` (tests use their own).
    #[must_use]
    pub fn with_target(target: &str) -> Self {
        Self {
            target: target.to_owned(),
        }
    }
}

#[cfg(windows)]
fn store_error(e: &windows::core::Error) -> ApiKeyError {
    // Fixed copy with the error number only: Windows' message text never reaches the window.
    ApiKeyError::Store(store_failed(e.code().0))
}

impl ApiKeyStore for CredentialManager {
    #[cfg(windows)]
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        let Some(blob) = crate::credentials_win::read(&self.target).map_err(|e| store_error(&e))?
        else {
            return Ok(None);
        };
        let key = key_of(&blob);
        crate::credentials_win::wipe(blob);
        key
    }

    #[cfg(not(windows))]
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        Err(ApiKeyError::Unsupported)
    }
}

impl KeyVault for CredentialManager {
    #[cfg(windows)]
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        // The record is wiped when dropped; `write` wipes its own copy.
        let record = KeyRecord::new(address, key)?;
        crate::credentials_win::write(&self.target, KEY_USER, record.as_bytes())
            .map_err(|e| store_error(&e))
    }

    #[cfg(windows)]
    fn has(&self) -> Result<bool, ApiKeyError> {
        match crate::credentials_win::read(&self.target).map_err(|e| store_error(&e))? {
            Some(blob) => {
                let some = !blob.is_empty();
                crate::credentials_win::wipe(blob);
                Ok(some)
            }
            None => Ok(false),
        }
    }

    #[cfg(windows)]
    fn remove(&self) -> Result<(), ApiKeyError> {
        crate::credentials_win::delete(&self.target)
            .map(|_| ())
            .map_err(|e| store_error(&e))
    }

    #[cfg(not(windows))]
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        drop(KeyRecord::new(address, key)?);
        let _ = (&self.target, KEY_USER);
        Err(ApiKeyError::Unsupported)
    }

    #[cfg(not(windows))]
    fn has(&self) -> Result<bool, ApiKeyError> {
        Err(ApiKeyError::Unsupported)
    }

    #[cfg(not(windows))]
    fn remove(&self) -> Result<(), ApiKeyError> {
        Err(ApiKeyError::Unsupported)
    }
}

/// An in-memory [`KeyVault`] for tests (the key never reaches a real store).
#[cfg(test)]
#[derive(Debug, Default)]
pub struct MemoryVault {
    /// The stored blob, as Credential Manager would hold it.
    blob: std::sync::Mutex<Option<Vec<u8>>>,
    /// Make every call fail with this store error.
    pub broken: Option<String>,
}

#[cfg(test)]
impl MemoryVault {
    /// A vault whose every call fails as Credential Manager failing with the HRESULT `code`.
    pub fn broken(code: i32) -> Self {
        Self {
            blob: std::sync::Mutex::new(None),
            broken: Some(store_failed(code)),
        }
    }

    /// Stores `blob` as it is (a record from before T10.10c: the key's text alone).
    pub fn put_blob(&self, blob: &[u8]) {
        *self.blob.lock().unwrap() = Some(blob.to_vec());
    }

    fn check(&self) -> Result<std::sync::MutexGuard<'_, Option<Vec<u8>>>, ApiKeyError> {
        match &self.broken {
            Some(e) => Err(ApiKeyError::Store(e.clone())),
            None => Ok(self.blob.lock().unwrap()),
        }
    }
}

#[cfg(test)]
impl ApiKeyStore for MemoryVault {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        match self.check()?.as_deref() {
            Some(blob) => key_of(blob),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
impl KeyVault for MemoryVault {
    fn save(&self, key: &str, address: &str) -> Result<(), ApiKeyError> {
        let record = KeyRecord::new(address, key)?;
        *self.check()? = Some(record.as_bytes().to_vec());
        Ok(())
    }
    fn has(&self) -> Result<bool, ApiKeyError> {
        Ok(self.check()?.is_some())
    }
    fn remove(&self) -> Result<(), ApiKeyError> {
        *self.check()? = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use earshot_runtime::summary_settings::{ApiKey, MAX_KEY_BYTES, checked_key};

    const SECRET: &str = "sk-ant-api03-credential-test-0123456789";

    #[test]
    fn credentials_checked_key_trims_and_refuses_what_is_not_a_key() {
        assert_eq!(checked_key(&format!("  {SECRET}\n")).unwrap(), SECRET);
        for bad in [
            String::new(),
            "   ".into(),
            format!("{SECRET} {SECRET}"),
            format!("{SECRET}\n{SECRET}"),
            format!("{SECRET}\u{7}"),
            "k".repeat(MAX_KEY_BYTES + 1),
        ] {
            let e = checked_key(&bad).unwrap_err();
            assert!(matches!(e, ApiKeyError::Invalid(_)), "{e:?}");
            assert!(!e.to_string().contains(SECRET), "{e}");
        }
        assert!(checked_key(&"k".repeat(MAX_KEY_BYTES)).is_ok());
    }

    /// A blob reads as the key with the address its record names; a blob from before T10.10c
    /// (the key's text alone) as the key with no address; anything else is a store error that
    /// names no key.
    #[test]
    fn credentials_blob_reads_as_a_redacted_key_and_its_address() {
        let record = KeyRecord::new("api.anthropic.com:443", SECRET).unwrap();
        let saved = key_of(record.as_bytes()).unwrap().unwrap();
        assert_eq!(saved.address(), Some("api.anthropic.com:443"));
        assert!(!format!("{saved:?}").contains(SECRET));
        assert_eq!(Some(saved.into_key()), ApiKey::new(SECRET));
        // Before T10.10c.
        let old = key_of(SECRET.as_bytes()).unwrap().unwrap();
        assert_eq!(old.address(), None);
        assert_eq!(Some(old.into_key()), ApiKey::new(SECRET));
        assert_eq!(key_of(b"").unwrap(), None);
        for bad in [
            vec![0xff, 0xfe],
            b"\x02\0\0\0api.anthropic.com:443\0sk-ant-newer".to_vec(),
            b"\x01\0\0\0api.anthropic.com:443".to_vec(),
        ] {
            let e = key_of(&bad).unwrap_err();
            assert_eq!(e, ApiKeyError::Store(KEY_UNREADABLE.into()));
        }
        // White space only (before T10.10c) was no key, and still is.
        assert_eq!(key_of(b"   ").unwrap(), None);
    }

    #[test]
    fn credentials_manager_debug_names_only_the_target() {
        let m = CredentialManager::anthropic();
        assert_eq!(
            format!("{m:?}"),
            format!("CredentialManager {{ target: {ANTHROPIC_KEY_TARGET:?} }}")
        );
    }

    /// Deletes the test credential when the test ends, passed or failed.
    #[cfg(windows)]
    struct Cleanup(CredentialManager);

    #[cfg(windows)]
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.remove();
        }
    }

    #[cfg(windows)]
    #[test]
    fn credentials_round_trip_through_windows_credential_manager() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let target = format!("Earshot/test-api-key-{}-{nanos}", std::process::id());
        let vault = CredentialManager::with_target(&target);
        let cleanup = Cleanup(vault.clone());
        assert!(!vault.has().unwrap(), "a fresh target holds nothing");
        assert_eq!(vault.anthropic_key().unwrap(), None);
        vault.remove().expect("removing nothing is not an error");
        let address = "api.anthropic.com:443";
        let key = |v: &CredentialManager| v.anthropic_key().unwrap().map(SavedKey::into_key);
        vault.save(&format!(" {SECRET} "), address).unwrap();
        assert!(vault.has().unwrap());
        // The blob is the key record, address and key together (T10.10c).
        let blob = crate::credentials_win::read(&target).unwrap().unwrap();
        assert_eq!(blob, format!("\u{1}\0\0\0{address}\0{SECRET}").into_bytes());
        crate::credentials_win::wipe(blob);
        let saved = vault.anthropic_key().unwrap().unwrap();
        assert_eq!(saved.address(), Some(address));
        assert_eq!(Some(saved.into_key()), ApiKey::new(SECRET));
        // A second save replaces the first, address included.
        vault.save("sk-ant-replaced", "[::1]:8080").unwrap();
        assert_eq!(
            vault.anthropic_key().unwrap().unwrap().address(),
            Some("[::1]:8080")
        );
        assert_eq!(key(&vault), ApiKey::new("sk-ant-replaced"));
        // A refused key changes nothing.
        assert!(vault.save("two words", address).is_err());
        assert_eq!(key(&vault), ApiKey::new("sk-ant-replaced"));
        // A blob saved before T10.10c reads as the key with no address.
        crate::credentials_win::write(&target, KEY_USER, SECRET.as_bytes()).unwrap();
        let old = vault.anthropic_key().unwrap().unwrap();
        assert_eq!(old.address(), None);
        assert_eq!(Some(old.into_key()), ApiKey::new(SECRET));
        vault.remove().unwrap();
        assert!(!vault.has().unwrap());
        assert_eq!(vault.anthropic_key().unwrap(), None);
        drop(cleanup);
        assert!(!vault.has().unwrap());
    }
}
