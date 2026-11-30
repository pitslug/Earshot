//! One sync tick (docs/sync-spec.md section 6.2): push the outbox, try held rows again, pull
//! after the cursor and apply.
//!
//! The store lock is taken only for a read, a [`Store::apply_remote`] transaction or a record
//! write, and never across a request. A pulled meeting deletion runs this device's own
//! deletion first ([`Services::delete_meeting`]), so its audio goes before its rows as a local
//! deletion's does.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use earshot_core::identity::{DeviceId, EntityId, HlcTimestamp};
use earshot_net::{AuditLog, Url};
use earshot_store::{
    ApplyRules, HoldReason, Incoming, MAX_CLOCK_AHEAD_MS, StoreError, SyncKinds, SyncedRow,
};
use earshot_sync::wire::{B64, OwnRanges, PullResponse, PulledRow, PushRequest, WireRow};
use earshot_sync::{
    ENVELOPE_FORMAT, Keys, Opened, ROW_KEY_LEN, RowKey, SealError, SealedRow, open_row, seal_row,
};

use super::client::Relay;
use super::{
    SyncProblem, SyncVault, VaultSeen, advance_cursor, check_address, cursor_of, cursor_unchanged,
    observe_vault, set_sync_status_in, sync_settings, sync_settings_of, sync_status_of,
};
use crate::services::Services;

/// Outbox rows read per push request.
pub(super) const PUSH_PAGE: usize = 200;
/// The most push requests in one push, so a tick ends even when rows keep changing.
pub(super) const MAX_PUSH_PAGES: usize = 50;
/// The most pull pages in one tick.
const MAX_PULL_PAGES: usize = 50;
/// Held rows read, opened and applied at a time, and the most the retry at the start of a
/// tick tries (it goes on from there next tick, so every held row gets its turn).
const MAX_RETRY: usize = 500;
/// Sealed bytes per push request, under the relay's 4 MiB request limit after base64 and JSON.
const PUSH_BYTES: usize = 2 * 1024 * 1024;

/// What one tick did: counts, and the ids of the meetings it changed here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Rows sent and stored by the relay.
    pub pushed: usize,
    /// Rows sent that the relay already held at the same or a later stamp.
    pub superseded: usize,
    /// Rows left queued because they could not be sealed (over the size limit, or audio): each
    /// such row once, however many push pages read it. Shown on the Sync page through
    /// [`super::SyncStatus::refused`] (T14.43).
    pub refused: usize,
    /// Queued rows this device could not read to send (a damaged voice sample row), left
    /// queued and skipped; the most found in one push page.
    pub unsendable: usize,
    /// Queued rows stamped more than [`MAX_CLOCK_AHEAD_MS`] past this device's clock (its
    /// clock was far ahead when they were written), left queued and not sent (T14.44): the
    /// relay would keep such a row over every later edit of it. A tick that finds any ends
    /// with [`SyncProblem::ClockAhead`] in the status, though it pushed the rest and pulled.
    /// Counted in the push page that reached them (rows are read oldest stamp first, so
    /// every later one is ahead too and is not read).
    pub clock_ahead: usize,
    /// The relay refused a push because a row in it is stamped too far past the relay's clock
    /// (this device's clock is wrong now, or the relay's): the rows of that push and every
    /// later one stay queued, nothing more was pushed this tick, and the tick went on to pull.
    /// It ends with [`SyncProblem::ClockAhead`] in the status, like [`Self::clock_ahead`].
    pub clock_refused: bool,
    /// Rows pulled (held rows tried again not included).
    pub pulled: usize,
    /// Rows written here.
    pub written: usize,
    /// Rows not newer than the copy here.
    pub ignored: usize,
    /// Rows this tick left held for later ([`earshot_store::HoldReason`]): each row it held
    /// because its meeting is in use, its stamp is far ahead or a newer Earshot wrote it, and
    /// every row that still waits for a parent when the tick ends (a row whose parent a later
    /// page of the same tick brought is applied in that tick and not counted, T14.42).
    pub held: usize,
    /// Held rows read from the store and opened again in this tick, each time it happened
    /// (the retry at the start, and the retry of rows waiting for a parent at the end): the
    /// work the retries cost, which stays in proportion to the rows held, not to the pages
    /// pulled.
    pub retried: usize,
    /// Rows that could not be opened or read.
    pub unreadable: usize,
    /// Meetings deleted here because they were deleted on another device.
    pub deleted_meetings: usize,
    /// Repairs made by the convergence rules: "Me" people merged, summaries replaced,
    /// withdrawals kept, and a user's line edits kept over a re-transcription (edited lines
    /// stamped again, lines rewritten under them, their speakers revived; T12.92). Rows, not
    /// words.
    pub repaired: usize,
    /// The meetings whose rows this tick wrote or deleted here (ids only;
    /// [`earshot_store::Applied::meetings`] plus the meetings deleted here).
    pub meetings: BTreeSet<EntityId>,
    /// Whether a person row was written here or "Me" people merged.
    pub people: bool,
    /// The relay's history changed (it was restored from an older copy, or replaced): this
    /// device queued every synced row again and set its cursor to the start, and the tick ended
    /// there (T14.45). The next tick sends and reads everything.
    pub vault_reset: bool,
    /// The pull reached the end of what the relay holds: its last page said `more == false`
    /// (T12.93: with no problem in the tick, no row held and none waiting for a retry, the
    /// one-off copy of legacy ignores may run, [`crate::ignore_copy`]).
    pub pull_complete: bool,
    /// Segment rows whose copy here held text before a page and holds none after it
    /// ([`earshot_store::Applied::text_emptied`], docs/sync-spec.md 15.4): a tick with any runs
    /// one `flush_erasures` at its end, however it ends (15.8). Rows, never content.
    pub text_emptied: usize,
    /// Rows here that did not read and that the tick's pages skipped, each once however many
    /// pages skipped it (docs/sync-spec.md 16.7). Counts only.
    pub damaged_skipped: usize,
    /// The rows behind [`Self::damaged_skipped`] (SQLite rowids, never logged or stored).
    pub(crate) damaged_rows: BTreeSet<(&'static str, i64)>,
    /// Chain steps of a `merged_into` walk that did not read ([`earshot_store::Applied::chains_unknown`],
    /// docs/sync-spec.md 7A.2 D1), summed over the tick's pages. Each is also one of
    /// [`Self::damaged_rows`], so the Sync page's damaged note already counts it.
    pub chains_unknown: usize,
    /// Tombstones the tick's pages stamped again and kept queued
    /// ([`earshot_store::Applied::tombstones_restamped`], docs/sync-spec.md 7A.2 C1): the
    /// start-of-tick retry page, the pull's pages, the `parent` retry and the release.
    pub tombstones_restamped: usize,
    /// The rows those pages wrote with this device's stamp
    /// ([`earshot_store::Applied::stamped_here`]): what C1's extra push sends. Ids only.
    pub(crate) stamped_here: BTreeSet<EntityId>,
    /// Whether C1's extra push ran in this tick (at most one per tick).
    pub extra_push: bool,
    /// The rows behind [`Self::refused`], over both pushes of the tick.
    pub(crate) refused_ids: BTreeSet<EntityId>,
    /// The rows behind [`Self::clock_ahead`], over both pushes of the tick.
    pub(crate) ahead_ids: BTreeSet<EntityId>,
    /// A Repair from sync ended at the end of this tick (docs/sync-spec.md 17.4): the host
    /// scans for damaged items again.
    pub repair_ended: bool,
}

/// What the sweep of replaced text ([`crate::replaced_text`]) reads of a store's sync: whether
/// its sync thread is running, how its last tick ended and whether any tick completed a pull
/// (docs/sync-spec.md 15.6). One entry per store, by device id, for the life of the process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickSeen {
    /// A sync thread of the store is running.
    pub running: bool,
    /// How its last tick ended: `Some(true)` without a problem; `None` before any.
    pub last_ok: Option<bool>,
    /// The last tick's [`TickReport::text_emptied`].
    pub text_emptied: usize,
    /// Whether any tick of this process completed a pull.
    pub pull_completed: bool,
}

static TICKS_SEEN: std::sync::Mutex<std::collections::BTreeMap<DeviceId, TickSeen>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn ticks_seen() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<DeviceId, TickSeen>> {
    TICKS_SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Sync threads running per store (two can run for a moment when one replaces the other).
static THREADS_RUNNING: std::sync::Mutex<std::collections::BTreeMap<DeviceId, u32>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// What the store of `device` has seen of its sync so far ([`TickSeen`]).
#[must_use]
pub fn tick_seen(device: DeviceId) -> TickSeen {
    let mut seen = ticks_seen().get(&device).copied().unwrap_or_default();
    seen.running = THREADS_RUNNING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&device)
        .is_some_and(|n| *n > 0);
    seen
}

/// Held by a running sync thread of the store of `device` ([`TickSeen::running`]).
pub(crate) struct Running(DeviceId);

impl Running {
    pub(crate) fn new(device: DeviceId) -> Self {
        *THREADS_RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(device)
            .or_default() += 1;
        Self(device)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut all = THREADS_RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = all.get_mut(&self.0) {
            *n = n.saturating_sub(1);
        }
    }
}

fn record_tick(device: DeviceId, ok: bool, report: &TickReport) {
    let mut all = ticks_seen();
    let seen = all.entry(device).or_default();
    seen.last_ok = Some(ok);
    seen.text_emptied = report.text_emptied;
    seen.pull_completed |= report.pull_complete;
}

/// Whether the push would seal `row` (its plaintext passes the push's guard,
/// [`earshot_sync::row_refused`]): the store's "lines go out before what they replace" judges
/// queued rows by this, the push's own rule (docs/sync-spec.md 15.2).
pub(crate) fn sealable(row: &SyncedRow) -> bool {
    use earshot_sync::row_refused as r;
    let refused = match row {
        SyncedRow::Meeting(x) => r(x),
        SyncedRow::Track(x) => r(x),
        SyncedRow::Segment(x) => r(x),
        SyncedRow::Speaker(x) => r(x),
        SyncedRow::Note(x) => r(x),
        SyncedRow::Summary(x) => r(x),
        SyncedRow::Person(x) => r(x),
        SyncedRow::Voiceprint(x) => r(x),
        SyncedRow::Folder(x) => r(x),
        SyncedRow::SummaryRequest(x) => r(x),
        SyncedRow::DictionaryWord(x) => r(x),
        SyncedRow::VoiceprintSample(x) => r(x),
    };
    matches!(refused, Ok(None))
}

impl TickReport {
    /// Folds one push's counts into the tick's (docs/sync-spec.md 7A.2 C1, "The tick's counts"):
    /// `unsendable` the larger of the two (each is already the most found in one page),
    /// `refused` and `clock_ahead` the rows of every push of the tick, each counted once.
    pub(crate) fn fold_push(
        &mut self,
        unsendable: usize,
        refused: BTreeSet<EntityId>,
        ahead: BTreeSet<EntityId>,
    ) {
        self.unsendable = self.unsendable.max(unsendable);
        self.refused_ids.extend(refused);
        self.refused = self.refused_ids.len();
        self.ahead_ids.extend(ahead);
        self.clock_ahead = self.ahead_ids.len();
    }

    /// Whether the tick changed anything here: rows written, a meeting deleted or a repair.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.written > 0 || self.deleted_meetings > 0 || self.repaired > 0
    }
}

/// What one pass of the sync thread changed here, as the window hears it (T12.81): its tick and
/// the offload step after it. The ids of the meetings it touched, never anything they hold.
/// `meetings` is empty when only rows outside any meeting changed (people, folders, Dictionary
/// words), which still changes what the meeting list shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncChanges {
    /// The meetings whose rows were written or deleted here, or whose waiting for another
    /// computer the offload step changed (withdrawn, handed back, ended), in id order.
    pub meetings: Vec<EntityId>,
    /// A person changed (a rename, a merge, a "Me" repair): names in every meeting resolve
    /// through persons, so an open meeting is read again whether or not it is named.
    pub people: bool,
}

impl SyncChanges {
    /// What a tick and the offload step after it changed, merged; `None` when neither changed
    /// anything here (a tick that only pushed, or pulled nothing newer, and a step that wrote
    /// nothing as an asker).
    #[must_use]
    pub fn after(
        tick: Option<&TickReport>,
        step: Option<&crate::offload::StepReport>,
    ) -> Option<Self> {
        let ticked = tick.is_some_and(TickReport::changed);
        let stepped = step.is_some_and(|s| !s.meetings.is_empty());
        if !ticked && !stepped {
            return None;
        }
        let mut meetings: BTreeSet<EntityId> = BTreeSet::new();
        if let Some(t) = tick {
            meetings.extend(t.meetings.iter().copied());
        }
        if let Some(s) = step {
            meetings.extend(s.meetings.iter().copied());
        }
        Some(Self {
            meetings: meetings.into_iter().collect(),
            people: tick.is_some_and(|t| t.people),
        })
    }
}

/// Told once per pass of the sync thread that changed anything here
/// ([`SyncClient::with_changes`], [`SyncChanges::after`]), on the sync thread, with no store lock
/// held. It must not block: a host forwards the ids and returns. A panic in it is caught and
/// never ends sync ([`SyncClient::tell_changes`]).
pub type ChangeListener = Arc<dyn Fn(&SyncChanges) + Send + Sync>;

/// What one tick says of damaged rows here (T14.65, docs/sync-spec.md 17.3): counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickDamage {
    /// Rows the tick skipped or could not send because they do not read
    /// ([`TickReport::damaged_skipped`] plus [`TickReport::unsendable`]).
    pub damaged: usize,
    /// A Repair from sync ended with this tick ([`TickReport::repair_ended`]).
    pub repair_ended: bool,
}

/// Told after every tick ([`SyncClient::with_damage`]), on the sync thread, with no store lock
/// held. It must not block.
pub type DamageListener = Arc<dyn Fn(&TickDamage) + Send + Sync>;

/// What is printed when a change listener panics: fixed words, nothing it was told.
pub const LISTENER_PANICKED: &str = "earshot-sync: the change listener panicked";

/// Another device's presence, as this device reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// The device.
    pub device: DeviceId,
    /// Its presence; `None` when its blob cannot be opened or read.
    pub presence: Option<super::Presence>,
    /// Seconds since the relay received it, by the relay's clock.
    pub age_s: u64,
    /// Whether it counts as online ([`super::online`]).
    pub online: bool,
}

/// What another device's presence says of itself, for this device's labels of it: the one
/// reading of a presence blob behind the Sync page's list of computers
/// ([`super::vault_devices`]) and what the sync thread hears ([`PresenceListener`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// The device.
    pub device: DeviceId,
    /// Its name (`None` for an empty one).
    pub name: Option<String>,
    /// The kind of writer it would use, when it offers summaries and this build knows the kind.
    pub writer_kind: Option<crate::offload::WriterKind>,
    /// Where its own local model runs: only a summary worker's, only while it offers summaries
    /// with its local model, and only a word this build knows (T11.6a).
    pub model_place: Option<super::presence::ModelPlace>,
}

impl Peer {
    /// What this device's presence says of itself; `None` when it sent none this device can
    /// read.
    #[must_use]
    pub fn heard(&self) -> Option<Heard> {
        let p = self.presence.as_ref()?;
        let local = p.writer_kind.as_deref() == Some(crate::offload::WriterKind::Local.word());
        Some(Heard {
            device: self.device,
            name: Some(p.name.clone()).filter(|n| !n.is_empty()),
            writer_kind: p
                .writer_kind
                .as_deref()
                .filter(|_| p.offers_summaries)
                .and_then(crate::offload::WriterKind::parse),
            model_place: (p.kind == super::presence::KIND_SERVER && p.offers_summaries && local)
                .then(|| {
                    p.model_place
                        .as_deref()
                        .and_then(super::presence::ModelPlace::parse)
                })
                .flatten(),
        })
    }
}

/// Told what the other devices' presence says each time the sync thread reads it for its own
/// work ([`SyncClient::with_presence`], T14.50): on the sync thread, with no store lock held, at
/// no request of its own (the thread reads presence only while this device waits for a claimed
/// summary request). It must not block. It answers with the devices whose name it had not
/// heard before, or had heard differently: the meetings waiting for those are read again by the
/// window. A panic in it is caught and never ends sync.
pub type PresenceListener = Arc<dyn Fn(&[Heard]) -> Vec<DeviceId> + Send + Sync>;

/// The writer kind a summary worker names in its presence, asked again at every presence send
/// (where its model is can change while it runs).
pub type WorkerWriter =
    std::sync::Arc<dyn Fn() -> Option<crate::offload::WriterKind> + Send + Sync>;

/// The sync client of one device: the relay at the stored address and the device's vault.
pub struct SyncClient {
    services: Services,
    vault: std::sync::Arc<dyn SyncVault>,
    relay: Relay,
    device: DeviceId,
    /// Set by the sync thread's stop: a tick ends at its next page.
    stop: Arc<AtomicBool>,
    /// Where the retry of held rows at the start of each tick is ([`HeldRetry`]).
    retry: std::sync::Mutex<HeldRetry>,
    /// A summary worker's presence ([`SyncClient::as_summary_worker`]): kind `server` and the
    /// writer it names, asked at every send; `None` for the app.
    worker: Option<WorkerWriter>,
    /// Where a summary worker's own local model runs ([`SyncClient::with_model_place`],
    /// T11.6a); sent only by a worker whose writer kind is `local` now.
    model_place: Option<super::presence::ModelPlace>,
    /// Told after every tick that changed rows here ([`SyncClient::with_changes`]).
    changes: Option<ChangeListener>,
    /// Told what presence says when the sync thread reads it ([`SyncClient::with_presence`]).
    presence: Option<PresenceListener>,
    /// Told after every tick what it says of damaged rows ([`SyncClient::with_damage`]).
    damage: Option<DamageListener>,
    /// Whether this client has applied a page with every convergence repair
    /// ([`Store::apply_remote_every_repair`]): its first page, so each start of sync goes over
    /// the whole store once; later pages run only the repairs their own rows call for (T14.50).
    repaired_all: AtomicBool,
    /// The rows this tick's own pushes were numbered with (T10.8p, docs/sync-spec.md section
    /// 19): named in the tick's pulls so the relay leaves them out. Emptied at the start of
    /// every tick and never stored, so it names only rows this tick read from the store and
    /// sent.
    own: std::sync::Mutex<OwnRanges>,
    /// Pull pages per tick and rows per page: `MAX_PULL_PAGES` and `PULL_DEFAULT`, smaller only
    /// in tests (a tick that ends with `more == true`).
    pull_pages: usize,
    pull_limit: u32,
    /// Test only: called inside a tick, once the store's tick lock is held.
    #[cfg(test)]
    in_tick: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test only: called inside a tick after its pages, just before C1 decides on its extra push.
    #[cfg(test)]
    before_extra_push: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test only: called after each push request's answer has been taken in.
    #[cfg(test)]
    after_send: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test only: called after a pull page is applied, just before the cursor moves.
    #[cfg(test)]
    before_cursor_move: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test only: called after each pull page has come back and before it is applied.
    #[cfg(test)]
    after_pull: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// How often a tick waiting for another tick on its store looks again (and whether it was
/// stopped meanwhile).
const TICK_LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// One lock per store, by the store's device id, for as long as the process runs.
type StoreLocks = std::sync::Mutex<std::collections::BTreeMap<DeviceId, Arc<std::sync::Mutex<()>>>>;

/// Held for a whole tick ([`SyncClient::try_tick`]).
static TICK_LOCKS: StoreLocks = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Held for one offload step of a sync thread ([`step_lock`]).
static STEP_LOCKS: StoreLocks = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn store_lock(locks: &StoreLocks, device: DeviceId) -> Arc<std::sync::Mutex<()>> {
    Arc::clone(
        locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(device)
            .or_default(),
    )
}

/// The lock a sync thread holds for each offload step on the store of `device`, so two threads
/// on one store (one replacing the other) never step at once, and a thread that was replaced
/// finds that out under it before it steps again.
pub(super) fn step_lock(device: DeviceId) -> Arc<std::sync::Mutex<()>> {
    store_lock(&STEP_LOCKS, device)
}

impl std::fmt::Debug for SyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncClient").finish_non_exhaustive()
    }
}

/// Where the retry of held rows at the start of each tick is. At most [`MAX_RETRY`] rows are
/// tried per tick, in row-key order from where the last tick stopped, so a store holding more
/// than that still tries each of them in turn (never the same first rows every tick).
///
/// The retry goes through the held rows in passes: a pass starts at the first key and ends
/// when a read comes back short. Rows held because their meeting is in use or a parent is
/// missing are read by every pass. A pass also reads the rows held for a newer format if no
/// pass of this client has yet (they clear only after an update), and the rows held for a far
/// clock if none has, or the last one that did began [`CLOCK_RETRY_MS`] or more ago by this
/// device's clock, or that clock now reads earlier than it did then (it was set).
#[derive(Debug, Default)]
pub(super) struct HeldRetry {
    /// The row key the next retry starts after; `None`: from the first.
    after: Option<[u8; ROW_KEY_LEN]>,
    /// The pass under way; `None` before the first and between passes.
    pass: Option<RetryPass>,
    /// Whether a pass of this client has read the rows held for a newer format.
    format_done: bool,
    /// When (this device's clock, Unix ms) the last finished pass that read the rows held for
    /// a far clock began.
    clock_at: Option<u64>,
}

/// One pass of [`HeldRetry`].
#[derive(Debug, Clone, Copy)]
struct RetryPass {
    format: bool,
    clock: bool,
    began_ms: u64,
}

/// How often rows held because their stamp is far ahead of this device's clock are tried again
/// (T14.44; before it, once per app start). An hour, a judgement: such a row clears when this
/// device's clock is put right or simply with time, the limit it waits for is 24 hours wide, and
/// a retry opens every such row, so more often buys little.
pub(super) const CLOCK_RETRY_MS: u64 = 60 * 60 * 1000;

impl HeldRetry {
    /// The reasons this tick's retry reads and the key it starts after; `now_ms` is this
    /// device's clock.
    pub(super) fn begin(
        &mut self,
        now_ms: u64,
    ) -> (&'static [HoldReason], Option<[u8; ROW_KEY_LEN]>) {
        use HoldReason::{Busy, Clock, Format, Parent};
        let pass = match self.pass {
            Some(pass) => pass,
            None => {
                let clock = self
                    .clock_at
                    .is_none_or(|at| now_ms < at || now_ms - at >= CLOCK_RETRY_MS);
                let pass = RetryPass {
                    format: !self.format_done,
                    clock,
                    began_ms: now_ms,
                };
                self.pass = Some(pass);
                self.after = None;
                pass
            }
        };
        let reasons: &'static [HoldReason] = match (pass.format, pass.clock) {
            (true, true) => &HoldReason::ALL,
            (true, false) => &[Format, Busy, Parent],
            (false, true) => &[Clock, Busy, Parent],
            (false, false) => &[Busy, Parent],
        };
        (reasons, self.after)
    }

    /// The retry read `read` rows of at most `limit`, the last with key `last`.
    pub(super) fn read(&mut self, read: usize, limit: usize, last: Option<[u8; ROW_KEY_LEN]>) {
        if read < limit {
            // The end of the held rows: the pass is over and the next retry starts a new one.
            self.after = None;
            if let Some(pass) = self.pass.take() {
                self.format_done |= pass.format;
                if pass.clock {
                    self.clock_at = Some(pass.began_ms);
                }
            }
        } else {
            self.after = last;
        }
    }
}

/// The sealed row of any synced table.
fn seal(keys: &Keys, row: &SyncedRow) -> Result<SealedRow, SealError> {
    match row {
        SyncedRow::Meeting(r) => seal_row(keys, r),
        SyncedRow::Track(r) => seal_row(keys, r),
        SyncedRow::Segment(r) => seal_row(keys, r),
        SyncedRow::Speaker(r) => seal_row(keys, r),
        SyncedRow::Note(r) => seal_row(keys, r),
        SyncedRow::Summary(r) => seal_row(keys, r),
        SyncedRow::Person(r) => seal_row(keys, r),
        SyncedRow::Voiceprint(r) => seal_row(keys, r),
        SyncedRow::Folder(r) => seal_row(keys, r),
        SyncedRow::SummaryRequest(r) => seal_row(keys, r),
        SyncedRow::DictionaryWord(r) => seal_row(keys, r),
        SyncedRow::VoiceprintSample(r) => seal_row(keys, r),
    }
}

/// Test only: [`seal`], as the push seals.
#[cfg(test)]
pub(super) fn seal_for_test(keys: &Keys, row: &SyncedRow) -> Result<SealedRow, SealError> {
    seal(keys, row)
}

fn wire_row(sealed: SealedRow) -> WireRow {
    WireRow {
        key: B64(sealed.key.0.to_vec()),
        wall_ms: sealed.stamp.wall_ms,
        logical: sealed.stamp.logical,
        node: B64(sealed.stamp.node.as_uuid().as_bytes().to_vec()),
        body: B64(sealed.body),
    }
}

/// A pulled row opened with `keys`: `Ok(Incoming)` to apply or hold, `Err(())` when it
/// cannot be opened or read (counted and skipped).
pub(super) fn open(
    keys: &Keys,
    seq: u64,
    key: &[u8],
    stamp: HlcTimestamp,
    body: Vec<u8>,
) -> Result<Incoming, ()> {
    let key: [u8; ROW_KEY_LEN] = key.try_into().map_err(|_| ())?;
    let (row, entity) = match open_row(keys, RowKey(key), stamp, &body).map_err(|_| ())? {
        Opened::NewerFormat(_) => (None, None),
        // A known entity whose fields this build cannot read was written by a newer Earshot
        // that did not raise the format (or is a damaged voice sample): held like a newer
        // format, never skipped past, unless its kind is switched off here.
        Opened::Row(row) => {
            let entity = row.entity.clone();
            (
                SyncedRow::decode(&row.entity, row.record).unwrap_or(None),
                Some(entity),
            )
        }
    };
    Ok(Incoming {
        key,
        seq,
        stamp,
        body,
        row,
        entity,
    })
}

/// The rows a push answer says this push was given, when it can be trusted to (T10.8p,
/// docs/sync-spec.md 19.3): `accepted > 0` rows numbered `[seq - accepted + 1, seq]`, every one
/// above the vault's highest before the request when the answer names it. `None` otherwise.
/// The caller records it only for an answer judged the same history.
pub(super) fn accepted_range(resp: &earshot_sync::wire::PushResponse) -> Option<(u64, u64)> {
    let n = u64::from(resp.accepted);
    if n == 0 || resp.seq < n {
        return None;
    }
    let first_less_one = resp.seq - n;
    if resp.max_seq.is_some_and(|m| first_less_one < m) {
        return None;
    }
    Some((first_less_one + 1, resp.seq))
}

/// Where a pull page moves the cursor (docs/sync-spec.md 19.3): to its last row, and on the
/// last page (`more` false) of a pull that named its own rows to the highest of that and the
/// vault's highest before the request (`max_seq`, read in the page's own transaction, so every
/// row at or below it was sent or left out as this device's own). Never above `max_seq` when it
/// moves past the last row, never past it while `more` is true. `None`: no move.
pub(super) fn cursor_target(
    last: Option<u64>,
    more: bool,
    named: bool,
    max_seq: Option<u64>,
) -> Option<u64> {
    match (more, named, max_seq) {
        (false, true, Some(m)) => Some(last.map_or(m, |l| l.max(m))),
        _ => last,
    }
}

fn stamp_of(row: &PulledRow) -> Option<HlcTimestamp> {
    let node: [u8; 16] = row.node.0.as_slice().try_into().ok()?;
    Some(HlcTimestamp {
        wall_ms: row.wall_ms,
        logical: row.logical,
        node: DeviceId::from_bytes(node),
    })
}

impl SyncClient {
    /// The client for the address stored in the settings.
    ///
    /// # Errors
    /// [`SyncProblem::Address`] when no usable address is stored; [`SyncProblem::Store`];
    /// [`SyncProblem::Internal`] when the HTTP client cannot be built.
    pub fn new(
        services: Services,
        vault: std::sync::Arc<dyn SyncVault>,
    ) -> Result<Self, SyncProblem> {
        let (address, device) = {
            let db = services.store();
            let settings = sync_settings(&db)?;
            let address = match settings.address {
                Some(Ok(url)) => url,
                _ => return Err(SyncProblem::Address),
            };
            (address, db.device())
        };
        Self::at(services, vault, address, device)
    }

    pub(crate) fn at(
        services: Services,
        vault: std::sync::Arc<dyn SyncVault>,
        address: Url,
        device: DeviceId,
    ) -> Result<Self, SyncProblem> {
        let address = check_address(address.as_str()).map_err(|_| SyncProblem::Address)?;
        let relay = Relay::new(address, std::sync::Arc::clone(&services.clock))?;
        Ok(Self {
            services,
            vault,
            relay,
            device,
            stop: Arc::new(AtomicBool::new(false)),
            retry: std::sync::Mutex::new(HeldRetry::default()),
            worker: None,
            model_place: None,
            changes: None,
            presence: None,
            damage: None,
            repaired_all: AtomicBool::new(false),
            own: std::sync::Mutex::new(OwnRanges::new()),
            pull_pages: MAX_PULL_PAGES,
            pull_limit: earshot_sync::wire::PULL_DEFAULT,
            #[cfg(test)]
            in_tick: None,
            #[cfg(test)]
            before_extra_push: None,
            #[cfg(test)]
            after_send: None,
            #[cfg(test)]
            before_cursor_move: None,
            #[cfg(test)]
            after_pull: None,
        })
    }

    /// Test only: `hook` runs inside every tick of this client, with the tick lock held.
    #[cfg(test)]
    pub(crate) fn with_in_tick(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.in_tick = Some(hook);
        self
    }

    /// Test only: `hook` runs inside every tick of this client after its pages, just before C1
    /// decides whether to push again (to stop the client or change the relay there).
    #[cfg(test)]
    pub(crate) fn with_before_extra_push(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.before_extra_push = Some(hook);
        self
    }

    /// Test only: `hook` runs after each push request of this client, once its answer has been
    /// taken in (to have another device push between two requests of one tick).
    #[cfg(test)]
    pub(crate) fn with_after_send(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.after_send = Some(hook);
        self
    }

    /// Test only: `hook` runs after each pull page is applied, just before the cursor moves (to
    /// rewind the cursor while the page is on the way).
    #[cfg(test)]
    pub(crate) fn with_before_cursor_move(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.before_cursor_move = Some(hook);
        self
    }

    /// Test only: the rows this client's pushes of its last tick were numbered with.
    #[cfg(test)]
    pub(crate) fn own_ranges_for_test(&self) -> OwnRanges {
        self.own_ranges().clone()
    }

    /// Test only: `hook` runs after each pull page has come back, before it is applied and the
    /// cursor moves (to change a switch or the cursor while the page is on the way).
    #[cfg(test)]
    pub(crate) fn with_after_pull(mut self, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.after_pull = Some(hook);
        self
    }

    /// Test only: pull at most `pages` pages of `limit` rows per tick.
    #[cfg(test)]
    pub(crate) fn with_pull_pages(mut self, pages: usize, limit: u32) -> Self {
        self.pull_pages = pages;
        self.pull_limit = limit;
        self
    }

    /// Whether the store holds pulled rows that every tick tries again (held because their
    /// meeting was in use or a parent was missing): until they are applied, a completed pull
    /// has not brought everything here (T12.93, [`crate::ignore_copy`]).
    ///
    /// # Errors
    /// Store errors.
    pub fn holds_rows_for_retry(&self) -> Result<bool, SyncProblem> {
        Ok(self
            .services
            .guarded_read()
            .read()
            .held_count(&[HoldReason::Busy, HoldReason::Parent])?
            > 0)
    }

    /// The client for the relay at `address` rather than the stored one: the summary worker
    /// (T11.6), whose configuration names its relay. The address is checked as a stored one is
    /// ([`super::check_address`]).
    ///
    /// # Errors
    /// [`SyncProblem::Address`] for a refused address; [`SyncProblem::Internal`] when the HTTP
    /// client cannot be built.
    pub fn for_address(
        services: Services,
        vault: std::sync::Arc<dyn SyncVault>,
        address: &str,
    ) -> Result<Self, SyncProblem> {
        let address = check_address(address).map_err(|_| SyncProblem::Address)?;
        let device = services.store().device();
        Self::at(services, vault, address, device)
    }

    /// This client's presence says it is a summary worker (T11.6, docs/sync.md section 10):
    /// kind `server`, and the kind of writer `writer` answers at each presence send (sent while
    /// it offers summaries), in place of the app's kind and its Summaries settings. Asked at
    /// every send, because the label is what tells the user where a transcript goes, and where
    /// the worker's model is can change while it runs (its container starting late).
    #[must_use]
    pub fn as_summary_worker(mut self, writer: WorkerWriter) -> Self {
        self.worker = Some(writer);
        self
    }

    /// A summary worker's presence also says where its own local model runs (T11.6a, the
    /// compose profile it was started with): sent only while this client is a summary worker
    /// ([`Self::as_summary_worker`]) and the writer kind it names at that send is `local`, so
    /// "processor" or "graphics card" never labels a remote endpoint. `None` sends nothing.
    #[must_use]
    pub const fn with_model_place(mut self, place: Option<super::presence::ModelPlace>) -> Self {
        self.model_place = place;
        self
    }

    /// After every pass of the sync thread that changed anything here (its tick, whatever the
    /// tick's outcome, and the offload step after it), `listener` hears the ids of the meetings
    /// it touched, once per pass (T12.81): the app tells its window, which reads them again.
    #[must_use]
    pub fn with_changes(mut self, listener: ChangeListener) -> Self {
        self.changes = Some(listener);
        self
    }

    /// After every tick, `listener` hears what it says of damaged rows here ([`TickDamage`],
    /// T14.65): the host requests a damage scan from it (docs/sync-spec.md 17.3).
    #[must_use]
    pub fn with_damage(mut self, listener: DamageListener) -> Self {
        self.damage = Some(listener);
        self
    }

    /// Tells the damage listener ([`Self::with_damage`]) what `report` says; a panic in it is
    /// caught.
    fn tell_damage(&self, report: &TickReport) {
        let Some(listener) = &self.damage else {
            return;
        };
        let heard = TickDamage {
            damaged: report.damaged_skipped.saturating_add(report.unsendable),
            repair_ended: report.repair_ended,
        };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&heard))).is_err() {
            eprintln!("{LISTENER_PANICKED}");
        }
    }

    /// Tells the listener ([`Self::with_changes`]) what a pass changed. A panic in it is caught
    /// and printed as [`LISTENER_PANICKED`]; returns whether it was told without one.
    pub fn tell_changes(&self, changes: &SyncChanges) -> bool {
        let Some(listener) = &self.changes else {
            return true;
        };
        let told = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(changes)));
        if told.is_err() {
            eprintln!("{LISTENER_PANICKED}");
        }
        told.is_ok()
    }

    /// Each time the sync thread reads the other devices' presence for its own work,
    /// `listener` hears what each said of itself ([`PresenceListener`], T14.50): the app keeps
    /// the names, so a meeting waiting for another computer names it after a restart.
    #[must_use]
    pub fn with_presence(mut self, listener: PresenceListener) -> Self {
        self.presence = Some(listener);
        self
    }

    /// Whether a presence listener was given ([`Self::with_presence`]; tests).
    #[cfg(test)]
    pub(crate) fn hears_presence(&self) -> bool {
        self.presence.is_some()
    }

    /// Tells the listener ([`Self::with_presence`]) what `peers` said, this device left out;
    /// returns the devices it names as newly or differently named (none without a listener, or
    /// when it panics).
    pub fn tell_presence(&self, peers: &[Peer]) -> Vec<DeviceId> {
        let Some(listener) = &self.presence else {
            return Vec::new();
        };
        let heard: Vec<Heard> = peers
            .iter()
            .filter(|p| p.device != self.device)
            .filter_map(Peer::heard)
            .collect();
        if heard.is_empty() {
            return Vec::new();
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&heard)))
            .unwrap_or_default()
    }

    /// Every request this client made, one entry per hop.
    #[must_use]
    pub fn audit_log(&self) -> AuditLog {
        self.relay.audit_log()
    }

    /// This device's id.
    #[must_use]
    pub fn device(&self) -> DeviceId {
        self.device
    }

    pub(crate) fn services(&self) -> &Services {
        &self.services
    }

    pub(crate) fn relay(&self) -> &Relay {
        &self.relay
    }

    /// Sends this device's presence (its name, version, whether it offers summaries, whether
    /// it is recording; `gone` when it is going away).
    ///
    /// # Errors
    /// [`SyncProblem::Vault`] when not set up; the relay's problems.
    pub fn send_presence(&self, gone: bool) -> Result<(), SyncProblem> {
        // A gone blob names no writer, so a worker's locator (which may look a name up) is not
        // asked for one.
        let worker = if gone {
            self.worker.as_ref().map(|_| None)
        } else {
            self.worker_writer_now()
        };
        self.send_presence_with(gone, worker)
    }

    /// A summary worker's writer kind now (its locator asked, which may look a name up; no lock
    /// is held), or `None` for the app. The sync thread asks before it takes the presence lock
    /// and passes the answer to [`Self::send_presence_with`].
    pub(crate) fn worker_writer_now(&self) -> Option<Option<crate::offload::WriterKind>> {
        self.worker.as_ref().map(|worker| worker())
    }

    /// [`Self::send_presence`] with a worker's writer kind already found (`worker`: `None` for
    /// the app, whose writer comes from its Summaries settings).
    pub(crate) fn send_presence_with(
        &self,
        gone: bool,
        worker: Option<Option<crate::offload::WriterKind>>,
    ) -> Result<(), SyncProblem> {
        let secrets = self.vault.load()?.ok_or(SyncProblem::Vault)?;
        let keys = secrets.key.keys();
        let (settings, writer) = {
            let db = self.services.store();
            let settings = sync_settings(&db)?;
            // The writer kind travels only while this device offers to write: the asker's
            // label names it, so the user knows where the transcript goes.
            let writer = match worker {
                _ if !settings.offers_summaries => None,
                Some(worker) => worker,
                None => {
                    crate::offload::WriterKind::of_order(&db).map_err(|_| SyncProblem::Store)?
                }
            };
            (settings, writer)
        };
        let recording = !self.services.recording_meetings().is_empty();
        let model_place = self
            .model_place
            .filter(|_| self.worker.is_some() && writer == Some(crate::offload::WriterKind::Local));
        let presence = super::presence::presence_now(
            if self.worker.is_some() {
                super::presence::KIND_SERVER
            } else {
                super::presence::KIND_APP
            },
            settings.device_name,
            settings.offers_summaries,
            writer,
            model_place,
            recording,
            gone,
        );
        let blob = super::presence::blob_of(&presence, &keys, self.device)?;
        self.relay
            .put_presence(&secrets.token, &super::presence::request_of(blob))
    }

    /// Every device's presence, from the relay.
    ///
    /// # Errors
    /// [`SyncProblem::Vault`] when not set up; the relay's problems.
    pub fn peers(&self) -> Result<Vec<Peer>, SyncProblem> {
        let secrets = self.vault.load()?.ok_or(SyncProblem::Vault)?;
        let keys = secrets.key.keys();
        let answer = self.relay.presence(&secrets.token)?;
        Ok(answer
            .devices
            .into_iter()
            .filter_map(|e| {
                let id: [u8; 16] = e.device_id.0.as_slice().try_into().ok()?;
                let device = DeviceId::from_bytes(id);
                let presence = super::presence::open_blob(&keys, device, &e.blob.0);
                let gone = presence.as_ref().is_some_and(|p| p.gone);
                Some(Peer {
                    device,
                    online: presence.is_some() && super::online(e.age_s, gone),
                    presence,
                    age_s: e.age_s,
                })
            })
            .collect())
    }

    /// [`super::vault_devices`] through this client (T14.50): a host that lists the devices
    /// again and again (the open Sync page) asks through a client it already has, the running
    /// sync thread's when there is one, instead of making one, with its own HTTP client and
    /// runtime, for every ask.
    ///
    /// Safe beside a tick of this client on another thread: it reads the vault and makes two
    /// requests, and takes neither the tick lock, the store lock nor any lock of the sync
    /// thread's, so a tick never waits for it and it never waits for a tick. The relay's
    /// requests of both go through one HTTP client and runtime, which serve callers on several
    /// threads at once (the sync thread's gone presence already does).
    ///
    /// # Errors
    /// As [`super::vault_devices`].
    pub fn vault_devices(&self) -> Result<Vec<super::SyncDevice>, SyncProblem> {
        let secrets = self.vault.load()?.ok_or(SyncProblem::Vault)?;
        let me = *self.device.as_uuid().as_bytes();
        let answer = self.relay.vault(&secrets.token)?;
        let peers = self.peers()?;
        Ok(super::devices_of(me, answer, &peers))
    }

    /// This client giving each request at most `left()` (the time a bounded pass has left,
    /// T10.8g), never more than the usual request timeout.
    pub(crate) fn with_request_limit(mut self, left: super::client::TimeLeft) -> Self {
        self.relay = self.relay.limited(left);
        self
    }

    /// The flag that ends a tick at its next page.
    pub(crate) fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// One tick: push, then pull and apply. Records the outcome in `sync-status`.
    ///
    /// # Errors
    /// The first [`SyncProblem`]; what was pushed or applied before it stays done.
    pub fn tick(&self) -> Result<TickReport, SyncProblem> {
        let (report, outcome) = self.tick_reporting();
        outcome.map(|()| report)
    }

    /// [`Self::tick`], keeping what it did even when it ends on a problem (rows applied before
    /// the problem stay applied, and the window must hear of them).
    ///
    /// Ticks on one store never run at once (T14.45 review): a second client's tick waits here
    /// until the first has ended (two sync threads can exist for a moment when one replaces the
    /// other, and what a tick decides from the cursor record assumes no other tick moves it
    /// meanwhile). A client that has been stopped does no tick at all: it returns an empty
    /// report, having pushed, pulled and recorded nothing. Nothing is held while waiting.
    pub fn tick_reporting(&self) -> (TickReport, Result<(), SyncProblem>) {
        loop {
            if self.stopping() {
                return (TickReport::default(), Ok(()));
            }
            if let Some(done) = self.try_tick() {
                return done;
            }
            std::thread::sleep(TICK_LOCK_POLL);
        }
    }

    /// One tick, unless another tick on this store is in progress (`None`: nothing was done).
    /// The store's tick lock is held from here to the end of the tick, across its requests,
    /// and by nothing else: never while a thread is joined or a presence lock is waited for.
    pub(crate) fn try_tick(&self) -> Option<(TickReport, Result<(), SyncProblem>)> {
        let lock = store_lock(&TICK_LOCKS, self.device);
        let _tick = match lock.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        if self.stopping() {
            // Stopped while it waited: the thread that replaced this one ticks from here on.
            return Some((TickReport::default(), Ok(())));
        }
        #[cfg(test)]
        if let Some(hook) = &self.in_tick {
            hook();
        }
        let mut report = TickReport::default();
        let outcome = self.tick_into(&mut report);
        let stopped = self.stopping();
        record_tick(self.device, outcome.is_ok(), &report);
        self.services.guarded_write(|w| {
            // Text a page took out leaves the write-ahead log too, however the tick ended
            // (docs/sync-spec.md 15.8). Best effort: a Busy leaves it to the next checkpoint.
            if report.text_emptied > 0 {
                let _ = w.flush_erasures();
            }
            // Rows still waiting for a parent when the tick ends, whenever they were pulled.
            report.held = report.held.saturating_add(
                w.read()
                    .held_count(&[HoldReason::Parent])
                    .ok()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0),
            );
            let mut status = {
                let g = w.read();
                sync_status_of(&|k| g.local_value(k)).unwrap_or_default()
            };
            status.unreadable = status
                .unreadable
                .saturating_add(u64::try_from(report.unreadable).unwrap_or(u64::MAX));
            match &outcome {
                // A tick cut short by a stop (a bounded pass at its limit, a replaced or paused
                // thread) did not complete: it records no success and no problem (T10.8g).
                Ok(()) if stopped => {}
                Ok(()) => {
                    // A tick that left rows unsent for their far stamps did everything else,
                    // so it counts as a sync; the status still says why those rows wait.
                    status.problem = (report.clock_ahead > 0 || report.clock_refused)
                        .then_some(SyncProblem::ClockAhead);
                    status.last_success_unix_ms = Some(self.services.clock.now_unix_ms());
                    status.unsendable = u64::try_from(report.unsendable).unwrap_or(u64::MAX);
                    status.refused = u64::try_from(report.refused).unwrap_or(u64::MAX);
                    status.damaged_skipped =
                        u64::try_from(report.damaged_skipped).unwrap_or(u64::MAX);
                }
                Err(p) => status.problem = Some(*p),
            }
            let _ = set_sync_status_in(w, &status);
            // A Repair from sync ends with the first tick whose pull reached the relay's last
            // row with nothing held, as the ignore copy requires (docs/sync-spec.md 17.4).
            if outcome.is_ok()
                && !stopped
                && report.pull_complete
                && report.held == 0
                && w.read()
                    .held_count(&[HoldReason::Busy, HoldReason::Parent])
                    .is_ok_and(|n| n == 0)
            {
                report.repair_ended = super::repair::end_after_tick(w).unwrap_or(false);
            }
        });
        self.tell_damage(&report);
        Some((report, outcome))
    }

    fn tick_into(&self, report: &mut TickReport) -> Result<(), SyncProblem> {
        // A tick names only rows its own pushes were given (docs/sync-spec.md 19.3).
        *self.own_ranges() = OwnRanges::new();
        let secrets = self.vault.load()?.ok_or(SyncProblem::Vault)?;
        let keys = secrets.key.keys();
        let kinds = {
            let r = self.services.guarded_read();
            let g = r.read();
            sync_settings_of(&|k| g.local_value(k))?.kinds()
        };
        if kinds.dictionary {
            // Words this device had before its rows existed (an older Earshot) get rows before
            // anything is pulled, so the list rebuilt after a page never loses them.
            crate::vocabulary::reconcile(&self.services)?;
        }
        match self.push(&keys, &secrets.token, kinds, report, None) {
            // The relay refused the push for a far stamp: this device's clock is wrong now, or
            // the relay's is. The rows stay queued, as when this device finds such rows itself,
            // and the tick goes on to receive: a wrong clock must not cut a device off from
            // what the others send (T14.44).
            Err(SyncProblem::ClockAhead) => report.clock_refused = true,
            other => other?,
        }
        if report.vault_reset {
            // Everything is queued again and the cursor is at the start: the next tick sends
            // and reads it all (it comes soon, the queue having grown).
            return Ok(());
        }
        let mut parents = self.retry_held(&keys, kinds, report)?;
        let pulled = self.pull(&keys, &secrets.token, report, &mut parents);
        // Rows pulled before a parent this tick brought apply now, not next tick (T14.42):
        // once, after the last page, also when the pull ended on a problem part of the way.
        let retried = if parents > 0 {
            self.retry_parents(&keys, kinds, report)
        } else {
            Ok(())
        };
        // The release of the two holds (docs/sync-spec.md 15.4): after a pull that read the
        // relay to its end, and after the retry.
        let released = if pulled.is_ok() && retried.is_ok() && report.pull_complete {
            self.release_holds(&keys, kinds, report)
        } else {
            Ok(())
        };
        // A first tick that applied no page at all still runs every repair once, with no rows
        // (docs/sync-spec.md 7A.2): rows an earlier build left are mended at the first start.
        let repaired =
            if self.repaired_all.load(Ordering::Relaxed) || self.stopping() || report.vault_reset {
                Ok(())
            } else {
                self.repair_all_once(kinds, report)
            };
        #[cfg(test)]
        if let Some(hook) = &self.before_extra_push {
            hook();
        }
        // C1: tombstones the tick's pages stamped again leave in this tick, whatever the
        // pull's result.
        let extra = self.extra_push(&keys, &secrets.token, kinds, report);
        pulled.and(retried).and(released).and(repaired).and(extra)
    }

    /// C1's extra push (docs/sync-spec.md 7A.2): when the tick's pages stamped a tombstone again,
    /// [`Self::push`] once more, restricted to the rows they wrote with this device's stamp
    /// ([`TickReport::stamped_here`]), so it keeps every filter a push has. At most once per
    /// tick; never after a first push the relay refused for a far stamp (it would be refused
    /// again), after a vault reset, or while stopping. A refusal for a far stamp here is the
    /// tick's [`TickReport::clock_refused`] too; the rows stay queued for the next tick.
    fn extra_push(
        &self,
        keys: &Keys,
        token: &super::DeviceToken,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<(), SyncProblem> {
        if report.tombstones_restamped == 0
            || report.stamped_here.is_empty()
            || report.clock_refused
            || report.vault_reset
            || self.stopping()
        {
            return Ok(());
        }
        report.extra_push = true;
        let only = report.stamped_here.clone();
        match self.push(keys, token, kinds, report, Some(&only)) {
            Err(SyncProblem::ClockAhead) => {
                report.clock_refused = true;
                Ok(())
            }
            other => other,
        }
    }

    /// The release (docs/sync-spec.md 15.4): every row H1 or H2 holds
    /// ([`Store::held_by_replaced_text`]) is applied whatever its track then shows, unless a row that could still give
    /// its track a live final row is held too (a live final row of that meeting and track held
    /// as busy, parent or clock). Held rows are read [`MAX_RETRY`] at a time; the segment
    /// tombstones among those held for a parent are kept and applied [`MAX_RETRY`] a page.
    fn release_holds(
        &self,
        keys: &Keys,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<(), SyncProblem> {
        use earshot_core::model::TranscriptPass;
        // The tracks a held row could still give a line.
        let mut blocked: BTreeSet<(EntityId, EntityId)> = BTreeSet::new();
        let mut candidates: Vec<Incoming> = Vec::new();
        // Only the rows H1 and H2 hold are released; any other row held for a parent waits for
        // its parent as before.
        let theirs = self
            .services
            .guarded_read()
            .read()
            .held_by_replaced_text()?;
        if theirs.is_empty() {
            return Ok(());
        }
        let mut after: Option<[u8; ROW_KEY_LEN]> = None;
        loop {
            if self.stopping() {
                return Ok(());
            }
            let held = self.services.guarded_read().read().held_page(
                &[HoldReason::Busy, HoldReason::Parent, HoldReason::Clock],
                after.as_ref(),
                MAX_RETRY,
            )?;
            let Some(last) = held.last() else { break };
            after = Some(last.key);
            let full = held.len() >= MAX_RETRY;
            for h in held {
                let reason = h.reason;
                let Ok(inc) = open(keys, h.seq, &h.key, h.stamp, h.body) else {
                    continue;
                };
                if let Some(SyncedRow::Segment(s)) = &inc.row {
                    if s.pass == TranscriptPass::Final && !s.meta.deleted {
                        blocked.insert((s.meeting_id, s.segment.track));
                    } else if s.meta.deleted
                        && reason == HoldReason::Parent
                        && theirs.contains(&inc.key)
                    {
                        candidates.push(inc);
                    }
                }
            }
            if !full {
                break;
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        candidates.sort_by_key(|inc| inc.seq);
        for chunk in candidates.chunks(MAX_RETRY) {
            report.retried += chunk.len();
            self.apply_releasing(chunk, kinds, &blocked, report)?;
        }
        Ok(())
    }

    /// Sends queued rows, oldest stamp first, in pages; `only` restricts them to those ids
    /// (C1's extra push, [`earshot_store::Store::outbox_page_only`]). The tick's counts are folded, never
    /// replaced, so a second push in one tick keeps what the first found: `unsendable` the larger,
    /// `refused` and `clock_ahead` the rows of both pushes counted once.
    fn push(
        &self,
        keys: &Keys,
        token: &super::DeviceToken,
        kinds: SyncKinds,
        report: &mut TickReport,
        only: Option<&BTreeSet<EntityId>>,
    ) -> Result<(), SyncProblem> {
        // Queued rows that cannot be read (a damaged voice sample row) stay queued and are
        // reported, never sent: one damaged row never stops every push.
        let mut unreadable = 0;
        // Rows that cannot be sealed stay queued too, so a later page of this tick reads them
        // again: each is counted once.
        let mut refused: BTreeSet<EntityId> = BTreeSet::new();
        // Rows stamped further past this device's clock than any device applies (T14.44) are
        // not sent: the relay keeps the latest stamp, so such a row would shadow every later
        // edit of it made where the clock is right. They stay queued and go once time has
        // passed them. (The relay refuses them too: this device's clock may itself be wrong.)
        let mut ahead: BTreeSet<EntityId> = BTreeSet::new();
        let latest_ms = self
            .services
            .clock
            .now_unix_ms()
            .saturating_add(MAX_CLOCK_AHEAD_MS);
        let result = (|| {
            for _ in 0..MAX_PUSH_PAGES {
                if self.stopping() {
                    return Ok(());
                }
                let recording = self.services.recording_meetings();
                let page = self
                    .services
                    .guarded_read()
                    .read()
                    .outbox_page_only(PUSH_PAGE, &recording, kinds, only)?;
                unreadable = unreadable.max(page.unreadable);
                let mut rows = page.rows;
                if rows.is_empty() {
                    return Ok(());
                }
                let full = rows.len() + page.unreadable >= PUSH_PAGE;
                // A recording that started while the page was read: its rows wait too.
                let now_recording = self.services.recording_meetings();
                rows.retain(|r| r.meeting().is_none_or(|m| !now_recording.contains(&m)));
                let mut sent: Vec<(&'static str, EntityId, HlcTimestamp)> = Vec::new();
                let mut batch = Vec::new();
                let mut bytes = 0;
                for row in &rows {
                    if row.meta().updated_at.wall_ms > latest_ms {
                        ahead.insert(row.id());
                        continue;
                    }
                    let sealed = match seal(keys, row) {
                        Ok(s) => s,
                        Err(SealError::Refused(_)) => {
                            refused.insert(row.id());
                            continue;
                        }
                        Err(_) => return Err(SyncProblem::Internal),
                    };
                    if bytes + sealed.body.len() > PUSH_BYTES && !batch.is_empty() {
                        self.send(token, std::mem::take(&mut batch), &mut sent, report)?;
                        if report.vault_reset {
                            return Ok(());
                        }
                        bytes = 0;
                    }
                    bytes += sealed.body.len();
                    batch.push((row.table(), row.id(), wire_row(sealed)));
                }
                if !batch.is_empty() {
                    self.send(token, batch, &mut sent, report)?;
                }
                if report.vault_reset {
                    return Ok(());
                }
                // A page is read oldest stamp first, so every row after one that is too far
                // ahead is too far ahead as well: nothing more to send this tick.
                if sent.is_empty() || !full || !ahead.is_empty() {
                    return Ok(());
                }
            }
            Ok(())
        })();
        report.fold_push(unreadable, refused, ahead);
        result
    }

    /// Sends one request and marks its rows sent (a superseded row too: the newer copy comes
    /// back in the pull).
    fn send(
        &self,
        token: &super::DeviceToken,
        batch: Vec<(&'static str, EntityId, WireRow)>,
        sent: &mut Vec<(&'static str, EntityId, HlcTimestamp)>,
        report: &mut TickReport,
    ) -> Result<(), SyncProblem> {
        // Stopped: nothing more goes out, and the batch's rows stay queued (T10.8g).
        if self.stopping() {
            return Ok(());
        }
        let mut marks = Vec::with_capacity(batch.len());
        let mut rows = Vec::with_capacity(batch.len());
        for (table, id, row) in batch {
            let node: [u8; 16] = row
                .node
                .0
                .as_slice()
                .try_into()
                .map_err(|_| SyncProblem::Internal)?;
            marks.push((
                table,
                id,
                HlcTimestamp {
                    wall_ms: row.wall_ms,
                    logical: row.logical,
                    node: DeviceId::from_bytes(node),
                },
            ));
            rows.push(row);
        }
        let keys: BTreeSet<Vec<u8>> = rows.iter().map(|r| r.key.0.clone()).collect();
        // What this device has seen of the vault goes with the push (T14.45): a relay that
        // holds less was restored from an older copy, and says so in its answer.
        let seen = {
            let r = self.services.guarded_read();
            let g = r.read();
            cursor_of(&|k| g.local_value(k))?
        };
        let resp = self.relay.push(
            token,
            &PushRequest {
                format: ENVELOPE_FORMAT,
                rows,
                seen_seq: (seen.seen() > 0).then_some(seen.seen()),
                epoch: seen.epoch,
            },
        )?;
        // Every row sent is stored or superseded; any other answer is not a relay's, and the
        // rows stay queued.
        let accepted = usize::try_from(resp.accepted).unwrap_or(usize::MAX);
        if accepted.checked_add(resp.superseded.len()) != Some(marks.len())
            || resp.superseded.iter().any(|k| !keys.contains(&k.0))
        {
            return Err(SyncProblem::Server);
        }
        report.superseded += resp.superseded.len();
        report.pushed += accepted;
        let sent_ms = self.services.clock.now_unix_ms();
        self.services
            .guarded_write(|w| w.outbox_sent(&marks, sent_ms))?;
        sent.extend(marks);
        // The relay's history, as this answer shows it. A relay from before T14.45 names no
        // epoch and no number from before the request; its highest number after storing the
        // rows it accepted gives that one.
        let before = resp
            .max_seq
            .unwrap_or_else(|| resp.seq.saturating_sub(u64::from(resp.accepted)));
        let now_ms = self.services.clock.now_unix_ms();
        let seen = VaultSeen {
            epoch: resp.epoch.as_ref().map(|e| e.0.as_slice()),
            before: Some(before),
            now: Some(resp.seq),
        };
        if self
            .services
            .guarded_write(|w| observe_vault(w, seen, now_ms))?
        {
            report.vault_reset = true;
        } else if let Some((lo, hi)) = accepted_range(&resp) {
            // The same history: the rows this push was given are this tick's own
            // (docs/sync-spec.md 19.3).
            self.own_ranges().add(lo, hi);
        }
        #[cfg(test)]
        if let Some(hook) = &self.after_send {
            hook();
        }
        Ok(())
    }

    fn own_ranges(&self) -> std::sync::MutexGuard<'_, OwnRanges> {
        self.own
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens held rows again and applies them as one page, at most [`MAX_RETRY`] a tick, going
    /// on next tick from where this one stopped ([`HeldRetry`]): rows held because their
    /// meeting was in use or a parent was missing, every tick; rows held for a newer format,
    /// once per client (they clear only after an update); rows held for a clock far ahead,
    /// once per client and then every hour (they clear with time, or when this device's clock
    /// is put right). The rows are selected by reason in SQL, never all read into memory. A
    /// held row that no longer opens (sealed under a vault this device left) is not retried.
    ///
    /// Returns how many rows other rows belong to it wrote for the first time (a track whose
    /// meeting came meanwhile): the tick's last step tries the rows waiting for them.
    fn retry_held(
        &self,
        keys: &Keys,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<usize, SyncProblem> {
        let now_ms = self.services.clock.now_unix_ms();
        let (reasons, after) = self.retry_state().begin(now_ms);
        let held =
            self.services
                .guarded_read()
                .read()
                .held_page(reasons, after.as_ref(), MAX_RETRY)?;
        self.retry_state()
            .read(held.len(), MAX_RETRY, held.last().map(|h| h.key));
        self.apply_held(keys, held, kinds, report)
    }

    fn retry_state(&self) -> std::sync::MutexGuard<'_, HeldRetry> {
        self.retry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens `held` and applies it as one page in the order it was pulled; returns how many
    /// rows other rows belong to it wrote for the first time.
    fn apply_held(
        &self,
        keys: &Keys,
        held: Vec<earshot_store::Held>,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<usize, SyncProblem> {
        report.retried += held.len();
        let mut page: Vec<Incoming> = held
            .into_iter()
            .filter_map(|h| open(keys, h.seq, &h.key, h.stamp, h.body).ok())
            .collect();
        page.sort_by_key(|inc| inc.seq);
        self.apply(&page, kinds, report)
    }

    /// Applies again, in this tick, every row held because a row it belongs to had not arrived
    /// (T14.42): called once, after the tick's last page, when the tick wrote such a row for
    /// the first time (a meeting, a track, a speaker). A pass reads every row held for a
    /// parent, [`MAX_RETRY`] at a time; passes repeat until one frees no further parent (a line
    /// waits for its track, which waits for its meeting), so a held row is opened at most once
    /// per level it waits on, whatever the number of pages: the work is in proportion to the
    /// rows held. (Run after every page that brought a parent, as it first was, it opened every
    /// held row once per such page.) The held table does not record which row a held row waits
    /// for, so the rows to try cannot be picked out in SQL. Each pass that goes on wrote a held
    /// row, so the passes end. Without this a new computer, which pulls most rows before the
    /// meeting row they belong to (the relay files a row at the end each time it changes),
    /// filled in a tick at a time.
    fn retry_parents(
        &self,
        keys: &Keys,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<(), SyncProblem> {
        loop {
            let mut after: Option<[u8; ROW_KEY_LEN]> = None;
            let mut freed = 0;
            loop {
                if self.stopping() {
                    return Ok(());
                }
                let held = self.services.guarded_read().read().held_page(
                    &[HoldReason::Parent],
                    after.as_ref(),
                    MAX_RETRY,
                )?;
                let Some(last) = held.last() else { break };
                after = Some(last.key);
                let full = held.len() >= MAX_RETRY;
                freed += self.apply_held(keys, held, kinds, report)?;
                if !full {
                    break;
                }
            }
            if freed == 0 {
                return Ok(());
            }
        }
    }

    /// Pulls pages after the cursor and applies them. `parents` gains the rows other rows
    /// belong to that a page wrote for the first time.
    fn pull(
        &self,
        keys: &Keys,
        token: &super::DeviceToken,
        report: &mut TickReport,
        parents: &mut usize,
    ) -> Result<(), SyncProblem> {
        for _ in 0..self.pull_pages {
            if self.stopping() {
                return Ok(());
            }
            // A Repair from sync marks its read from row 0 before the request, never after a
            // cursor move (docs/sync-spec.md 17.4).
            if super::repair::repair_step(&self.services)? == Some(super::RepairStep::Armed) {
                self.services
                    .guarded_write(super::repair::mark_before_request)?;
            }
            // The cursor and the kind switches are read together: turning a switch on resets
            // the cursor, and the page is applied under the switches it was pulled for.
            let (cursor, kinds) = {
                let r = self.services.guarded_read();
                let g = r.read();
                let read = |k: &str| g.local_value(k);
                (cursor_of(&read)?, sync_settings_of(&read)?.kinds())
            };
            let after = cursor.pull_seq;
            let own = self.own_ranges().clone();
            let named = !own.is_empty();
            let PullResponse {
                rows,
                more,
                vault_format,
                epoch,
                max_seq,
            } = self
                .relay
                .pull(token, after, self.pull_limit, &cursor, Some(&own))?;
            #[cfg(test)]
            if let Some(hook) = &self.after_pull {
                hook();
            }
            // Stopped while the page was on its way: it is not applied, and the cursor has not
            // moved, so the next tick reads it again (T10.8g).
            if self.stopping() {
                return Ok(());
            }
            if vault_format > ENVELOPE_FORMAT {
                return Err(SyncProblem::UpdateNeeded);
            }
            let last = rows.iter().map(|r| r.seq).max();
            // The relay's history, as this answer shows it (T14.45). If it changed, this
            // page was read from a cursor that means nothing in it: nothing of the page is
            // applied, and the next tick reads the vault from the start.
            let now_ms = self.services.clock.now_unix_ms();
            let seen = VaultSeen {
                epoch: epoch.as_ref().map(|e| e.0.as_slice()),
                before: max_seq,
                now: max_seq.max(last),
            };
            if self
                .services
                .guarded_write(|w| observe_vault(w, seen, now_ms))?
            {
                report.vault_reset = true;
                return Ok(());
            }
            report.pulled += rows.len();
            let mut page = Vec::with_capacity(rows.len());
            for r in rows {
                let opened = stamp_of(&r)
                    .ok_or(())
                    .and_then(|stamp| open(keys, r.seq, &r.key.0, stamp, r.body.0));
                match opened {
                    Ok(inc) => page.push(inc),
                    Err(()) => report.unreadable += 1,
                }
            }
            *parents += self.apply(&page, kinds, report)?;
            // The cursor moves (to the page's last row, or on the last page of a pull that named
            // this tick's own rows to `max_seq`, T10.8p), or a page that moves nothing finds it
            // still where the page was pulled from; otherwise it was rewound meanwhile (a switch
            // turned on, a Repair): read from there next tick, and the pull is not complete
            // (T10.8s).
            #[cfg(test)]
            if let Some(hook) = &self.before_cursor_move {
                hook();
            }
            let current = match cursor_target(last, more, named, max_seq) {
                Some(to) if to > after => self
                    .services
                    .guarded_write(|w| advance_cursor(w, &cursor, to))?,
                _ => {
                    let r = self.services.guarded_read();
                    let g = r.read();
                    cursor_unchanged(&|k| g.local_value(k), &cursor)?
                }
            };
            if !current {
                return Ok(());
            }
            if !more {
                report.pull_complete = true;
                return Ok(());
            }
            if last.is_none() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Runs this device's deletion of every meeting the page deletes, then applies the page.
    /// Returns how many rows other rows belong to the page wrote for the first time
    /// ([`earshot_store::Applied::parents_written`]).
    fn apply(
        &self,
        page: &[Incoming],
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<usize, SyncProblem> {
        self.apply_with(page, kinds, report, None)
    }

    /// [`Self::apply`] for the release of the two holds ([`Store::apply_remote_releasing`]).
    fn apply_releasing(
        &self,
        page: &[Incoming],
        kinds: SyncKinds,
        blocked: &BTreeSet<(EntityId, EntityId)>,
        report: &mut TickReport,
    ) -> Result<usize, SyncProblem> {
        self.apply_with(page, kinds, report, Some(blocked))
    }

    fn apply_with(
        &self,
        page: &[Incoming],
        kinds: SyncKinds,
        report: &mut TickReport,
        release: Option<&BTreeSet<(EntityId, EntityId)>>,
    ) -> Result<usize, SyncProblem> {
        if page.is_empty() {
            return Ok(0);
        }
        self.apply_now(page, kinds, report, release)
    }

    /// Every convergence repair once, with no rows, for a client that has applied no page yet
    /// (docs/sync-spec.md 7A.2, the last paragraph): a first tick whose pull is empty still mends
    /// what an earlier build left.
    fn repair_all_once(
        &self,
        kinds: SyncKinds,
        report: &mut TickReport,
    ) -> Result<(), SyncProblem> {
        self.apply_now(&[], kinds, report, None).map(|_| ())
    }

    fn apply_now(
        &self,
        page: &[Incoming],
        kinds: SyncKinds,
        report: &mut TickReport,
        release: Option<&BTreeSet<(EntityId, EntityId)>>,
    ) -> Result<usize, SyncProblem> {
        for meeting in self.meetings_deleted_elsewhere(page)? {
            match self.services.delete_meeting(meeting) {
                Ok(_) => {
                    report.deleted_meetings += 1;
                    report.meetings.insert(meeting);
                }
                // In use here: the apply holds its rows until it is free.
                Err(crate::RuntimeError::MeetingBusy(_)) => {}
                Err(_) => return Err(SyncProblem::Store),
            }
        }
        let leased: BTreeSet<EntityId> = self.services.leased_meetings();
        let is_leased = |m: EntityId| leased.contains(&m);
        let now_ms = self.services.clock.now_unix_ms();
        // Speaker rows' names and each meeting's current summary before the page, so a name
        // the summary used is judged here as on the computer that changed it, and a summary
        // the page brings in is never judged (T12.82, `crate::summary_names`).
        let mut speakers: std::collections::BTreeMap<EntityId, BTreeSet<EntityId>> =
            std::collections::BTreeMap::new();
        for inc in page {
            if let Some(SyncedRow::Speaker(s)) = &inc.row {
                speakers.entry(s.meeting_id).or_default().insert(s.id);
            }
        }
        // Word choices of lines a page replaced go with them (docs/sync-spec.md 15.3): dropped
        // in the page's transaction for every meeting the page carries a segment row of.
        let segment_meetings: BTreeSet<EntityId> = page
            .iter()
            .filter_map(|inc| match &inc.row {
                Some(SyncedRow::Segment(s)) => Some(s.meeting_id),
                _ => None,
            })
            .collect();
        // The first page this client applies runs every convergence repair, whatever it holds
        // (rows left unrepaired by an earlier build are mended once per start); every later one
        // runs the repairs its own rows call for (T14.50). One tick at a time on a store, so the
        // flag has one writer.
        let every = release.is_none() && !self.repaired_all.load(Ordering::Relaxed);
        let applied = self.services.guarded_write(|w| {
            apply_page_in(
                w,
                page,
                kinds,
                &is_leased,
                now_ms,
                &speakers,
                &segment_meetings,
                release,
                every,
            )
        })?;
        if every {
            self.repaired_all.store(true, Ordering::Relaxed);
        }
        report.written += applied.written;
        report.text_emptied += applied.text_emptied;
        report.ignored += applied.ignored + applied.skipped;
        // Rows held for a parent are counted once, from the store, when the tick ends: a later
        // page of this tick may bring the parent.
        report.held += HoldReason::ALL
            .iter()
            .zip(applied.held)
            .filter(|(reason, _)| **reason != HoldReason::Parent)
            .map(|(_, n)| n)
            .sum::<usize>();
        report.repaired += applied.mes_merged
            + applied.summaries_replaced
            + applied.withdrawals_kept
            + applied.edited_lines_kept
            + applied.lines_rewritten_under_edits
            + applied.speakers_revived
            + applied.persons_removed_with
            + applied.speakers_unlinked;
        // C1 (docs/sync-spec.md 7A.2): what every page of the tick stamped again, for the
        // extra push.
        report.tombstones_restamped += applied.tombstones_restamped;
        report
            .stamped_here
            .extend(applied.stamped_here.iter().copied());
        report.chains_unknown += applied.chains_unknown;
        report
            .damaged_rows
            .extend(applied.damaged_rows.iter().copied());
        report.damaged_skipped = report.damaged_rows.len();
        report.meetings.extend(applied.meetings);
        report.people |= applied.people;
        Ok(applied.parents_written)
    }

    /// Meetings this page deletes that are live here, whatever the stamps: a meeting row
    /// edited here after the deletion would otherwise stay live over children the deletion
    /// cleared. The deletion here is stamped now, so it wins everywhere. A tombstone stamped
    /// further ahead than [`MAX_CLOCK_AHEAD_MS`] deletes nothing (its row is held, as any).
    /// A local row that does not read is deleted too unless its `deleted` reads `Yes`: the
    /// pulled tombstone decides, through T14.26's deletion, which handles a damaged meeting
    /// (docs/sync-spec.md 16.5 item 15).
    fn meetings_deleted_elsewhere(&self, page: &[Incoming]) -> Result<Vec<EntityId>, SyncProblem> {
        let now = self.services.clock.now_unix_ms();
        meetings_deleted_elsewhere_in(&self.services.guarded_read(), page, now)
    }
}

/// The root of [`SyncClient::meetings_deleted_elsewhere`] (T14.57).
///
/// # Errors
/// Store errors.
pub(crate) fn meetings_deleted_elsewhere_in(
    r: &crate::services::ServicesRead<'_>,
    page: &[Incoming],
    now: u64,
) -> Result<Vec<EntityId>, SyncProblem> {
    let g = r.read();
    let mut out = Vec::new();
    for inc in page {
        if let Some(SyncedRow::Meeting(m)) = &inc.row
            && m.meta.deleted
            && m.meta.updated_at.wall_ms <= now.saturating_add(MAX_CLOCK_AHEAD_MS)
        {
            let live_here = match g.meeting_or_damaged(m.id)? {
                None => false,
                Some(Ok(local)) => !local.meta.deleted,
                Some(Err(())) => g.meeting_deleted(m.id)? != Some(earshot_store::Deleted::Yes),
            };
            if live_here {
                out.push(m.id);
            }
        }
    }
    Ok(out)
}

use crate::services::ApplyHow;

/// The root of a pulled page's apply (T14.57, docs/sync-spec.md 16.3): `names_before`, the
/// page with its `after` closure ([`after_page`]) and the checkpoint, under one lock.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_page_in(
    w: &mut crate::services::ServicesWrite<'_>,
    page: &[Incoming],
    kinds: SyncKinds,
    leased: &dyn Fn(EntityId) -> bool,
    now_ms: u64,
    speakers: &std::collections::BTreeMap<EntityId, BTreeSet<EntityId>>,
    segment_meetings: &BTreeSet<EntityId>,
    release: Option<&BTreeSet<(EntityId, EntityId)>>,
    every: bool,
) -> Result<earshot_store::Applied, SyncProblem> {
    // Rows `names_before` skipped count with the page's (docs/sync-spec.md 16.5 item 14). The
    // names read are the page's own speaker rows' and those the removal rules can rename
    // outside the page (7A.9, "Names").
    let (names_before, skipped_before) = {
        let r = w.read();
        let mut rows = speakers.clone();
        for (meeting, ids) in crate::summary_names::rows_removal_may_rename(&r, page, every)? {
            rows.entry(meeting).or_default().extend(ids);
        }
        (
            crate::summary_names::names_before(&r, &rows)?,
            r.damaged_rows(),
        )
    };
    let after = |g: &mut earshot_store::GuardedTx<'_, '_>| -> Result<(), StoreError> {
        after_page(g, kinds, segment_meetings, &names_before)
    };
    let rules = ApplyRules {
        kinds,
        leased,
        now_ms,
        after: Some(&after),
    };
    let blocked = |m: EntityId, t: EntityId| release.is_some_and(|b| b.contains(&(m, t)));
    let how = if release.is_some() {
        ApplyHow::Releasing(&blocked)
    } else if every {
        ApplyHow::EveryRepair
    } else {
        ApplyHow::Plain
    };
    let mut applied = w.apply_remote(page, &rules, how)?;
    applied.damaged_rows.extend(skipped_before);
    applied.damaged_skipped = applied.damaged_rows.len();
    Ok(applied)
}

/// The `after` closure's function: run last inside a pulled page's transaction (T14.57).
///
/// # Errors
/// Store errors; the page is rolled back then.
pub(crate) fn after_page(
    g: &mut earshot_store::GuardedTx<'_, '_>,
    kinds: SyncKinds,
    segment_meetings: &BTreeSet<EntityId>,
    names_before: &[crate::summary_names::NamesBefore],
) -> Result<(), StoreError> {
    for meeting in segment_meetings {
        crate::word_choices::drop_stale_in(g, *meeting).map_err(|e| match e {
            crate::RuntimeError::Store(e) => e,
            other => StoreError::Corrupt(other.to_string()),
        })?;
    }
    crate::summary_names::names_changed_tx(g, names_before)?;
    // With Dictionary sync on, `settings/vocabulary` is rebuilt from the live word rows in the
    // page's own transaction, so the list never differs from the rows it came from; while a
    // word row does not read the list stays as it is (`Rebuild::Unread`, counted).
    if kinds.dictionary {
        crate::vocabulary::rebuild_tx(g, crate::vocabulary::OverRefused::Keep)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../sync_engine_tests.rs"]
mod tests;
