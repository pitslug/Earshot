//! The queue between the service and the consumer and both its sides. Stamping and the queue's
//! drop rule are the shared ones in `earshot_core::capture` ([`PacketStamper`], [`QueueCap`]).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use earshot_core::audio::{Sample, i16_to_f32};
use earshot_core::capture::{
    Admission, AudioSource, CaptureSession, CaptureSink, DeviceTime, Discontinuity,
    DiscontinuityKind, EndOfStream, EndReason, PacketStamper, Placed, QueueCap, SourceStatus,
    TrackId,
};

use crate::registry::{Registry, SessionId};
use crate::{CaptureError, first_audio_overdue};

/// One chunk as the service sent it, converted to samples.
#[derive(Debug)]
struct Chunk {
    /// Device time of its first frame; `None` when the service could not stamp it.
    time: Option<DeviceTime>,
    /// The clock when the chunk arrived: a stamp past it cannot be real (the horizon).
    horizon: Option<DeviceTime>,
    samples: Vec<Sample>,
    /// Chunks were dropped right before this one (the queue was full).
    after_loss: bool,
}

#[derive(Debug, Default)]
struct Inner {
    queue: Vec<Chunk>,
    /// Samples in `queue`.
    queued: u64,
    /// The shared drop rule.
    cap: QueueCap,
    /// No more chunks are taken: the source stopped or was dropped, or the service failed.
    closed: bool,
    /// What the service reported, the first time.
    failure: Option<CaptureError>,
    /// A chunk arrived while the session was open (the first-audio deadline is met).
    heard: bool,
}

/// The state one session's two sides share. The lock is held only to push or take chunks.
#[derive(Debug)]
pub(crate) struct Shared {
    id: SessionId,
    /// Most samples queued at once.
    limit: u64,
    inner: Mutex<Inner>,
}

impl Shared {
    pub(crate) fn new(id: SessionId, limit: u64) -> Self {
        Self {
            id,
            limit,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub(crate) fn id(&self) -> SessionId {
        self.id
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the queue: no chunk or failure is taken after this.
    fn close(&self) {
        self.lock().closed = true;
    }
}

/// The service's side of a session: what the JNI entry points call on the audio thread. Never
/// waits for the consumer (the queue's lock is held only to push).
#[derive(Debug, Clone)]
pub struct Producer {
    shared: Arc<Shared>,
}

impl Producer {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }

    /// The session this producer feeds.
    #[must_use]
    pub fn id(&self) -> SessionId {
        self.shared.id
    }

    /// Queues one chunk of PCM16 mono frames whose first frame was captured at `time_nanos` on
    /// the monotonic clock (negative: no timestamp, see [`NO_TIMESTAMP`](crate::NO_TIMESTAMP)).
    /// `horizon` is the clock read when the chunk arrived (the JNI entry reads it): a stamp later
    /// than it is treated as no timestamp, so one bad stamp cannot move the rest of the meeting.
    /// Returns whether it was kept: an empty chunk, a chunk after the session closed and a chunk
    /// past the queue's cap are dropped (see [`crate::QUEUE_CAP`]).
    pub fn chunk(&self, pcm: &[i16], time_nanos: i64, horizon: Option<DeviceTime>) -> bool {
        if pcm.is_empty() {
            return false;
        }
        // Convert before taking the lock, so the consumer never waits on it.
        let samples: Vec<Sample> = pcm.iter().copied().map(i16_to_f32).collect();
        let time = u64::try_from(time_nanos).ok().map(DeviceTime::from_nanos);
        let n = samples.len() as u64;
        let limit = self.shared.limit;
        let mut inner = self.shared.lock();
        if inner.closed {
            return false;
        }
        inner.heard = true;
        let queued = inner.queued;
        let after_loss = match inner.cap.admit(queued, n, limit) {
            Admission::Drop => return false,
            Admission::Keep => false,
            Admission::KeepAfterLoss => true,
        };
        inner.queued += n;
        inner.queue.push(Chunk {
            time,
            horizon,
            samples,
            after_loss,
        });
        true
    }

    /// The service stopped capturing on its own with failure `code` (the service's `FAIL_*`
    /// constants). Ignored once the session is closed (after a stop, a drop or an earlier
    /// failure): only the first reason counts, and a service ending after the stop asked it to
    /// is no failure.
    pub fn failed(&self, code: i32) {
        let mut inner = self.shared.lock();
        if !inner.closed {
            inner.closed = true;
            inner.failure = Some(CaptureError::from_code(code));
        }
    }
}

type Stopper = Box<dyn FnOnce() + Send>;

/// Readings of a monotonic clock, for the first-audio deadline (a seam: tests pass a hand clock).
pub type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

/// The consumer's side of a session: an [`AudioSource`] with one mono mic track (crate docs).
///
/// [`stop`](AudioSource::stop) closes the queue at once (a chunk the service sends afterwards is
/// dropped whole; one queued before is delivered whole) and runs the stopper, which tells the
/// service to stop this session; the next pump delivers what was queued and the end. Dropping
/// the source does the same and ends the session.
pub struct AndroidSource {
    session: CaptureSession,
    shared: Arc<Shared>,
    registry: Registry,
    stamper: PacketStamper,
    /// Called once, on the first stop or on drop.
    stopper: Option<Stopper>,
    /// A loss marker waiting for the next kept frames (the chunk it came with was trimmed away).
    pending_loss: bool,
    /// The failure was returned by a pump.
    reported: bool,
    ended: bool,
    clock: Clock,
    /// When the start was confirmed ([AndroidSource::arm_first_audio]); no deadline before.
    armed_at: Option<Duration>,
}

impl fmt::Debug for AndroidSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AndroidSource")
            .field("session", &self.session)
            .field("id", &self.shared.id)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl AndroidSource {
    pub(crate) fn new(session: CaptureSession, shared: Arc<Shared>, registry: Registry) -> Self {
        let stamper = PacketStamper::new(session.mic.rate, session.origin);
        Self {
            session,
            shared,
            registry,
            stamper,
            stopper: None,
            pending_loss: false,
            reported: false,
            ended: false,
            clock: system_clock(),
            armed_at: None,
        }
    }

    /// The same source reading clock for its first-audio deadline.
    #[must_use]
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The service's start was confirmed: from now on a pump that finds no chunk heard after
    /// [crate::FIRST_AUDIO_DEADLINE] ends the session with [CaptureError::NoAudio].
    pub fn arm_first_audio(&mut self) {
        self.armed_at = Some((self.clock)());
    }

    /// The same source calling `stopper` once, on the first [`stop`](AudioSource::stop) or on
    /// drop, to tell the service to stop this session. It must not wait for the service (a stop
    /// may come from any thread, the main thread included).
    #[must_use]
    pub fn with_stopper(mut self, stopper: impl FnOnce() + Send + 'static) -> Self {
        self.stopper = Some(Box::new(stopper));
        self
    }

    /// The session's id (what the service was started with).
    #[must_use]
    pub fn id(&self) -> SessionId {
        self.shared.id
    }

    fn run_stopper(&mut self) {
        if let Some(stop) = self.stopper.take() {
            stop();
        }
    }
}

impl AudioSource for AndroidSource {
    type Error = CaptureError;

    fn session(&self) -> &CaptureSession {
        &self.session
    }

    fn pump(&mut self, sink: &mut dyn CaptureSink) -> Result<SourceStatus, CaptureError> {
        if self.ended {
            return Ok(SourceStatus::Ended);
        }
        // Take everything queued and the state it was queued under in one short lock.
        let (chunks, mut closed, mut failure, heard) = {
            let mut inner = self.shared.lock();
            inner.queued = 0;
            (
                std::mem::take(&mut inner.queue),
                inner.closed,
                inner.failure,
                inner.heard,
            )
        };
        if !closed && first_audio_overdue(self.armed_at, (self.clock)(), heard) {
            // Decided again under the lock: a stop or failure that got there first wins, and a
            // chunk that landed since the queue was taken meets the deadline (it is delivered
            // by the next pump).
            let mut inner = self.shared.lock();
            let no_audio = !inner.closed && !inner.heard;
            if no_audio {
                inner.closed = true;
                inner.failure = Some(CaptureError::NoAudio);
            }
            closed = inner.closed;
            failure = inner.failure;
            drop(inner);
            if no_audio {
                // Rust decided this, so the service must hear it: stop it, or its session would
                // keep the next start refused as busy.
                self.run_stopper();
            }
        }
        let mut delivered = false;
        for chunk in chunks {
            let lost = self.pending_loss || chunk.after_loss;
            self.stamper.set_horizon(chunk.horizon);
            let Some(Placed { at, trim, .. }) =
                self.stamper.place(chunk.time, chunk.samples.len() as u64)
            else {
                self.pending_loss = lost;
                continue;
            };
            self.pending_loss = false;
            if lost {
                sink.discontinuity(
                    TrackId::Mic,
                    Discontinuity {
                        at,
                        kind: DiscontinuityKind::DataLost,
                    },
                );
            }
            sink.frames(TrackId::Mic, &chunk.samples[trim as usize..], at);
            delivered = true;
        }
        if !closed {
            return Ok(if delivered {
                SourceStatus::Delivered
            } else {
                SourceStatus::Idle
            });
        }
        if let Some(failure) = failure
            && !self.reported
        {
            self.reported = true;
            return Err(failure);
        }
        self.ended = true;
        sink.end(EndOfStream {
            at: self.stamper.end_or_origin(),
            reason: if failure.is_some() {
                EndReason::Failed
            } else {
                EndReason::Stopped
            },
        });
        self.registry.release(self.shared.id);
        Ok(SourceStatus::Ended)
    }

    fn stop(&mut self) {
        self.shared.close();
        self.run_stopper();
    }
}

impl Drop for AndroidSource {
    fn drop(&mut self) {
        self.shared.close();
        self.registry.release(self.shared.id);
        self.run_stopper();
    }
}

/// The process's monotonic clock as elapsed time since its first reading.
fn system_clock() -> Clock {
    let epoch = Instant::now();
    Arc::new(move || epoch.elapsed())
}
