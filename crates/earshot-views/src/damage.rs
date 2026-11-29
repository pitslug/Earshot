//! Damaged items (T14.65, docs/sync-spec.md 17.1 to 17.7): the scans behind the one banner,
//! Details and Repair from sync, shared by both apps (T10.8e2; moved from the desktop).
//!
//! Every scan of an app's store runs through its one [`Scans`], so two never overlap. A report
//! that meets damaged rows asks [`Scans::request`], which starts a scan only when its count is
//! above the last scan's figure for that scope: at once when none ran in the last
//! [`SCAN_DEBOUNCE`], else once when that time is up; a request during a scan runs one more after
//! it. The scan itself reports nothing, so it never starts another. Counts only: nothing here
//! names a damaged row.
//!
//! Each app builds and owns its [`Scans`] (nothing here is process-wide), gives it its own event
//! type (`E`, made from a [`DamageState`]) and turns a [`DamageError`] into its own IPC error and
//! copy.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use earshot_core::identity::EntityId;
use earshot_runtime::Services;
use earshot_runtime::damaged::{self, DamagedItems};
use earshot_runtime::sync::{RepairStart, SyncHost, SyncProblem, TickDamage};
use earshot_store::DamageCounts;
use serde::{Deserialize, Serialize};
use specta::Type;

/// The shortest time between two scans a report starts (30 s, a judgement): reports that come
/// in a burst run one scan.
pub const SCAN_DEBOUNCE: Duration = Duration::from_secs(30);

/// The IPC kind of a refusal a damaged row causes.
pub const DAMAGED_KIND: &str = "damaged";

/// Why a damage command could not be answered; each app gives it its own error and copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageError {
    /// The store could not be read or written, or a scan could not start.
    Internal,
    /// Repair pressed while one runs.
    Busy,
    /// Repair pressed with sync off or never set up.
    SyncOff,
    /// The sync view could not be read (a store or vault failure).
    Sync(SyncProblem),
}

// ---- the scans ----

/// Which figure of the last scan a report is compared with (docs/sync-spec.md 17.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Every damaged row (a sync tick, a refusal).
    Total,
    /// People plus saved voice data (Remove, Forget voice, Forget my voice).
    PeopleAndVoice,
    /// People (the People page's list).
    People,
    /// Meetings and folders (the meeting list).
    MeetingsAndFolders,
    /// Damaged meeting, line and summary rows (a search, which counts all three).
    Search,
    /// Damaged parts of one meeting (a meeting page that could not be read).
    Meeting(EntityId),
}

/// The last scan's figures, kept in memory (never stored): the record's six counts, and per
/// table and per meeting what a search or a meeting page compares with.
#[derive(Debug, Clone, Default)]
pub struct Figures {
    counts: DamageCounts,
    /// Damaged rows of the tables a search reads: meetings, lines and summaries.
    search: u64,
    by_meeting: BTreeMap<EntityId, u64>,
    /// Meeting figures are known only after a scan of this run (17.2: the start-up scan
    /// refills them).
    scanned: bool,
}

impl Figures {
    fn of(&self, scope: Scope) -> u64 {
        let c = &self.counts;
        match scope {
            Scope::Total => c.total(),
            Scope::PeopleAndVoice => c.people.saturating_add(c.voice),
            Scope::People => c.people,
            Scope::MeetingsAndFolders => c.meetings.saturating_add(c.folders),
            Scope::Search => self.search,
            Scope::Meeting(m) => self.by_meeting.get(&m).copied().unwrap_or(0),
        }
    }
}

/// When the next scan starts (the gate's answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Now.
    Now,
    /// At this time on the gate's clock.
    At(Duration),
    /// Not for this request: one runs, or one is already due.
    None,
}

/// The scan gate (pure, clock-free): no two scans overlap; a scan starts at once when none
/// started in the last [`SCAN_DEBOUNCE`], else once when that time is up; a request during a
/// scan runs one more after it.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    running: bool,
    again: bool,
    /// The scan asked for during the running one must run as soon as it ends, not after the
    /// debounce: a forced scan (Details, the end of a Repair, the start-up scan) waits only for
    /// the one running (docs/sync-spec.md 17.7).
    again_forced: bool,
    last_start: Option<Duration>,
    due: Option<Duration>,
}

impl Gate {
    /// A report asks for a scan at `now`.
    pub fn request(&mut self, now: Duration) -> Start {
        if self.running {
            self.again = true;
            return Start::None;
        }
        if self.due.is_some() {
            return Start::None;
        }
        match self.last_start {
            Some(last) if now.saturating_sub(last) < SCAN_DEBOUNCE => {
                let at = last + SCAN_DEBOUNCE;
                self.due = Some(at);
                Start::At(at)
            }
            _ => self.begin(now),
        }
    }

    /// A scan that must run now (Details, the end of a Repair, the start-up scan): it waits
    /// only for one running, never for the debounce.
    pub fn force(&mut self, now: Duration) -> Start {
        if self.running {
            self.again = true;
            self.again_forced = true;
            return Start::None;
        }
        // It starts in place of any due request, whose sleeper then finds it stale.
        self.due = None;
        self.begin(now)
    }

    /// The time `at` a request waited for has come. A due that was taken over meanwhile (a
    /// forced scan started in its place) is stale and starts nothing.
    pub fn due(&mut self, at: Duration, now: Duration) -> Start {
        if self.due != Some(at) {
            return Start::None;
        }
        self.due = None;
        if self.running {
            self.again = true;
            return Start::None;
        }
        self.begin(now)
    }

    /// A scan ended at `now`.
    pub fn finished(&mut self, now: Duration) -> Start {
        self.running = false;
        let forced = std::mem::take(&mut self.again_forced);
        if !std::mem::take(&mut self.again) {
            return Start::None;
        }
        if forced {
            self.due = None;
            self.begin(now)
        } else {
            self.request(now)
        }
    }

    /// The scan just begun could not be started (no thread): nothing runs, and the one more
    /// asked for meanwhile is given up with it. Returns whether one more had been asked for. A
    /// due request is kept: its own sleeper starts it.
    fn not_started(&mut self) -> bool {
        self.running = false;
        self.again_forced = false;
        std::mem::take(&mut self.again)
    }

    /// The sleeper for the due request `at` could not be started: that request is dropped, and
    /// nothing else (a scan running meanwhile keeps the gate).
    fn due_not_started(&mut self, at: Duration) {
        if self.due == Some(at) {
            self.due = None;
        }
    }

    fn begin(&mut self, now: Duration) -> Start {
        self.running = true;
        self.last_start = Some(now);
        Start::Now
    }

    /// Whether one more scan is asked for (tests).
    #[cfg(test)]
    #[must_use]
    pub fn again_for_test(&self) -> bool {
        self.again
    }

    /// Whether a scan runs (tests; the desktop's tests too, so not `cfg(test)`: no shipped code
    /// names a `*_for_test` method of this module, pinned by the runtime's
    /// `damage_scan_tests`).
    #[doc(hidden)]
    #[must_use]
    pub fn running_for_test(&self) -> bool {
        self.running
    }
}

/// Runs a job off the caller's thread (a thread in the app; tests may hold the jobs); `false`
/// when it could not be started.
pub type Spawn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> bool + Send + Sync>;

/// The clock the gate reads (monotonic).
pub type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

/// Told after every scan and Repair step what the banner and Repair show, as the app's own
/// event `E`.
pub type DamageSink<E> = Arc<dyn Fn(E) + Send + Sync>;

/// What the banner and Repair show, after every scan and Repair step; each app turns it into
/// its own event (`E: From<DamageState>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageState {
    /// The banner shows.
    pub shown: bool,
    /// Where a Repair is.
    pub repair: RepairView,
}

struct State {
    gate: Gate,
    figures: Figures,
    /// Scans finished so far (Details waits for one that started after it asked).
    finished: u64,
    /// Scans started so far.
    started: u64,
    /// What the last scan found since a Repair ended (`Done`): set by the closing scan and
    /// replaced by every later scan, so it never outlives the figures; cleared by a new Repair.
    repair_left: Option<DamageCounts>,
    /// A Repair ended once this many scans had started: only a scan started after it closes it.
    closing_after: Option<u64>,
    /// The last scan failed (a store error): Details says it could not read.
    failed: bool,
}

/// Every scan of an app's store (module docs), its events told as the app's own `E`.
pub struct Scans<E> {
    services: Services,
    state: Mutex<State>,
    done: Condvar,
    clock: Clock,
    spawn: Spawn,
    sink: DamageSink<E>,
    me: Weak<Scans<E>>,
}

impl<E: From<DamageState> + 'static> Scans<E> {
    /// Scans over `services`, the gate on `clock`, jobs run by `spawn`, events to `sink`. The
    /// figures start from the stored record's counts.
    pub fn new(services: Services, clock: Clock, spawn: Spawn, sink: DamageSink<E>) -> Arc<Self> {
        let counts = damaged::stored(&services)
            .map(|s| s.items.found)
            .unwrap_or_default();
        Arc::new_cyclic(|me| Self {
            services,
            state: Mutex::new(State {
                gate: Gate::default(),
                figures: Figures {
                    counts,
                    ..Figures::default()
                },
                finished: 0,
                started: 0,
                repair_left: None,
                closing_after: None,
                failed: false,
            }),
            done: Condvar::new(),
            clock,
            spawn,
            sink,
            me: me.clone(),
        })
    }

    /// Scans for the app: a thread per job, the process's monotonic clock.
    pub fn for_app(services: Services, sink: DamageSink<E>) -> Arc<Self> {
        let origin = Instant::now();
        Self::new(
            services,
            Arc::new(move || origin.elapsed()),
            Arc::new(|job| {
                std::thread::Builder::new()
                    .name("earshot-damage-scan".into())
                    .spawn(job)
                    .is_ok()
            }),
            sink,
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A report's count for `scope`: a scan is requested only when it is above the last
    /// scan's figure for that scope (docs/sync-spec.md 17.3).
    pub fn request(&self, scope: Scope, count: u64) {
        let start = {
            let mut s = self.lock();
            let figure = match scope {
                // Before this run's first scan a meeting's figure is unknown: the start-up
                // scan refills it, and a report meanwhile asks.
                Scope::Meeting(_) | Scope::Search if !s.figures.scanned => 0,
                _ => s.figures.of(scope),
            };
            if count <= figure {
                return;
            }
            let now = (self.clock)();
            s.gate.request(now)
        };
        self.act(start);
    }

    /// A scan now, unless one runs (then one more after it): the start-up scan.
    pub fn scan_soon(&self) {
        let start = {
            let mut s = self.lock();
            let now = (self.clock)();
            s.gate.force(now)
        };
        self.act(start);
    }

    /// What a sync tick said: its damaged rows are a report against the total; the end of a
    /// Repair starts the closing scan; a Repair still running tells the window where it is.
    ///
    /// It runs on the sync thread every tick, so it reads only the store (never Credential
    /// Manager or the sync host's locks).
    pub fn heard_tick(&self, tick: &TickDamage) {
        if tick.repair_ended {
            let start = {
                let mut s = self.lock();
                // A scan already running started before the end: the closing one starts after.
                s.closing_after = Some(s.started);
                let now = (self.clock)();
                s.gate.force(now)
            };
            self.act(start);
            return;
        }
        self.request(
            Scope::Total,
            u64::try_from(tick.damaged).unwrap_or(u64::MAX),
        );
        if earshot_runtime::sync::repair_step(&self.services)
            .ok()
            .flatten()
            .is_some()
        {
            let shown = damaged::stored(&self.services).is_ok_and(|s| s.items.shown());
            (self.sink)(E::from(DamageState {
                shown,
                repair: self.repair_view_without_host(),
            }));
        }
    }

    /// A scan that started after this call, run now unless one runs (then right after it),
    /// waited for: Details opening (docs/sync-spec.md 17.3). Returns its figures.
    ///
    /// # Errors
    /// [`DamageError::Internal`] when the scan could not read the store.
    pub fn scan_and_wait(&self) -> Result<Figures, DamageError> {
        let (start, target) = {
            let mut s = self.lock();
            let now = (self.clock)();
            let start = s.gate.force(now);
            // The scan that serves this call is the next one to start: now, or right after the
            // one running (`again`).
            let target = s.started + 1;
            (start, target)
        };
        self.act(start);
        let mut s = self.lock();
        while s.finished < target {
            s = self.done.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        if s.failed {
            return Err(DamageError::Internal);
        }
        Ok(s.figures.clone())
    }

    /// A new Repair started: forget what the last one left.
    pub fn repair_started(&self) {
        self.lock().repair_left = None;
    }

    fn act(&self, start: Start) {
        match start {
            Start::None => {}
            Start::Now => {
                let number = {
                    let mut s = self.lock();
                    s.started += 1;
                    s.started
                };
                let spawned = self
                    .me
                    .upgrade()
                    .is_some_and(|me| (self.spawn)(Box::new(move || me.run(number))));
                if !spawned {
                    // No thread: the scan counts as finished and failed, and so does the one more
                    // a forced request asked for meanwhile (given up with it), so every waiter
                    // whose scan will not run returns `internal`, and the next request can start
                    // one.
                    let mut s = self.lock();
                    if s.gate.not_started() {
                        s.started += 1;
                    }
                    s.failed = true;
                    s.finished = s.started;
                    self.done.notify_all();
                }
            }
            Start::At(at) => {
                if let Some(me) = self.me.upgrade() {
                    let spawned = (self.spawn)(Box::new(move || {
                        let wait = at.saturating_sub((me.clock)());
                        if !wait.is_zero() {
                            std::thread::sleep(wait);
                        }
                        let start = {
                            let mut s = me.lock();
                            let now = (me.clock)();
                            s.gate.due(at, now)
                        };
                        me.act(start);
                    }));
                    if !spawned {
                        self.lock().gate.due_not_started(at);
                    }
                }
            }
        }
    }

    /// One scan: reads the store, stores the record, keeps the figures, tells the window.
    fn run(&self, number: u64) {
        let scanned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let scan = damaged::scan(&self.services).ok()?;
            let items = damaged::record_scan(&self.services, scan.counts()).ok()?;
            Some((scan, items))
        }))
        .ok()
        .flatten();
        let (start, event) = {
            let mut s = self.lock();
            let mut event = None;
            match &scanned {
                Some((scan, items)) => {
                    s.failed = false;
                    s.figures = Figures {
                        counts: scan.counts(),
                        search: scan
                            .in_table("meeting")
                            .saturating_add(scan.in_table("segment"))
                            .saturating_add(scan.in_table("summary")),
                        by_meeting: scan
                            .meetings()
                            .map(|(m, n)| (EntityId::from_bytes(m), n))
                            .collect(),
                        scanned: true,
                    };
                    let closes = s.closing_after.is_some_and(|after| number > after);
                    if closes {
                        s.closing_after = None;
                    }
                    // Done follows every later scan while it finds no more than the Repair left;
                    // new damage (more in any kind) is not the Repair's result, so Done ends.
                    let found = scan.counts();
                    s.repair_left = match s.repair_left {
                        _ if closes => Some(found),
                        Some(left) if !found.more_in_any_kind_than(&left) => Some(found),
                        _ => None,
                    };
                    event = Some(items.shown());
                }
                None => s.failed = true,
            }
            s.finished += 1;
            let now = (self.clock)();
            let start = s.gate.finished(now);
            self.done.notify_all();
            (start, event)
        };
        if let Some(shown) = event {
            (self.sink)(E::from(DamageState {
                shown,
                repair: self.repair_view_without_host(),
            }));
        }
        self.act(start);
    }

    /// Where a Repair is, for the window.
    #[must_use]
    pub fn repair_view(&self, sync: &SyncHost) -> RepairView {
        let stopped = crate::sync::view(&self.services, sync).is_ok_and(|v| v.stopped);
        self.repair_view_with(stopped)
    }

    fn repair_view_without_host(&self) -> RepairView {
        let stopped = earshot_runtime::sync::sync_status(&self.services.store()).is_ok_and(|s| {
            s.problem
                .is_some_and(earshot_runtime::sync::SyncProblem::stops)
        });
        self.repair_view_with(stopped)
    }

    fn repair_view_with(&self, stopped: bool) -> RepairView {
        match earshot_runtime::sync::repair_progress(&self.services) {
            Ok(Some(_)) if stopped => RepairView::Stopped,
            Ok(Some(p)) => RepairView::Reading {
                percent: earshot_runtime::sync::repair_percent(p.pull_seq, p.seen_seq),
            },
            _ => match self.lock().repair_left {
                Some(left) => RepairView::Done {
                    left: DamageCountsView::of(left),
                },
                None => RepairView::Idle,
            },
        }
    }

    /// The gate's state (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn gate_for_test(&self) -> Gate {
        self.lock().gate.clone()
    }

    /// Scans started so far (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn started_for_test(&self) -> u64 {
        self.lock().started
    }

    /// The figures now (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn figures_for_test(&self) -> Figures {
        self.lock().figures.clone()
    }
}

impl Figures {
    /// The figure for `scope` (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn of_for_test(&self, scope: Scope) -> u64 {
        self.of(scope)
    }
}

// ---- what the window sees ----

/// Damaged rows by kind, for the window: counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DamageCountsView {
    /// Meetings that can't be opened.
    pub meetings: u32,
    /// Parts of meetings (lines, speakers, tracks, notes, summaries, summary requests).
    pub parts: u32,
    /// People.
    pub people: u32,
    /// Saved voice data (voiceprints, voice samples).
    pub voice: u32,
    /// Folders.
    pub folders: u32,
    /// Dictionary words.
    pub words: u32,
}

impl DamageCountsView {
    /// The view of `c`, each count capped at `u32::MAX`.
    #[must_use]
    pub fn of(c: DamageCounts) -> Self {
        let n = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
        Self {
            meetings: n(c.meetings),
            parts: n(c.parts),
            people: n(c.people),
            voice: n(c.voice),
            folders: n(c.folders),
            words: n(c.words),
        }
    }
}

/// The damaged kinds whose own sync switch is off, so Repair cannot fix them
/// (`kind_off_voice`, `kind_off_words`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct KindsOff {
    /// Saved voice data is damaged and voiceprint sync is off.
    pub voice: bool,
    /// Dictionary words are damaged and Dictionary sync is off.
    pub words: bool,
}

/// Where a Repair from sync is (docs/sync-spec.md 17.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RepairView {
    /// None runs and none ended in this run of the app.
    Idle,
    /// Reading everything from the sync server again; the percentage once known (at most 99).
    Reading {
        /// `pull_seq * 100 / seen_seq`, at most 99; `None` while `seen_seq` is 0.
        percent: Option<u8>,
    },
    /// Waiting because sync has stopped on a problem.
    Stopped,
    /// Ended: what the closing scan left.
    Done {
        /// What is still damaged.
        left: DamageCountsView,
    },
}

/// What Details shows (docs/sync-spec.md 17.7). Counts and flags only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DamagedView {
    /// What the scan Details ran found, by kind.
    pub counts: DamageCountsView,
    /// Damaged kinds whose own sync switch is off.
    pub kinds_off: KindsOff,
    /// Sync is set up and on, so Repair is offered.
    pub sync_repairs: bool,
    /// Where a Repair is.
    pub repair: RepairView,
}

/// Details' view: a scan through [`Scans`] (waiting for one running), then the switches and
/// where a Repair is.
///
/// # Errors
/// [`DamageError::Internal`] when the store cannot be read; [`DamageError::Sync`] when the sync
/// view cannot.
pub fn details<E: From<DamageState> + 'static>(
    scans: &Scans<E>,
    sync: &SyncHost,
) -> Result<DamagedView, DamageError> {
    let figures = scans.scan_and_wait()?;
    let v = crate::sync::view(&scans.services, sync).map_err(DamageError::Sync)?;
    let c = figures.counts;
    Ok(DamagedView {
        counts: DamageCountsView::of(c),
        kinds_off: KindsOff {
            voice: c.voice > 0 && !v.voiceprints,
            words: c.words > 0 && !v.dictionary,
        },
        sync_repairs: v.set_up && v.on,
        repair: scans.repair_view(sync),
    })
}

/// Starts a Repair from sync (the runtime's `start_repair`, which needs sync on), then runs
/// `tick`, the app's own way of asking its sync thread for a tick (the desktop starts or nudges
/// it; the phone only nudges a running one, because its screen lifecycle alone starts it).
///
/// # Errors
/// [`DamageError::SyncOff`] with sync off or never set up; [`DamageError::Busy`] while a Repair
/// runs; [`DamageError::Sync`] or [`DamageError::Internal`] when the store cannot be read.
pub fn repair<E: From<DamageState> + 'static>(
    scans: &Scans<E>,
    sync: &SyncHost,
    tick: impl FnOnce(&Services),
) -> Result<(), DamageError> {
    let services = &scans.services;
    let v = crate::sync::view(services, sync).map_err(DamageError::Sync)?;
    if !(v.set_up && v.on) {
        return Err(DamageError::SyncOff);
    }
    match earshot_runtime::sync::start_repair(services).map_err(|_| DamageError::Internal)? {
        RepairStart::AlreadyRunning => Err(DamageError::Busy),
        RepairStart::SyncOff => Err(DamageError::SyncOff),
        RepairStart::Started => {
            scans.repair_started();
            tick(services);
            Ok(())
        }
    }
}

/// Whether the banner shows (the record; no scan). An unreadable record counts as nothing
/// found and starts a scan.
///
/// # Errors
/// [`DamageError::Internal`] when the store cannot be read.
pub fn banner<E: From<DamageState> + 'static>(scans: &Scans<E>) -> Result<bool, DamageError> {
    let stored = damaged::stored(&scans.services).map_err(|_| DamageError::Internal)?;
    if stored.unreadable {
        scans.scan_soon();
    }
    Ok(stored.items.shown())
}

/// Dismisses the banner until a scan finds more.
///
/// # Errors
/// [`DamageError::Internal`] when the store cannot be written.
pub fn dismiss<E>(scans: &Scans<E>) -> Result<DamagedItems, DamageError> {
    damaged::dismiss(&scans.services).map_err(|_| DamageError::Internal)
}

#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;
