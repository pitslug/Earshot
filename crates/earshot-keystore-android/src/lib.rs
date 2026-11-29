//! The phone's secrets in Android Keystore (T10.8c, PLAN D26): the sync vault key, this
//! device's token and (for T10.10) the online summary service's API key.
//!
//! An AES-256 key generated inside Android Keystore (`AndroidKeyStore` provider, alias
//! [`bridge::ALIAS`], never exportable, created on first use) wraps each secret with AES-GCM;
//! the wrapped secret is written to the app's private files ([`bridge::DIR`] below `filesDir`),
//! one file per [`Item`]. Android backs up none of the app's data (T10.8j: backup off, and
//! `res/xml/earshot_no_backup_rules.xml` for Android 8 to 11 and
//! `res/xml/earshot_no_backup_extraction.xml` for 12 and later exclude every domain; pinned by
//! earshot-android's `android_pins`), and a restored file would not open anyway: the Keystore key never leaves the phone it was made on.
//!
//! The Kotlin object `KeystoreSecrets` (`gen/android/app/src/main/java/io/github/pitslug/
//! earshot/KeystoreSecrets.kt`) is glue: one Keystore, cipher or file call per function. Every
//! rule (the file's shape, which item a file is, what a damaged or missing file means, never a
//! key without its token) is in [`Secrets`] and [`KeystoreVault`], plain Rust tested on the host
//! over a fake [`Calls`]. On Android, `android::keystore_vault` and `android::keystore_api_keys`
//! give them over JNI ([`bridge`]); Rust needs the application context first, from
//! `KeystoreSecrets.nativeInit`, which `MainActivity.onCreate` calls through
//! `KeystoreSecrets.start`.
//!
//! Every call is a blocking Keystore (binder) or file call: never on Android's main thread.
//! Errors carry fixed words only; no secret is logged, returned over IPC or put in an error.
//! Nothing calls these yet from the phone's commands (T10.8d wires pairing, T10.10 the key).

#![deny(unsafe_code)]

pub mod bridge;
mod secrets;
mod vault;

// All `unsafe` of the crate: the exported JNI symbol of the native init.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod android;

pub use secrets::{
    Calls, Held, ITEMS, IV_LEN, Item, MAGIC, MAX_FILE, MAX_SECRET, Read, Secrets, TAG_LEN,
    TEMP_SUFFIX,
};
pub use vault::{ApiKeyVault, KeystoreApiKeys, KeystoreVault, MAX_API_KEY_BYTES, MAX_TOKEN_BYTES};

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
