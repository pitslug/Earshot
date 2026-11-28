//! The one capture session the service may feed at a time.

use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use earshot_core::audio::SampleRate;
use earshot_core::capture::{CaptureSession, DeviceTime, TrackInfo};

use crate::queue_limit;
use crate::source::{AndroidSource, Producer, Shared};

/// Names a capture session to the service: passed to it when it is started, and back with
/// every chunk. Always positive; never reused within a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(i64);

impl SessionId {
    /// The id as the service passes it (a Java `long`).
    #[must_use]
    pub fn from_raw(raw: i64) -> Self {
        Self(raw)
    }

    /// The id as the service is given it.
    #[must_use]
    pub fn raw(self) -> i64 {
        self.0
    }
}

/// Another session is still active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a capture session is already active")
    }
}

impl std::error::Error for Busy {}

#[derive(Debug)]
struct State {
    active: Mutex<Option<Arc<Shared>>>,
    next: AtomicI64,
}

/// Holds at most one active session. The process has one ([`Registry::global`], what the JNI
/// entry points read); tests make their own.
#[derive(Debug, Clone)]
pub struct Registry(Arc<State>);

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(State {
            active: Mutex::new(None),
            next: AtomicI64::new(1),
        }))
    }

    /// The process's registry.
    pub fn global() -> &'static Registry {
        static GLOBAL: OnceLock<Registry> = OnceLock::new();
        GLOBAL.get_or_init(Registry::new)
    }

    fn active(&self) -> MutexGuard<'_, Option<Arc<Shared>>> {
        self.0.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begins a session of one mono mic track at `rate` whose frame 0 is `origin` (monotonic
    /// clock), and returns its source and the id to start the service with. The session stays
    /// active until its source has delivered its end or is dropped.
    ///
    /// # Errors
    /// [`Busy`] while another session is active.
    pub fn begin(
        &self,
        rate: SampleRate,
        origin: DeviceTime,
    ) -> Result<(AndroidSource, SessionId), Busy> {
        let mut active = self.active();
        if active.is_some() {
            return Err(Busy);
        }
        let id = SessionId(self.0.next.fetch_add(1, Ordering::Relaxed));
        let shared = Arc::new(Shared::new(id, queue_limit(rate)));
        *active = Some(Arc::clone(&shared));
        drop(active);
        let session = CaptureSession::new(origin, TrackInfo::new(rate), None);
        Ok((AndroidSource::new(session, shared, self.clone()), id))
    }

    /// The service's side of session `id`, if it is the active one.
    #[must_use]
    pub fn producer(&self, id: SessionId) -> Option<Producer> {
        self.active()
            .as_ref()
            .filter(|s| s.id() == id)
            .map(|s| Producer::new(Arc::clone(s)))
    }

    /// Forgets session `id` if it is the active one.
    pub(crate) fn release(&self, id: SessionId) {
        let mut active = self.active();
        if active.as_ref().is_some_and(|s| s.id() == id) {
            *active = None;
        }
    }
}

/// [`Registry::begin`] on the process's registry.
///
/// # Errors
/// [`Busy`] while another session is active.
pub fn begin(rate: SampleRate, origin: DeviceTime) -> Result<(AndroidSource, SessionId), Busy> {
    Registry::global().begin(rate, origin)
}
