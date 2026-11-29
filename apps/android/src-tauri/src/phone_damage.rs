//! Damaged items on the phone (T10.8e2b, docs/sync-spec.md 17): the desktop's banner, Details
//! and Repair from sync, over the shared scans (`earshot_views::damage`).
//!
//! The phone's one [`Scans`] lives beside its store ([`PhoneDamage`], held by the store slot) and
//! is made from the opened store the first time anything needs it. Every view reports what it
//! read past through [`PhoneScans`]; a sync tick's damage reaches it through the listener the
//! app sets on the host before the first start (`lib.rs`, `damage_listener`). What the banner and
//! Repair show reaches this app's own web view as [`PhoneDamageEvent`] (the desktop's
//! `DamageEvent`), counts and flags only. Copy is the phone's wording from the `phone` part of
//! `fixtures/ui/damaged_copy_cases.json`.

use std::sync::{Arc, OnceLock};

use earshot_runtime::Services;
use earshot_views::damage::{
    self as shared, DamageError, DamageSink, DamageState, DamagedView, RepairView, Scope,
};
use earshot_views::{DamageReport, DamageScope};
use serde::Serialize;

use crate::phone_sync::PhoneSync;
use crate::{CHANGE_FAILED_COPY, PhoneError, READ_FAILED_COPY};

/// The event the screen hears what the banner and Repair show by (the desktop's `damage-event`).
pub const DAMAGE_EVENT: &str = "damage-event";

/// Repair pressed while one runs (`busy`, the desktop's words: they name no device).
pub const BUSY_COPY: &str = "Repair is already running.";

/// Repair pressed while this phone does not sync (`phone.no_repair_sync_off`).
pub const SYNC_OFF_COPY: &str = "Join sync with a pairing code to repair them from your computers. This phone can't repair them on its own yet.";

/// What the banner and Repair show, after every scan and Repair step: the desktop's
/// `DamageEvent` (its fields and their meaning, pinned against the shared bindings by key name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PhoneDamageEvent {
    /// The banner shows.
    pub shown: bool,
    /// Where a Repair is.
    pub repair: RepairView,
}

impl From<DamageState> for PhoneDamageEvent {
    fn from(s: DamageState) -> Self {
        Self {
            shown: s.shown,
            repair: s.repair,
        }
    }
}

/// The phone's scans: the shared gate telling [`PhoneDamageEvent`].
pub type Scans = shared::Scans<PhoneDamageEvent>;

/// The phone's damage scans, made from the opened store when first needed, and who hears their
/// events (this app's web view, set once at start; nothing before that).
#[derive(Default)]
pub struct PhoneDamage {
    scans: OnceLock<Arc<Scans>>,
    sink: Arc<OnceLock<DamageSink<PhoneDamageEvent>>>,
}

impl PhoneDamage {
    /// Who hears every scan's event from now on (once; a later call changes nothing).
    pub fn hear(&self, sink: DamageSink<PhoneDamageEvent>) {
        let _ = self.sink.set(sink);
    }

    /// The scans over `services`, made the first time (a thread per scan job).
    pub fn scans(&self, services: &Services) -> Arc<Scans> {
        Arc::clone(self.scans.get_or_init(|| {
            let sink = Arc::clone(&self.sink);
            Scans::for_app(
                services.clone(),
                Arc::new(move |e: PhoneDamageEvent| {
                    if let Some(hear) = sink.get() {
                        hear(e);
                    }
                }),
            )
        }))
    }

    /// The scans, once made (tests).
    #[cfg(test)]
    pub(crate) fn made(&self) -> Option<Arc<Scans>> {
        self.scans.get().cloned()
    }

    /// Where a view over `services` reports the damaged rows it read past.
    #[must_use]
    pub fn reports<'a>(&'a self, services: &'a Services) -> PhoneScans<'a> {
        PhoneScans {
            damage: self,
            services,
        }
    }
}

/// A view's reports, asking the phone's scans for a scan when they meet more than its figure.
pub struct PhoneScans<'a> {
    damage: &'a PhoneDamage,
    services: &'a Services,
}

impl DamageReport for PhoneScans<'_> {
    fn report(&self, scope: DamageScope, count: usize) {
        if count == 0 {
            return;
        }
        let scope = match scope {
            DamageScope::Total => Scope::Total,
            DamageScope::MeetingsAndFolders => Scope::MeetingsAndFolders,
            DamageScope::People => Scope::People,
            DamageScope::Meeting(id) => Scope::Meeting(id),
        };
        self.damage
            .scans(self.services)
            .request(scope, u64::try_from(count).unwrap_or(u64::MAX));
    }
}

/// The phone's error and copy for a damage command's failure (`fallback`: the store's).
fn phone_error(e: DamageError, fallback: &'static str) -> PhoneError {
    match e {
        DamageError::Internal => PhoneError::new("internal", fallback, false),
        DamageError::Busy => PhoneError::new("busy", BUSY_COPY, true),
        DamageError::SyncOff => PhoneError::new("invalid", SYNC_OFF_COPY, false),
        DamageError::Sync(p) => crate::phone_sync::sync_error(p),
    }
}

/// Details: a scan (waiting for one running), counts by kind, the switches and where a Repair
/// is (the desktop's `damaged_items`).
///
/// # Errors
/// Fixed copy of a store or vault failure.
pub fn details(
    damage: &PhoneDamage,
    services: &Services,
    sync: &PhoneSync,
) -> Result<DamagedView, PhoneError> {
    sync.damage_details(&damage.scans(services))
        .map_err(|e| phone_error(e, READ_FAILED_COPY))
}

/// Repair from sync: reads everything from the relay again; removes nothing (the desktop's
/// `repair_from_sync`): only a running sync thread is asked for a tick (the screen lifecycle
/// alone starts one).
///
/// # Errors
/// [`SYNC_OFF_COPY`] while this phone does not sync; [`BUSY_COPY`] while a Repair runs.
pub fn repair(
    damage: &PhoneDamage,
    services: &Services,
    sync: &PhoneSync,
) -> Result<(), PhoneError> {
    sync.start_repair(&damage.scans(services))
        .map_err(|e| phone_error(e, CHANGE_FAILED_COPY))
}

/// Whether the banner shows (the stored record; no scan) (the desktop's `damage_banner`).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn banner(damage: &PhoneDamage, services: &Services) -> Result<bool, PhoneError> {
    shared::banner(&damage.scans(services)).map_err(|e| phone_error(e, READ_FAILED_COPY))
}

/// Dismisses the banner until a scan finds more (the desktop's `dismiss_damage_banner`).
///
/// # Errors
/// Fixed copy of a store failure.
pub fn dismiss(damage: &PhoneDamage, services: &Services) -> Result<(), PhoneError> {
    shared::dismiss(&damage.scans(services))
        .map(|_| ())
        .map_err(|e| phone_error(e, CHANGE_FAILED_COPY))
}
