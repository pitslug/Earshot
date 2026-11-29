//! Pairing and the phone's Sync screen (T10.8d, PLAN D26): the phone joins a vault that one of
//! the person's computers set up, with that computer's pairing code; it lists the vault's
//! devices, switches voiceprint and Dictionary sync, and removes itself. Setting up the first
//! device stays on the desktop.
//!
//! The phone's second network user (the model downloader in `android_models.rs` is the first):
//! every request here goes through the runtime's one sync client, whose `earshot-net` allowlist
//! is exactly the relay address the person typed or paired with, `https://` only (`http://`
//! only to a loopback address, which tests use), by the desktop's own address rule
//! (`earshot_runtime::sync::check_address`). `network_scan` pins this file as the only one that
//! names the sync entry points.
//!
//! The commands go through the runtime functions the desktop's Sync page uses
//! (`SyncHost::join_unless_set_up`, the desktop's join with a pairing code behind a set-up check
//! taken under the host's lifecycle lock; `SyncHost::remove_this_device` and `list_devices`;
//! `set_sync_voiceprints`; `set_sync_dictionary`, which runs `vocabulary::syncing_turned_on_tx`),
//! under the desktop's command names and result types, with the phone's words
//! ([`Wording::Phone`]). The vault key and token go only to the vault (Android Keystore on the
//! phone, `earshot-keystore-android`); no answer carries them or the pairing code, which is held
//! in a [`TypedCode`] from the moment the command receives it and wiped whenever it is dropped,
//! whatever happens.
//!
//! Sync does not run yet (T10.8e starts it while the app is open): joining makes the pairing
//! requests and turns sync on, nothing here starts the host's thread, and a removal that fails
//! starts none either (the host restarts only a thread that was running).

use std::sync::Arc;

use earshot_runtime::Services;
use earshot_runtime::sync::{Join, SyncHost, SyncProblem, SyncVault, check_address};
use earshot_views::sync::{
    SyncDeviceView, SyncView, Wording, address_copy_in, command_copy_in, device_view, view_in,
};
use zeroize::Zeroize;

use crate::PhoneError;

/// The error kind of a sync problem (the desktop's `sync_settings::SYNC_ERROR_KIND`).
pub const SYNC_ERROR_KIND: &str = "sync";

/// The error kind of an address the rule refuses (the desktop's `IpcError::invalid`).
pub const INVALID_KIND: &str = "invalid_setting";

/// The error kind of a join on a phone that is paired.
pub const ALREADY_PAIRED_KIND: &str = "already_paired";

/// What a join on a phone that is paired is told (`phone.already_paired` in
/// `fixtures/ui/sync_copy_cases.json`).
pub const ALREADY_PAIRED_COPY: &str =
    "This phone is already paired. Remove it from sync first, then join again.";

/// What a sync command answers on a build without the phone's vault (off Android).
pub const SYNC_NOT_HERE_COPY: &str = "Sync works only on the phone.";

/// A pairing code as typed: wiped whenever it is dropped, on every path (the command's early
/// refusals included). `Debug` shows nothing of it.
pub struct TypedCode(String);

impl TypedCode {
    /// Holds `code`.
    #[must_use]
    pub fn new(code: String) -> Self {
        Self(code)
    }
}

impl Drop for TypedCode {
    fn drop(&mut self) {
        self.0.zeroize();
        #[cfg(test)]
        WIPES.with(|w| w.set(w.get() + 1));
    }
}

impl std::fmt::Debug for TypedCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TypedCode(..)")
    }
}

#[cfg(test)]
thread_local! {
    /// How many codes were wiped on this thread (tests).
    pub static WIPES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The phone's sync host over its vault.
pub struct PhoneSync(Arc<SyncHost>);

impl PhoneSync {
    /// A host over `vault` (Android Keystore on the phone, a fake in tests).
    #[must_use]
    pub fn new(vault: Arc<dyn SyncVault>) -> Self {
        Self(Arc::new(SyncHost::new(vault)))
    }

    /// The host over the phone's Android Keystore vault.
    #[cfg(target_os = "android")]
    #[must_use]
    pub fn on_phone() -> Self {
        Self::new(Arc::new(earshot_keystore_android::android::keystore_vault()))
    }

    /// Whether the host's sync thread runs (tests: nothing here starts it).
    #[must_use]
    pub fn running(&self) -> bool {
        self.0.running()
    }
}

fn sync_error(problem: SyncProblem) -> PhoneError {
    PhoneError::new(
        SYNC_ERROR_KIND,
        command_copy_in(problem, Wording::Phone),
        false,
    )
}

/// The Sync screen's view now.
///
/// # Errors
/// Fixed copy for a store or vault failure.
pub fn view(services: &Services, sync: &PhoneSync) -> Result<SyncView, PhoneError> {
    view_in(services, &sync.0, Wording::Phone).map_err(sync_error)
}

/// The vault's devices, from the relay.
///
/// # Errors
/// Fixed copy of the problem.
pub fn devices(services: &Services, sync: &PhoneSync) -> Result<Vec<SyncDeviceView>, PhoneError> {
    Ok(sync
        .0
        .list_devices(services)
        .map_err(sync_error)?
        .into_iter()
        .map(device_view)
        .collect())
}

/// Joins the vault of the relay at `address` with a pairing code shown on another device. The
/// code is wiped when `code` is dropped, here at the latest.
///
/// # Errors
/// Kind [`INVALID_KIND`] for an address the rule refuses, [`ALREADY_PAIRED_KIND`] on a phone
/// that is paired (nothing is sent either way); fixed copy of the problem.
pub fn join(
    services: &Services,
    sync: &PhoneSync,
    address: &str,
    code: TypedCode,
) -> Result<SyncView, PhoneError> {
    check_address(address)
        .map_err(|r| PhoneError::new(INVALID_KIND, address_copy_in(r, Wording::Phone), false))?;
    let joined = sync.0.join_unless_set_up(services, address, &code.0);
    drop(code);
    match joined.map_err(sync_error)? {
        Join::Joined => view(services, sync),
        Join::AlreadySetUp => Err(PhoneError::new(
            ALREADY_PAIRED_KIND,
            ALREADY_PAIRED_COPY,
            false,
        )),
    }
}

/// Turns voiceprint sync on or off (off by default: biometric).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_voiceprints(
    services: &Services,
    sync: &PhoneSync,
    on: bool,
) -> Result<SyncView, PhoneError> {
    earshot_runtime::sync::set_sync_voiceprints(services, on).map_err(sync_error)?;
    view(services, sync)
}

/// Turns Dictionary sync on or off (on by default; on makes rows for the words here).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn set_dictionary(
    services: &Services,
    sync: &PhoneSync,
    on: bool,
) -> Result<SyncView, PhoneError> {
    earshot_runtime::sync::set_sync_dictionary(services, on).map_err(sync_error)?;
    view(services, sync)
}

/// Removes this phone from sync: the relay first, then the key, the token and the address.
/// Meetings stay. A removal that fails starts no sync thread (none was running).
///
/// # Errors
/// Fixed copy of the problem; nothing is deleted when the relay cannot be told.
pub fn remove(services: &Services, sync: &PhoneSync) -> Result<SyncView, PhoneError> {
    sync.0.remove_this_device(services).map_err(sync_error)?;
    view(services, sync)
}

#[cfg(test)]
#[path = "phone_sync_tests.rs"]
mod tests;
