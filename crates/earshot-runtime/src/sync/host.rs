//! A host's one sync thread ([`SyncHost`]; T11.3a, moved here from the desktop app in T10.8b
//! so the phone runs the same lifecycle).
//!
//! The thread is started at the host's start when sync is on and set up, after setting up or
//! joining, and when turned on; stopped when turned off (on a thread of its own, so the caller
//! does not wait for a request in flight) and before this device is removed. On quit it is not
//! joined: the process exits under it, which is safe because every write of a tick is one
//! store transaction and a tick replayed after a restart changes nothing.
//!
//! Nothing here knows the platform: the vault key and token come through [`SyncVault`]
//! (Credential Manager in the desktop app), and a host that hears the device going to sleep or
//! quitting calls [`SyncHost::say_gone_within`] and [`SyncHost::back`] itself (the desktop's
//! power notifications). Who hears what a tick changed, damaged rows and other devices'
//! presence is set by the host before the first start.
//!
//! A host with no thread running can also ask for one bounded pass ([`SyncHost::pass_within`],
//! T10.8g: the phone, once a meeting's cleanup ends): one tick on a client of its own, stopped
//! at a limit on the awake clock, never a standing thread. The wire is bounded too, not only the
//! wait: every hop of a request, redirects included, is given at most the time left, read again
//! before each hop (T10.9a review), so a request ends by the limit; nothing is sent once the pass
//! is told to stop, and a pulled page that arrives after the stop is not applied. A pass that
//! offloads ([`SyncHost::pass_offloading_within`], T10.8vc: the phone's background run) also runs
//! summary offload's step after its tick, as a thread does, so summary requests move on with no
//! thread running.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::{
    ChangeListener, DamageListener, PresenceListener, RemovalRepaired, Superseder, SyncChanges,
    SyncClient, SyncDevice, SyncProblem, SyncThread, SyncTiming, SyncVault,
};
use crate::Services;
use crate::offload::{Offload, OffloadHost, StepReport};

/// Printed when a start-up step before the sync thread (the ignore copy or the removal repair)
/// panicked; fixed words, and the steps after it still run.
pub const START_STEP_PANICKED: &str = "earshot-sync: a start-up step panicked";

/// Tests: the bit of [`SyncHost::panic_in_start_steps_for_test`] that makes the ignore copy panic.
#[cfg(test)]
pub const START_COPY_PANICS: u8 = 1;

/// Tests: the bit of [`SyncHost::panic_in_start_steps_for_test`] that makes the repair panic.
#[cfg(test)]
pub const START_REPAIR_PANICS: u8 = 2;

/// Runs one start-up step, catching a panic in it (printed as [`START_STEP_PANICKED`]) so the
/// steps after it still run; `None` when it panicked.
fn start_step<T>(step: impl FnOnce() -> T) -> Option<T> {
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(step));
    if ran.is_err() {
        eprintln!("{START_STEP_PANICKED}");
    }
    ran.ok()
}

/// The host's sync thread and the vault it reads.
pub struct SyncHost {
    vault: Arc<dyn SyncVault>,
    thread: Mutex<Option<SyncThread>>,
    /// Held across deciding and replacing the thread, and across the whole of a removal, so a
    /// start cannot slip in between a removal's stop and its deletions (lock order: this, then
    /// the slot, then the store).
    lifecycle: Mutex<()>,
    timing: SyncTiming,
    /// Who does summary offload's work (T11.3db): set once the app's meeting driver and job
    /// runner exist; a thread started without it runs no offload step.
    offload: Mutex<Option<Arc<dyn OffloadHost>>>,
    /// Who hears what a tick changed here (T12.81): the desktop's window, through its
    /// `SyncEvent`. A thread started without it tells no one.
    changes: Mutex<Option<ChangeListener>>,
    /// Who hears what each tick says of damaged rows here (T14.65): the desktop's damage scans.
    /// A thread started without it tells no one.
    damage: Mutex<Option<DamageListener>>,
    /// Who hears the other devices' presence whenever the thread reads it for its own work
    /// (T14.50): the desktop's cache of computer names. A thread started without it tells no
    /// one.
    presence: Mutex<Option<PresenceListener>>,
    /// The threads that were turned off and may still be finishing (handing back summaries
    /// this computer asked for, for up to half an hour): each is told to stop for good the
    /// moment a new thread starts, which then owns that work (T14.45 review). Taken alone,
    /// never with the slot or the store.
    retired: Mutex<Vec<Superseder>>,
    /// The client the pages ask the server through while no sync thread is in place (sync is
    /// off, or it never started), made at the first such ask and kept (T14.50: the open Sync
    /// page asks every few seconds). Dropped whenever the thread is started or this computer is
    /// removed, so it never outlives the address it was made for. Taken alone, after the slot.
    spare: Mutex<Option<Arc<SyncClient>>>,
    /// Moved on, under the `spare` lock, every time the pages' client is dropped (a start, a
    /// removal). An ask notes it before building a client and keeps the client only when it has
    /// not moved, so a client built across a removal is never kept for the address being left.
    spare_generation: std::sync::atomic::AtomicU64,
    /// The bounded pass on its way, if any ([`Self::pass_within`]). Taken alone, never with
    /// the slot or the store.
    pass: Mutex<Option<RunningPass>>,
    /// Tests: what runs inside a pass's tick, with the tick lock held.
    #[cfg(test)]
    pass_in_tick: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Tests: while set, the threads that join a paused or stopped thread wait before joining.
    #[cfg(test)]
    stop_hold: StopHold,
    /// Tests: the next threads cannot be started, as when the system has no thread to give.
    #[cfg(test)]
    refuse_start: std::sync::atomic::AtomicBool,
    /// Tests: start-up steps made to panic ([`START_COPY_PANICS`], [`START_REPAIR_PANICS`]).
    #[cfg(test)]
    start_panics: std::sync::atomic::AtomicU8,
    /// Tests: how many clients were made for the pages' asks.
    #[cfg(test)]
    spares_made: std::sync::atomic::AtomicUsize,
    /// Tests: run once a page's client is built and before it is kept.
    #[cfg(test)]
    spare_built: Mutex<Option<SpareBuiltHook>>,
    /// Tests: run by a removal after its thread has stopped and before it asks the relay.
    #[cfg(test)]
    before_removal: Mutex<Option<SpareBuiltHook>>,
    /// Tests: how long a removal waits for its thread's gone ([`REMOVAL_GONE_WAIT`] unless set).
    #[cfg(test)]
    removal_gone_wait: Mutex<Duration>,
}

/// Tests: what runs between building a page's client and keeping it.
#[cfg(test)]
pub type SpareBuiltHook = Box<dyn FnOnce() + Send>;

impl std::fmt::Debug for SyncHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncHost").finish_non_exhaustive()
    }
}

impl SyncHost {
    /// A host over `vault` (Credential Manager in the app).
    #[must_use]
    pub fn new(vault: Arc<dyn SyncVault>) -> Self {
        Self::with_timing(vault, SyncTiming::default())
    }

    /// A host with other thread timings (tests).
    #[must_use]
    pub fn with_timing(vault: Arc<dyn SyncVault>, timing: SyncTiming) -> Self {
        Self {
            vault,
            thread: Mutex::new(None),
            lifecycle: Mutex::new(()),
            timing,
            offload: Mutex::new(None),
            changes: Mutex::new(None),
            damage: Mutex::new(None),
            presence: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
            spare: Mutex::new(None),
            spare_generation: std::sync::atomic::AtomicU64::new(0),
            pass: Mutex::new(None),
            #[cfg(test)]
            pass_in_tick: Mutex::new(None),
            #[cfg(test)]
            stop_hold: StopHold::default(),
            #[cfg(test)]
            refuse_start: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            start_panics: std::sync::atomic::AtomicU8::new(0),
            #[cfg(test)]
            spares_made: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            spare_built: Mutex::new(None),
            #[cfg(test)]
            before_removal: Mutex::new(None),
            #[cfg(test)]
            removal_gone_wait: Mutex::new(REMOVAL_GONE_WAIT),
        }
    }

    fn spare(&self) -> std::sync::MutexGuard<'_, Option<Arc<SyncClient>>> {
        self.spare.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drops the pages' client and moves the generation on, so an ask building one meanwhile
    /// does not keep it.
    fn drop_spare(&self) {
        let mut spare = self.spare();
        *spare = None;
        self.spare_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a client is kept for the pages (tests).
    #[cfg(test)]
    pub fn keeps_page_client_for_test(&self) -> bool {
        self.spare().is_some()
    }

    /// Sets what runs once a page's client is built and before it is kept (tests).
    #[cfg(test)]
    pub fn on_spare_built_for_test(&self, hook: SpareBuiltHook) {
        *self
            .spare_built
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// How many clients were made for the pages' asks (tests).
    #[cfg(test)]
    pub fn spares_made_for_test(&self) -> usize {
        self.spares_made.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The client a page asks the server through (T14.50): the sync thread's own when a thread
    /// is in place (running, or ended on a problem: its client still answers), else one kept
    /// for the pages. Never a new client for every ask: each has its own HTTP client and
    /// runtime, and the open Sync page asks every few seconds.
    ///
    /// Using the thread's client beside its ticks is safe: an ask reads the vault and makes its
    /// requests, and takes neither the tick lock nor any lock of the thread's
    /// ([`SyncClient::vault_devices`]). The slot is not held while asking.
    fn page_client(&self, services: &Services) -> Result<Arc<SyncClient>, SyncProblem> {
        let generation = self
            .spare_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let running = self.slot().as_ref().map(SyncThread::client);
        if let Some(client) = running {
            return Ok(client);
        }
        if let Some(client) = self.spare().as_ref() {
            return Ok(Arc::clone(client));
        }
        let client = Arc::new(SyncClient::new(services.clone(), self.vault())?);
        #[cfg(test)]
        self.spares_made
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        {
            let hook = self
                .spare_built
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let mut spare = self.spare();
        // Kept only when nothing dropped the pages' client while this one was built: a start
        // or a removal in between may have changed or left the address it was made for. It
        // still answers this one ask.
        if self
            .spare_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            == generation
        {
            if let Some(kept) = spare.as_ref() {
                return Ok(Arc::clone(kept));
            }
            *spare = Some(Arc::clone(&client));
        }
        Ok(client)
    }

    /// The vault's devices, from the server ([`super::vault_devices`]), asked through
    /// [`Self::page_client`].
    ///
    /// # Errors
    /// [`SyncProblem::Vault`] when this computer is not set up; the relay's problems.
    pub fn list_devices(&self, services: &Services) -> Result<Vec<SyncDevice>, SyncProblem> {
        if !self.vault.has()? {
            return Err(SyncProblem::Vault);
        }
        self.page_client(services)?.vault_devices()
    }

    fn retired(&self) -> std::sync::MutexGuard<'_, Vec<Superseder>> {
        self.retired.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What would tell the running thread it has been replaced, when one is in place (tests).
    #[cfg(test)]
    pub fn running_superseder_for_test(&self) -> Option<Superseder> {
        self.slot().as_ref().map(SyncThread::superseder)
    }

    /// Makes every start fail to get a thread, or lets them through again (tests).
    #[cfg(test)]
    pub fn refuse_start_for_test(&self, refuse: bool) {
        self.refuse_start
            .store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes the start-up steps named by `steps` panic (a mask of [`START_COPY_PANICS`] and
    /// [`START_REPAIR_PANICS`]; tests).
    #[cfg(test)]
    pub fn panic_in_start_steps_for_test(&self, steps: u8) {
        self.start_panics
            .store(steps, std::sync::atomic::Ordering::SeqCst);
    }

    /// Panics when a test asked this start-up step to (tests only).
    #[cfg(test)]
    fn panic_if_asked(&self, step: u8) {
        if self.start_panics.load(std::sync::atomic::Ordering::SeqCst) & step != 0 {
            panic!("a start-up step made to panic by a test");
        }
    }

    /// The threads turned off and not yet replaced (tests).
    #[cfg(test)]
    pub fn retired_for_test(&self) -> Vec<Superseder> {
        self.retired().clone()
    }

    /// Sets who hears what each tick says of damaged rows here (T14.65); threads started from
    /// now on tell it after every tick ([`SyncClient::with_damage`]).
    pub fn set_damage_listener(&self, listener: DamageListener) {
        *self.damage.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
    }

    /// Sets who hears what a tick changed here; threads started from now on tell it after every
    /// tick that changed rows ([`SyncClient::with_changes`]).
    pub fn set_change_listener(&self, listener: ChangeListener) {
        *self.changes.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
    }

    /// Sets who hears the other devices' presence whenever a thread reads it for its own work
    /// (T14.50); threads started from now on tell it ([`SyncClient::with_presence`]).
    pub fn set_presence_listener(&self, listener: PresenceListener) {
        *self.presence.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
    }

    /// Sets who does summary offload's work; threads started from now on run its step after
    /// every tick ([`crate::offload::Offload::step`]).
    pub fn set_offload_host(&self, host: Arc<dyn OffloadHost>) {
        *self.offload.lock().unwrap_or_else(PoisonError::into_inner) = Some(host);
    }

    /// The vault.
    #[must_use]
    pub fn vault(&self) -> Arc<dyn SyncVault> {
        Arc::clone(&self.vault)
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<SyncThread>> {
        self.thread.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lifecycle(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// At app start, before the sync thread: when this device has no vault at all, its legacy
    /// ignores go onto the speaker rows now (T12.93, [`crate::ignore_copy`]), since nothing can
    /// arrive from another computer. With a vault (or when the vault cannot be read) the sync
    /// thread runs the copy after its first completed pull instead, whatever the switch.
    /// Returns whether the copy ran here. A store failure only means it is tried again at the
    /// next start.
    pub fn copy_ignores_without_vault(&self, services: &Services) -> bool {
        #[cfg(test)]
        self.panic_if_asked(START_COPY_PANICS);
        if self.vault.has().unwrap_or(true) {
            return false;
        }
        crate::ignore_copy::copy_once(services).is_ok()
    }

    /// At app start, before the sync thread, whether sync is on or off: the one-off removal
    /// repair (docs/sync-spec.md 7A.2, [`super::removal_repair`]). What it changed reaches the
    /// change listener ([`Self::set_change_listener`]) once, as the sync thread tells it; a
    /// panic in it is caught, as the thread catches one. Returns what the repair did, `None`
    /// when it failed (the next start tries again).
    pub fn repair_removals(&self, services: &Services) -> Option<RemovalRepaired> {
        #[cfg(test)]
        self.panic_if_asked(START_REPAIR_PANICS);
        let repaired = super::removal_repair(services).ok()?;
        if let Some(changes) = repaired.changes() {
            let listener = self
                .changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(listener) = listener {
                let told =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&changes)));
                if told.is_err() {
                    eprintln!("{}", super::LISTENER_PANICKED);
                }
            }
        }
        Some(repaired)
    }

    /// Everything the app's `earshot-sync-start` thread does, in this order: the legacy ignore
    /// copy without a vault ([`Self::copy_ignores_without_vault`]), the removal repair whether
    /// sync is on or off ([`Self::repair_removals`]), then the sync thread
    /// ([`Self::start_if_on`]). A panic in the copy or the repair is caught and printed as
    /// [`START_STEP_PANICKED`], so sync still starts at every start; a repair that panicked
    /// counts as failed (`None`) and runs again at the next start. Returns what the repair did.
    pub fn start_up(&self, services: &Services) -> Option<RemovalRepaired> {
        start_step(|| self.copy_ignores_without_vault(services));
        let repaired = start_step(|| self.repair_removals(services)).flatten();
        self.start_if_on(services);
        repaired
    }

    /// Starts the thread when sync is on and this device is set up, replacing a running one
    /// (the old one is told and stopped only once the new one exists, and joined on a thread
    /// of its own; when no thread can be started the old one stays in place). A device that
    /// cannot start (no usable address) stays stopped; the page says why.
    pub fn start_if_on(&self, services: &Services) {
        let _lifecycle = self.lifecycle();
        self.start_locked(services);
    }

    /// A new sync thread, held: it exists and has done nothing yet ([`SyncThread::start_held`]).
    /// `None` when the thread could not be started.
    fn spawn_held(
        &self,
        client: SyncClient,
        offload: Option<Arc<dyn OffloadHost>>,
    ) -> Option<SyncThread> {
        #[cfg(test)]
        if self.refuse_start.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        SyncThread::start_held(client, self.timing, offload).ok()
    }

    /// Remembers a thread that is being stopped and may still be finishing, so the next
    /// thread that really starts can tell it so.
    fn remember_retired(&self, thread: &SyncThread) {
        let mut retired = self.retired();
        retired.retain(|s| !s.is_superseded());
        retired.push(thread.superseder());
    }

    /// `client` telling the host's listeners what its ticks change, what they say of damaged
    /// rows and the presence they read.
    fn listened(&self, client: SyncClient) -> SyncClient {
        let changes = self
            .changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let damage = self
            .damage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let presence = self
            .presence
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let client = match changes {
            Some(l) => client.with_changes(l),
            None => client,
        };
        let client = match damage {
            Some(l) => client.with_damage(l),
            None => client,
        };
        // The names the other computers give themselves, whenever the thread reads presence
        // for its own work (T14.50): a meeting waiting for another computer names it after a
        // restart without anyone opening the Sync page.
        match presence {
            Some(l) => client.with_presence(l),
            None => client,
        }
    }

    fn start_locked(&self, services: &Services) {
        // Whatever follows, the pages' own client is made anew when next needed: the address
        // may be another (this runs after setting up and joining), and a thread about to start
        // brings its own.
        self.drop_spare();
        let on = {
            let db = services.store();
            super::sync_settings(&db).is_ok_and(|s| s.on)
        };
        let ready = on && self.vault.has().unwrap_or(false);
        let offload = self
            .offload
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let client = if ready {
            SyncClient::new(services.clone(), self.vault()).ok()
        } else {
            None
        };
        let Some(client) = client else {
            // Nothing is to run: sync is off, this computer is not set up, or it has no usable
            // address. A thread still running is stopped (it says nothing and hands nothing
            // back, as a replaced thread always did) and remembered until it has ended, so a
            // thread started later tells it before either works the store.
            let old = self.slot().take();
            if let Some(t) = &old {
                self.remember_retired(t);
            }
            retire(old);
            // Nothing is to run: a bounded pass stops too.
            self.stop_pass();
            return;
        };
        let client = self.listened(client);
        let Some(new) = self.spawn_held(client, offload) else {
            // No thread could be started. Nothing was told and nothing was stopped, so
            // whatever runs keeps what it owns: the running thread stays in the slot and goes
            // on ticking and stepping, and a thread that was turned off goes on handing
            // summaries back. The next start tries again.
            return;
        };
        // A gone an earlier thread sent may still land after this thread's first beat: an
        // accepted limit, written at `say_gone`.
        //
        // The new thread exists and has done nothing yet. Only now are the threads it takes
        // over from told: the running one (at once, not when the thread that joins it gets to
        // run) and any that was turned off and is still handing summaries back. Each starts no
        // further tick and runs no further offload step, so none works the store together
        // with the new thread, which owns the hand-backs from its first offload step (it hands
        // back what is still owed, as after a restart).
        let old = self.slot().take();
        if let Some(t) = &old {
            t.superseder().supersede();
        }
        for earlier in self.retired().drain(..) {
            earlier.supersede();
        }
        // A bounded pass gives way to the thread too: told to stop, it ends at its next page,
        // and the new thread's first tick waits for its tick to end (ticks on one store are
        // exclusive).
        self.stop_pass();
        new.begin();
        retire(old);
        *self.slot() = Some(new);
    }

    /// Stops the thread without waiting for it: told to stop here, on the calling thread, so it
    /// starts no further tick from now on (T10.8e review), and joined on a thread of its own.
    pub fn stop_soon(&self) {
        let _lifecycle = self.lifecycle();
        self.stop_pass();
        let old = self.slot().take();
        if let Some(t) = &old {
            t.request_stop(true);
            // It may go on handing summaries back for a while: remembered, so a thread started
            // meanwhile can take that over.
            self.remember_retired(t);
        }
        retire_saying_gone_held(old, self.stop_hold());
    }

    /// Stops syncing for a while (the phone's screen left, T10.8e review): the thread is stopped
    /// on a thread of its own the way a replaced thread is. Unlike [`Self::stop_soon`] (sync
    /// turned off) it says nothing to the other devices (the host says gone itself first, through
    /// [`Self::say_gone_within`]) and hands nothing back, so a summary this device asked another
    /// for stays asked while it is away. The next [`Self::start_if_on`] starts a new thread.
    ///
    /// It is told to stop here, on the calling thread, before this returns: from then on its
    /// client starts no tick and ends a push at its next page, though it is joined later on a
    /// thread of its own (on the phone, nothing made after a hide goes out). It is remembered as
    /// a thread turned off is, so a thread started later supersedes it and a paused thread
    /// finishing a tick never steps after the new one.
    pub fn pause(&self) {
        let _lifecycle = self.lifecycle();
        let old = self.slot().take();
        if let Some(t) = &old {
            t.request_stop(false);
            self.remember_retired(t);
        }
        retire_held(old, self.stop_hold());
    }

    /// The hold the stop threads of a pause or a stop wait on (tests only; nothing in shipped code).
    #[cfg(test)]
    fn stop_hold(&self) -> StopHold {
        Arc::clone(&self.stop_hold)
    }

    /// The hold the stop threads of a pause or a stop wait on: none outside tests.
    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn stop_hold(&self) -> StopHold {
        StopHold
    }

    /// The running thread's client (tests: its audit log shows every request it made).
    #[cfg(test)]
    pub fn thread_client_for_test(&self) -> Option<Arc<SyncClient>> {
        self.slot().as_ref().map(SyncThread::client)
    }

    /// Tests: holds the threads that join a stopped thread ([`Self::pause`], [`Self::stop_soon`])
    /// until [`Self::release_stop_for_test`], so a test sees what holds before they run.
    #[cfg(test)]
    pub fn hold_stops_for_test(&self) {
        *self
            .stop_hold
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
    }

    /// Tests: lets the held stop threads go.
    #[cfg(test)]
    pub fn release_stop_for_test(&self) {
        *self
            .stop_hold
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = false;
        self.stop_hold.1.notify_all();
    }

    /// Stops the thread and waits for it (a request in flight ends at its timeout). The slot
    /// is not held while waiting, so the page's reads go on.
    fn stop_and_wait_locked(&self) {
        let old = self.slot().take();
        if let Some(t) = old {
            t.stop();
        }
    }

    /// Stops the thread and waits for it, joining under the lifecycle lock: for tests only (a
    /// removal waits under its own lock, [`Self::remove_this_device`]). Public because the
    /// desktop's tests use it; no shipped source calls it
    /// (`sync_host_stop_thread_and_wait_is_called_by_no_shipped_code`).
    pub fn stop_thread_and_wait(&self) {
        let _lifecycle = self.lifecycle();
        self.stop_and_wait_locked();
    }

    /// Removes this device from sync ([`super::remove_this_device`]): the thread says gone (at
    /// most [`REMOVAL_GONE_WAIT`]) and is stopped and waited for first, under the lifecycle lock,
    /// so no start slips in between the stop and the deletions. When the removal fails the
    /// device is still set up, and it carries on syncing only if it was syncing: the thread
    /// starts again only when one was in place before the stop (T10.8d review: a host that never
    /// started one, the phone before T10.8e, starts none).
    ///
    /// # Errors
    /// The removal's problem; nothing is deleted when the server cannot be told.
    pub fn remove_this_device(&self, services: &Services) -> Result<(), SyncProblem> {
        self.remove_locked(services, true)
    }

    /// [`Self::remove_this_device`] that never starts a thread again when the removal fails: the
    /// host's own start path owns every start (T10.8 lane review). The phone's screen lifecycle
    /// starts sync again itself when its screen is in front, so a removal that fails while the
    /// screen has left never leaves a thread running, and no start happens outside the
    /// lifecycle's thread, where a hide's gone and pause run one after the other.
    ///
    /// # Errors
    /// As [`Self::remove_this_device`].
    pub fn remove_this_device_no_restart(&self, services: &Services) -> Result<(), SyncProblem> {
        self.remove_locked(services, false)
    }

    /// Tests: runs `hook` in the next removal after its thread has stopped (and said gone) and
    /// before it asks the relay.
    #[cfg(test)]
    pub fn before_removal_request_for_test(&self, hook: SpareBuiltHook) {
        *self
            .before_removal
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// How long a removal waits for its thread's gone: [`REMOVAL_GONE_WAIT`] (tests may set it).
    fn removal_gone_wait(&self) -> Duration {
        #[cfg(test)]
        return *self
            .removal_gone_wait
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(not(test))]
        REMOVAL_GONE_WAIT
    }

    /// Tests: a removal waits at most `wait` for its thread's gone.
    #[cfg(test)]
    pub fn set_removal_gone_wait_for_test(&self, wait: Duration) {
        *self
            .removal_gone_wait
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = wait;
    }

    /// A removal, starting the thread again after a failure when `restart` and one ran before.
    fn remove_locked(&self, services: &Services, restart: bool) -> Result<(), SyncProblem> {
        // No start may slip in between the stop and the deletions.
        let _lifecycle = self.lifecycle();
        let was_syncing = self.slot().is_some();
        // The thread stops syncing now, so it says gone first (T10.8 lane review), waited for at
        // most `REMOVAL_GONE_WAIT`: a removal that then fails would otherwise leave the other
        // devices showing this one online with nothing running, and one that succeeds is gone
        // from their lists anyway. A thread started again after a failure says online itself.
        if let Some(rx) = self.say_gone() {
            let _ = rx.recv_timeout(self.removal_gone_wait());
        }
        self.stop_and_wait_locked();
        // A bounded pass too: stopped and waited for, so none of its writes follows the
        // deletions.
        let pass = self.pass().take();
        if let Some(pass) = pass {
            pass.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = pass.join.join();
        }
        // The pages' own client was made for the address this computer is leaving.
        self.drop_spare();
        #[cfg(test)]
        if let Some(hook) = self
            .before_removal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            hook();
        }
        let removed = super::remove_this_device(services, self.vault());
        if removed.is_err() {
            // Still set up: carry on syncing, if it was and this host restarts here.
            if was_syncing && restart {
                self.start_locked(services);
            }
        } else {
            // Again once the address is gone: an ask that began building during the removal
            // keeps nothing either.
            self.drop_spare();
        }
        removed
    }

    /// Joins the vault of the relay at `address` with a pairing code ([`super::join_with_code`])
    /// unless this device is set up already, deciding and joining under the lifecycle lock, so
    /// two joins at once never both pass the check (T10.8d review). Starts nothing: the host
    /// starts its thread when it chooses ([`Self::start_if_on`]). The phone and the desktop's
    /// Sync page (T10.8l) both join through it.
    ///
    /// The lifecycle lock is held across the join's relay requests (up to 60 s each, the
    /// client's request timeout, per redirect hop), so a page command that takes it (start,
    /// stop, remove, another join or set up) may wait that long; quitting and sleep never take
    /// it (they use slot-only calls: [`Self::say_gone`], [`Self::back`]).
    ///
    /// # Errors
    /// [`super::join_with_code`]'s problems; [`SyncProblem::Store`] when the vault cannot be
    /// read.
    pub fn join_unless_set_up(
        &self,
        services: &Services,
        address: &str,
        code: &str,
    ) -> Result<Join, SyncProblem> {
        let _lifecycle = self.lifecycle();
        if self.vault.has()? {
            return Ok(Join::AlreadySetUp);
        }
        super::join_with_code(services, &*self.vault, address, code)?;
        // A page client made before the join was made for no address.
        self.drop_spare();
        Ok(Join::Joined)
    }

    fn pass(&self) -> std::sync::MutexGuard<'_, Option<RunningPass>> {
        self.pass.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells a bounded pass on its way to stop (it ends at its next page), without waiting.
    fn stop_pass(&self) {
        if let Some(pass) = self.pass().as_ref() {
            pass.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Whether a bounded pass is still on its way (its tick has not ended).
    #[must_use]
    pub fn passing(&self) -> bool {
        self.pass()
            .as_ref()
            .is_some_and(|p| !p.ended.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Sets what runs inside the next passes' ticks, with the tick lock held (tests).
    #[cfg(test)]
    pub fn in_pass_tick_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .pass_in_tick
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// One bounded pass (T10.8g): when sync is on, this device is set up and no thread runs,
    /// one tick (push, then pull) on a client of its own, on a thread of its own, waited for at
    /// most `limit` of time awake on `clock`. Past the limit the pass is told to stop and this
    /// returns at once: its tick ends at its next page (a request already sent ends by itself
    /// or at its timeout), every page it applied stays applied, and what it did not send stays
    /// queued for the next tick. Each request is given at most the time left, nothing is sent
    /// after the stop and a page pulled after it is not applied (module docs: the bound on the
    /// wire). A tick cut short records no success. What the tick changed reaches the change
    /// listener, as a thread's tick does. A thread running is asked for a tick now instead
    /// ([`Self::nudge`]): it does the work, and no second client ticks beside it. A thread
    /// started meanwhile ([`Self::start_if_on`]) or sync turned off ([`Self::stop_soon`]) tells
    /// the pass to stop, and a removal waits for it as well. A pause leaves it running (it says
    /// no presence and hands nothing back). Ticks on one store never run at once, whoever runs
    /// them ([`SyncClient::tick_reporting`]). The pass runs no offload step (the pass after a
    /// meeting: its cleanup has just asked); [`Self::pass_offloading_within`] does.
    ///
    /// Decided under the lifecycle lock, so no join, removal or start slips in between the
    /// decision and the pass's registration; never held while the pass runs.
    pub fn pass_within(
        &self,
        services: &Services,
        limit: Duration,
        clock: &earshot_proc::AwakeClock,
    ) -> PassOutcome {
        self.pass_with(services, limit, clock, false)
    }

    /// [`Self::pass_within`] that also runs summary offload's step (T10.8vc: the phone's
    /// background run), with the offload host set by [`Self::set_offload_host`] (none set: no
    /// step) and an offload state of its own, as each sync thread has (so the next pass hands
    /// again a hand-back whose continuation ended without settling). In the pass's own thread,
    /// in this order: the tick (push, then pull, so the step reads the claims, answers and
    /// hand-backs just pulled); the step, as a sync thread runs it after its tick (under the
    /// store's step lock, so it never steps beside a thread or another pass, and only while the
    /// pass has not been told to stop: the limit, a thread started or sync turned off skips it),
    /// not after a tick that ended on a problem that stops sync (the next sync thread hands back
    /// what this device asked, as it does for any such problem); then, when the step wrote
    /// anything (a withdrawal, a decline, a run handed back), one more tick, so what it wrote goes
    /// out in this pass rather than the next. Every request of the step and the second tick is
    /// given at most the time the pass has left, as the first tick's are. The pass stays on its
    /// way ([`Self::passing`]) until all three have ended, so a pass asked for meanwhile (a
    /// continuation's push before an online summary) answers [`PassOutcome::AlreadyPassing`] and
    /// waits for this one. Work the step hands to the offload host runs on the host's own
    /// threads, under the host's own bounds and stop, not this pass's limit.
    pub fn pass_offloading_within(
        &self,
        services: &Services,
        limit: Duration,
        clock: &earshot_proc::AwakeClock,
    ) -> PassOutcome {
        self.pass_with(services, limit, clock, true)
    }

    fn pass_with(
        &self,
        services: &Services,
        limit: Duration,
        clock: &earshot_proc::AwakeClock,
        offloading: bool,
    ) -> PassOutcome {
        let begun = clock.now();
        let (stop, done) = {
            let _lifecycle = self.lifecycle();
            if self.running() {
                self.nudge();
                return PassOutcome::ThreadRunning;
            }
            if self.passing() {
                return PassOutcome::AlreadyPassing;
            }
            let on = {
                let db = services.store();
                super::sync_settings(&db).is_ok_and(|s| s.on)
            };
            if !on || !self.vault.has().unwrap_or(false) {
                return PassOutcome::Off;
            }
            let Ok(client) = SyncClient::new(services.clone(), self.vault()) else {
                return PassOutcome::NotStarted;
            };
            let left_clock = clock.clone();
            let left: super::client::TimeLeft =
                Arc::new(move || limit.saturating_sub(left_clock.since(begun)));
            let client = self.listened(client).with_request_limit(left);
            #[cfg(test)]
            let client = {
                let hook = self
                    .pass_in_tick
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                match hook {
                    Some(hook) => client.with_in_tick(hook),
                    None => client,
                }
            };
            let stop = client.stop_flag();
            let stopped = Arc::clone(&stop);
            // Read now, under the lifecycle lock: a host set later serves the next pass. Each pass
            // steps with an offload state of its own, as each sync thread does: a hand-back whose
            // continuation started and ended without settling is handed again by the next pass
            // rather than never, which a state kept for the process would do.
            let offload = if offloading {
                self.offload
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
                    .map(|host| (Arc::new(Offload::new()), host))
            } else {
                None
            };
            let step_services = services.clone();
            let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ended_here = Arc::clone(&ended);
            let (tx, done) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("earshot-sync-pass".into())
                .spawn(move || {
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let (report, outcome) = client.tick_reporting();
                        let mut step = StepReport::default();
                        if let Some(pair) = &offload
                            && !matches!(&outcome, Err(p) if p.stops())
                        {
                            let steps = super::engine::step_lock(client.device());
                            super::thread::step_after_tick(
                                &client,
                                &step_services,
                                pair,
                                Some(&report),
                                outcome.is_ok(),
                                &steps,
                                &|| !stopped.load(std::sync::atomic::Ordering::SeqCst),
                                &mut step,
                            );
                        }
                        // What the tick changed here, and what the step wrote as an asker,
                        // reach the host's listener together, as after a thread's tick (a
                        // pulled meeting deletion sweeps the phone's shared notes).
                        let stepped = offload.is_some().then_some(&step);
                        if let Some(changes) = SyncChanges::after(Some(&report), stepped) {
                            client.tell_changes(&changes);
                        }
                        if outcome.is_err() || !step_wrote(&step) {
                            return outcome;
                        }
                        // What the step wrote goes out in this pass.
                        let (again, outcome) = client.tick_reporting();
                        if let Some(changes) = SyncChanges::after(Some(&again), None) {
                            client.tell_changes(&changes);
                        }
                        outcome
                    }));
                    ended_here.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tx.send(ran.unwrap_or(Err(SyncProblem::Internal)));
                });
            let Ok(join) = spawned else {
                return PassOutcome::NotStarted;
            };
            *self.pass() = Some(RunningPass {
                stop: Arc::clone(&stop),
                ended,
                join,
            });
            (stop, done)
        };
        loop {
            let left = limit.saturating_sub(clock.since(begun));
            if left.is_zero() {
                // A tick that ended as the limit came counts as ended.
                if let Ok(outcome) = done.try_recv() {
                    return finished(&stop, outcome);
                }
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
                return PassOutcome::LimitReached;
            }
            match done.recv_timeout(left.min(PASS_LOOK)) {
                Ok(outcome) => return finished(&stop, outcome),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return PassOutcome::Done(Err(SyncProblem::Internal));
                }
            }
        }
    }

    /// Sets this device up as the vault's first device with the relay's setup secret
    /// ([`super::set_up_first_device`]) unless it is set up already, deciding and setting up
    /// under the lifecycle lock, so a set up racing a join (or another set up) never both keep
    /// a vault, and a device that is set up never has its vault replaced (T10.8l review).
    /// Starts nothing: the host starts its thread when it chooses ([`Self::start_if_on`]).
    ///
    /// The lifecycle lock is held across the relay requests (up to 60 s each, per redirect
    /// hop), as in [`Self::join_unless_set_up`]; quitting and sleep never take it.
    ///
    /// # Errors
    /// [`super::set_up_first_device`]'s problems; [`SyncProblem::Store`] when the vault cannot
    /// be read.
    pub fn set_up_unless_set_up(
        &self,
        services: &Services,
        address: &str,
        setup_secret: &str,
    ) -> Result<Join, SyncProblem> {
        let _lifecycle = self.lifecycle();
        if self.vault.has()? {
            return Ok(Join::AlreadySetUp);
        }
        super::set_up_first_device(services, &*self.vault, address, setup_secret)?;
        // A page client made before the set up was made for no address.
        self.drop_spare();
        Ok(Join::Joined)
    }

    /// Starts the thread if it should run and does not (it ended on a problem, or never
    /// started), else asks it for a tick now.
    pub fn sync_now(&self, services: &Services) {
        if self.running() {
            self.nudge();
        } else {
            self.start_if_on(services);
        }
    }

    /// Asks the running thread for one tick now, even while it backs off after failures (T14.66:
    /// a Stop's withdrawal). With no thread running it does nothing: the withdrawal waits in the
    /// outbox.
    pub fn tick_now(&self) {
        if let Some(t) = self.slot().as_ref() {
            t.tick_now();
        }
    }

    /// Asks the running thread for a tick now.
    pub fn nudge(&self) {
        if let Some(t) = self.slot().as_ref() {
            t.nudge();
        }
    }

    /// Whether a thread is running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.slot().as_ref().is_some_and(|t| !t.ended())
    }

    /// This computer is going away (the app quits, Windows sleeps; T11.3ca): the running
    /// thread says gone from a thread of its own and stops its beats. Waits at most `wait` for
    /// the send (the slot is not held while waiting); never longer, whatever the network does.
    pub fn say_gone_within(&self, wait: Duration) {
        if let Some(rx) = self.say_gone() {
            let _ = rx.recv_timeout(wait);
        }
    }

    /// [`Self::say_gone_within`] without the wait: the receiver hears once the send has
    /// finished; `None` when nothing is sent (no thread, or never seen online).
    ///
    /// A known limit (T10.8 fourth review): a gone sent by an earlier thread, even one whose wait
    /// timed out, can reach the relay after a new thread's first beat, and the relay orders
    /// presence by arrival only, so the other devices then show this one offline until its next
    /// beat ([`super::PRESENCE_EVERY`], 60 s). A per-device presence sequence on the relay would
    /// close it; it is not done.
    #[must_use]
    pub fn say_gone(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        self.slot().as_ref().and_then(SyncThread::say_gone)
    }

    /// This computer is back from sleep: the running thread says online and ticks now.
    pub fn back(&self) {
        if let Some(t) = self.slot().as_ref() {
            t.back();
        }
    }
}

/// What [`SyncHost::join_unless_set_up`] or [`SyncHost::set_up_unless_set_up`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// This device joined the vault (or set it up as its first device).
    Joined,
    /// This device was set up already: nothing was sent.
    AlreadySetUp,
}

/// How long a removal waits for its thread's gone presence before it stops the thread, at most
/// (a judgement: the desktop's sleep wait and the phone's hide wait are the same 1.5 s).
pub const REMOVAL_GONE_WAIT: Duration = Duration::from_millis(1500);

/// How often a bounded pass's wait looks at its clock, at most.
const PASS_LOOK: Duration = Duration::from_millis(20);

/// A bounded pass on its way: what tells it to stop, whether its tick has ended, and its thread.
struct RunningPass {
    stop: Arc<std::sync::atomic::AtomicBool>,
    ended: Arc<std::sync::atomic::AtomicBool>,
    join: std::thread::JoinHandle<()>,
}

/// Whether an offload step wrote anything a second tick of its pass should send: a request
/// claimed, declined or withdrawn, a meeting handed back to be written here, or a meeting whose
/// waiting changed here as its asker.
fn step_wrote(step: &StepReport) -> bool {
    step.claimed + step.declined + step.withdrawn + step.written_here > 0
        || !step.meetings.is_empty()
}

/// What a pass's ended tick means: a pass told to stop by anyone else was taken over.
fn finished(stop: &std::sync::atomic::AtomicBool, outcome: Result<(), SyncProblem>) -> PassOutcome {
    if stop.load(std::sync::atomic::Ordering::SeqCst) {
        PassOutcome::TakenOver
    } else {
        PassOutcome::Done(outcome)
    }
}

/// What [`SyncHost::pass_within`] did (T10.8g).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassOutcome {
    /// Sync is off, or this device is not set up: nothing was sent.
    Off,
    /// A sync thread runs: it was asked for a tick now.
    ThreadRunning,
    /// A pass is still on its way: no second one started.
    AlreadyPassing,
    /// The pass's tick ended within the limit: its outcome.
    Done(Result<(), SyncProblem>),
    /// The limit came first: the pass was told to stop at its next page.
    LimitReached,
    /// A thread started, sync was turned off or this device was removed while the pass ran: it
    /// was told to stop.
    TakenOver,
    /// Its client or its thread could not be made: nothing was sent.
    NotStarted,
}

/// What a stop thread waits on while a test holds it ([`SyncHost::hold_stops_for_test`]);
/// nothing outside tests.
#[cfg(test)]
type StopHold = Arc<(Mutex<bool>, std::sync::Condvar)>;
#[cfg(not(test))]
#[derive(Default, Clone, Copy)]
struct StopHold;

/// Waits while a test holds the stop threads.
fn wait_while_held(hold: &StopHold) {
    #[cfg(test)]
    {
        let (lock, cv) = &**hold;
        let mut held = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while *held {
            held = cv.wait(held).unwrap_or_else(PoisonError::into_inner);
        }
    }
    #[cfg(not(test))]
    let _ = hold;
}

/// Stops a thread for good on a thread of its own, telling the other devices it is gone (it was told
/// to stop already), waiting first while a test holds it.
fn retire_saying_gone_held(old: Option<SyncThread>, hold: StopHold) {
    if let Some(t) = old {
        let _ = std::thread::Builder::new()
            .name("earshot-sync-stop".into())
            .spawn(move || {
                wait_while_held(&hold);
                t.stop_saying_gone();
            });
    }
}

/// [`retire`] for a thread already told to stop, waiting first while a test holds it.
fn retire_held(old: Option<SyncThread>, hold: StopHold) {
    if let Some(t) = old {
        let _ = std::thread::Builder::new()
            .name("earshot-sync-stop".into())
            .spawn(move || {
                wait_while_held(&hold);
                t.stop();
            });
    }
}

/// Stops a replaced thread on a thread of its own, so no caller waits for its request.
fn retire(old: Option<SyncThread>) {
    if let Some(t) = old {
        let _ = std::thread::Builder::new()
            .name("earshot-sync-stop".into())
            .spawn(move || t.stop());
    }
}

#[cfg(test)]
#[path = "../sync_host_tests.rs"]
mod tests;
