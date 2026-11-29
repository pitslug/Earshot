//! [`Secrets`]: the wrapped secrets of the app's private files, over the Kotlin object's raw
//! calls ([`Calls`], one `KeystoreSecrets` function each, [`crate::bridge`]). Every rule lives
//! here, as plain Rust tested on the host; the JNI side (`android.rs`) only moves values and maps
//! Java exceptions by class ([`crate::bridge::exception_kind`]).
//!
//! The rules:
//! - **An item** ([`Item`]) is one file of the secrets folder, named by [`Item::file_name`]. Its
//!   secret is wrapped (AES-GCM under the Keystore key) with [`Item::aad`] bound in, so a file
//!   copied over another item's name does not open as that item.
//! - **A file** is [`MAGIC`], then the cipher's [`IV_LEN`]-byte IV, then the ciphertext with its
//!   [`TAG_LEN`]-byte tag: at most [`MAX_FILE`] bytes. A wrap whose answer is shorter than an IV
//!   and a tag is refused before anything is written.
//! - **A read** gives the item's secret, [`Read::Absent`] when there is no file (or it went away
//!   while being read), and [`Read::Damaged`] when the file is not of that shape or does not open
//!   (a wrong tag: another item's file, a key the system dropped, a key that is not the one
//!   that wrapped it, for instance after a restore). A read writes nothing: no file, and no
//!   Keystore key (the Kotlin side's unwrap only looks the key up; only a wrap makes one).
//! - **A write** replaces the item's file whole: any temp file an interrupted write left is
//!   deleted, then the Kotlin side writes a temp file (`<name>`[`TEMP_SUFFIX`]) and renames it.
//! - **A removal** deletes the item's file and its temp file, and succeeds when both are gone:
//!   the call said it deleted it, or a read after finds no file.
//! - **One at a time:** every call of every item in this process runs under one lock
//!   ([`Secrets::hold`]); a caller that reads or writes several items together holds it across
//!   all of them, so a read of two items never sees half of a save.
//! - **Errors** carry fixed words only (kinds kept), never a secret or a file's content.

use std::fmt;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};

use zeroize::Zeroizing;

/// The first bytes of every file: the format and its version.
pub const MAGIC: [u8; 4] = *b"EKS1";
/// The IV Android Keystore's AES-GCM gives (Keymint takes only 96-bit nonces).
pub const IV_LEN: usize = 12;
/// The GCM tag (`GCMParameterSpec(128, ..)` in Kotlin, Keystore's default).
pub const TAG_LEN: usize = 16;
/// The most bytes a secret may hold: far above a 32-byte key, a 44-character token or an API
/// key, so only something that is not a secret is refused.
pub const MAX_SECRET: usize = 4096;
/// The most bytes an item's file may hold.
pub const MAX_FILE: usize = MAGIC.len() + IV_LEN + MAX_SECRET + TAG_LEN;

/// The prefix of every item's associated data.
const AAD_PREFIX: &str = "earshot-keystore v1 ";

// Fixed words only.
const TOO_LARGE: &str = "the secret is too large to keep";
const BAD_WRAP: &str = "the Android Keystore gave a wrapped secret of the wrong shape";
const NOT_REMOVED: &str = "the secret could not be removed";
/// The word every failed call becomes outside this module's own refusals.
pub(crate) const KEYSTORE_FAILED: &str = "the Android Keystore or the app's files failed";

/// The suffix of the temp file the Kotlin side writes an item's file through (`write`'s
/// `"$name.tmp"`, pinned by earshot-android's `android_pins::keystore`).
pub const TEMP_SUFFIX: &str = ".tmp";

/// Serialises every call on the secrets of this process ([`Secrets::hold`]).
static HELD: Mutex<()> = Mutex::new(());

/// A secret the phone keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// The sync vault key (32 bytes).
    SyncKey,
    /// This device's sync token (the relay's text).
    SyncToken,
    /// The online summary service's API key (T10.10).
    ApiKey,
}

/// Every item.
pub const ITEMS: [Item; 3] = [Item::SyncKey, Item::SyncToken, Item::ApiKey];

impl Item {
    /// Its file below the secrets folder.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::SyncKey => "sync-key",
            Self::SyncToken => "sync-token",
            Self::ApiKey => "api-key",
        }
    }

    /// The associated data its secret is wrapped with.
    #[must_use]
    pub fn aad(self) -> Vec<u8> {
        format!("{AAD_PREFIX}{}", self.file_name()).into_bytes()
    }
}

/// The Kotlin object's raw calls: each is one function of `KeystoreSecrets`
/// ([`crate::bridge`]), with no rule of its own (the Android implementation is
/// `android::JniCalls`). Errors carry fixed words; kinds as [`crate::bridge::EXCEPTION_KINDS`].
pub trait Calls: Send + Sync {
    /// `wrap`: the IV, then the ciphertext and tag.
    fn wrap(&self, aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>>;
    /// `unwrap`: the plaintext (`InvalidData` when it does not open).
    fn unwrap(&self, aad: &[u8], iv: &[u8], sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>>;
    /// `write`: the file `name` replaced by `blob`.
    fn write(&self, name: &str, blob: &[u8]) -> io::Result<()>;
    /// `read`: at most `max` bytes of the file `name`, `None` when there is none.
    fn read(&self, name: &str, max: i32) -> io::Result<Option<Vec<u8>>>;
    /// `delete`: whether a file was deleted.
    fn delete(&self, name: &str) -> io::Result<bool>;
}

/// What reading an item found.
pub enum Read {
    /// No file.
    Absent,
    /// A file that is not of the item's shape or does not open.
    Damaged,
    /// The secret, wiped when dropped.
    Secret(Zeroizing<Vec<u8>>),
}

/// Names the variant only: a secret's bytes never reach a log or an error by formatting.
impl fmt::Debug for Read {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Absent => "Absent",
            Self::Damaged => "Damaged",
            Self::Secret(_) => "Secret(..)",
        })
    }
}

/// The secrets over `C`.
#[derive(Debug)]
pub struct Secrets<C> {
    calls: C,
    /// How many holds were taken on these secrets: the tests' witness that one hold covers a
    /// whole load.
    #[cfg(test)]
    holds: std::sync::atomic::AtomicU64,
}

fn failed(e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), KEYSTORE_FAILED)
}

/// The name of the temp file the Kotlin side writes `item`'s file through.
fn temp_name(item: Item) -> String {
    format!("{}{TEMP_SUFFIX}", item.file_name())
}

/// The secrets of this process held for a run of calls ([`Secrets::hold`]): no other write,
/// removal or read of any item runs until it is dropped, so what is read together is one state
/// and what is written together is seen whole or not at all by this process.
pub struct Held<'a, C> {
    secrets: &'a Secrets<C>,
    _guard: MutexGuard<'static, ()>,
}

impl<C> fmt::Debug for Held<'_, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held").finish_non_exhaustive()
    }
}

impl<C: Calls> Secrets<C> {
    /// The secrets over `calls`.
    #[must_use]
    pub fn new(calls: C) -> Self {
        Self {
            calls,
            #[cfg(test)]
            holds: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// How many holds were taken so far.
    #[cfg(test)]
    pub(crate) fn holds(&self) -> u64 {
        self.holds.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The raw calls (tests).
    #[must_use]
    pub fn calls(&self) -> &C {
        &self.calls
    }

    /// Holds every item of this process until the [`Held`] is dropped (waits while another
    /// holds them).
    #[must_use]
    pub fn hold(&self) -> Held<'_, C> {
        let guard = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.holds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Held {
            secrets: self,
            _guard: guard,
        }
    }

    /// [`Held::put`] on its own.
    ///
    /// # Errors
    /// As [`Held::put`].
    pub fn put(&self, item: Item, secret: &[u8]) -> io::Result<()> {
        self.hold().put(item, secret)
    }

    /// [`Held::get`] on its own.
    ///
    /// # Errors
    /// As [`Held::get`].
    pub fn get(&self, item: Item) -> io::Result<Read> {
        self.hold().get(item)
    }

    /// [`Held::remove`] on its own.
    ///
    /// # Errors
    /// As [`Held::remove`].
    pub fn remove(&self, item: Item) -> io::Result<()> {
        self.hold().remove(item)
    }
}

impl<C: Calls> Held<'_, C> {
    /// Wraps `secret` and replaces `item`'s file with it, after deleting any temp file an
    /// interrupted write left.
    ///
    /// # Errors
    /// `InvalidInput` for a secret over [`MAX_SECRET`]; `InvalidData` for a wrap of the wrong
    /// shape (nothing written); any failed call, with fixed words.
    pub fn put(&self, item: Item, secret: &[u8]) -> io::Result<()> {
        if secret.len() > MAX_SECRET {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, TOO_LARGE));
        }
        let calls = &self.secrets.calls;
        let wrapped = calls.wrap(&item.aad(), secret).map_err(|e| failed(&e))?;
        if wrapped.len() < IV_LEN + TAG_LEN || wrapped.len() > IV_LEN + MAX_SECRET + TAG_LEN {
            return Err(io::Error::new(io::ErrorKind::InvalidData, BAD_WRAP));
        }
        let mut file = Vec::with_capacity(MAGIC.len() + wrapped.len());
        file.extend_from_slice(&MAGIC);
        file.extend_from_slice(&wrapped);
        self.delete(&temp_name(item))?;
        calls.write(item.file_name(), &file).map_err(|e| failed(&e))
    }

    /// Reads and opens `item`'s file.
    ///
    /// # Errors
    /// A failed call (not a missing file and not a secret that does not open), fixed words.
    pub fn get(&self, item: Item) -> io::Result<Read> {
        let file = match self.read(item.file_name()) {
            Ok(Some(file)) => file,
            Ok(None) => return Ok(Read::Absent),
            Err(e) => return Err(e),
        };
        let Some(sealed) = file.strip_prefix(&MAGIC) else {
            return Ok(Read::Damaged);
        };
        if sealed.len() < IV_LEN + TAG_LEN || file.len() > MAX_FILE {
            return Ok(Read::Damaged);
        }
        let (iv, sealed) = sealed.split_at(IV_LEN);
        match self.secrets.calls.unwrap(&item.aad(), iv, sealed) {
            Ok(secret) => Ok(Read::Secret(secret)),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(Read::Damaged),
            Err(e) => Err(failed(&e)),
        }
    }

    /// Deletes `item`'s file and any temp file an interrupted write left; none is not an error.
    ///
    /// # Errors
    /// A file is still there, or a failed call, fixed words.
    pub fn remove(&self, item: Item) -> io::Result<()> {
        let temp = self.delete(&temp_name(item));
        let file = self.delete(item.file_name());
        temp.and(file)
    }

    /// Deletes the file `name`: done when the call says it deleted it or a read after finds
    /// none.
    fn delete(&self, name: &str) -> io::Result<()> {
        if self.secrets.calls.delete(name).map_err(|e| failed(&e))? {
            return Ok(());
        }
        match self.read(name)? {
            None => Ok(()),
            Some(_) => Err(io::Error::other(NOT_REMOVED)),
        }
    }

    /// The bytes of the file `name` (one more than [`MAX_FILE`] at most, so an oversized file
    /// is seen), `None` when there is none or it went away while read.
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let max = i32::try_from(MAX_FILE + 1).unwrap_or(i32::MAX);
        match self.secrets.calls.read(name, max) {
            Ok(file) => Ok(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }
}
