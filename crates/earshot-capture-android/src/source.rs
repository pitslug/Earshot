//! The queue between the service and the consumer, both its sides, and the stamping rules.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use earshot_core::audio::{Sample, SampleRate, i16_to_f32};
use earshot_core::capture::{
    AudioSource, CaptureSession, CaptureSink, DeviceTime, Discontinuity, DiscontinuityKind,
    EndOfStream, EndReason, SourceStatus, TrackId,
};

use crate::CaptureError;
use crate::registry::{Registry, SessionId};

/// One chunk as the service sent it, converted to samples.
#[derive(Debug)]
struct Chunk {
    /// Device time of its first frame; `None` when the service could not stamp it.
    time: Option<DeviceTime>,
    samples: Vec<Sample>,
    /// Chunks were dropped right before this one (the queue was full).
    after_loss: bool,
}

#[derive(Debug, Default)]
struct Inner {
    queue: Vec<Chunk>,
    /// Samples in `queue`.
    queued: u64,
    /// Chunks are being dropped until the queue has drained to half the limit.
    dropping: bool,
    /// No more chunks are taken: the source stopped or was dropped, or the service failed.
    closed: bool,
    /// What the service reported, the first time.
    failure: Option<CaptureError>,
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
    /// Returns whether it was kept: an empty chunk, a chunk after the session closed and a chunk
    /// past the queue's cap are dropped (see [`crate::QUEUE_CAP`]).
    pub fn chunk(&self, pcm: &[i16], time_nanos: i64) -> bool {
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
        let mut after_loss = false;
        if inner.dropping {
            if inner.queued + n > limit / 2 {
                return false;
            }
            inner.dropping = false;
            after_loss = true;
        } else if inner.queued + n > limit {
            inner.dropping = true;
            return false;
        }
        inner.queued += n;
        inner.queue.push(Chunk {
            time,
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

/// Where the frames of each chunk go: the WASAPI live emitter's rules (crate docs).
#[derive(Debug)]
struct Placer {
    rate: SampleRate,
    origin: DeviceTime,
    /// Until the first kept frame: frames stamped before the origin are trimmed.
    anchor: Option<DeviceTime>,
    /// Start and end of the last delivered frames.
    last: Option<(DeviceTime, DeviceTime)>,
}

impl Placer {
    fn new(rate: SampleRate, origin: DeviceTime) -> Self {
        Self {
            rate,
            origin,
            anchor: Some(origin),
            last: None,
        }
    }

    fn end(&self) -> DeviceTime {
        self.last.map_or(self.origin, |(_, end)| end)
    }

    /// The device time of a chunk of `frames` stamped `time`, and how many leading frames to
    /// drop; `None` when every frame predates the origin.
    fn place(&mut self, time: Option<DeviceTime>, frames: u64) -> Option<(DeviceTime, u64)> {
        let mut ts = time.unwrap_or_else(|| self.end());
        let mut trim = 0;
        if let Some(anchor) = self.anchor
            && ts < anchor
        {
            trim = DeviceTime::frames_in_ticks(anchor.ticks() - ts.ticks(), self.rate);
            if trim >= frames {
                return None;
            }
            ts = ts.after_frames(trim, self.rate).max(anchor);
        }
        // A chunk starting at or before the previous one's start has no usable timestamp; one
        // starting inside the previous chunk keeps its stamp and every frame (jitter).
        if let Some((start, end)) = self.last
            && ts <= start
        {
            ts = end;
        }
        self.last = Some((ts, ts.after_frames(frames - trim, self.rate)));
        self.anchor = None;
        Some((ts, trim))
    }
}

type Stopper = Box<dyn FnOnce() + Send>;

/// The consumer's side of a session: an [`AudioSource`] with one mono mic track (crate docs).
///
/// [`stop`](AudioSource::stop) closes the queue at once (a chunk the service sends afterwards is
/// dropped whole; one queued before is delivered whole) and runs the stopper, which tells the
/// service to stop; the next pump delivers what was queued and the end. Dropping the source
/// does the same and ends the session.
pub struct AndroidSource {
    session: CaptureSession,
    shared: Arc<Shared>,
    registry: Registry,
    placer: Placer,
    /// Called once, on the first stop or on drop.
    stopper: Option<Stopper>,
    /// A loss marker waiting for the next kept frames (the chunk it came with was trimmed away).
    pending_loss: bool,
    /// The failure was returned by a pump.
    reported: bool,
    ended: bool,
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
        let placer = Placer::new(session.mic.rate, session.origin);
        Self {
            session,
            shared,
            registry,
            placer,
            stopper: None,
            pending_loss: false,
            reported: false,
            ended: false,
        }
    }

    /// The same source calling `stopper` once, on the first [`stop`](AudioSource::stop) or on
    /// drop, to tell the service to stop. It must not wait for the service (a stop may come
    /// from any thread, the main thread included).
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
        let (chunks, closed, failure) = {
            let mut inner = self.shared.lock();
            inner.queued = 0;
            (
                std::mem::take(&mut inner.queue),
                inner.closed,
                inner.failure,
            )
        };
        let mut delivered = false;
        for chunk in chunks {
            let lost = self.pending_loss || chunk.after_loss;
            let Some((ts, trim)) = self.placer.place(chunk.time, chunk.samples.len() as u64) else {
                self.pending_loss = lost;
                continue;
            };
            self.pending_loss = false;
            if lost {
                sink.discontinuity(
                    TrackId::Mic,
                    Discontinuity {
                        at: ts,
                        kind: DiscontinuityKind::DataLost,
                    },
                );
            }
            sink.frames(TrackId::Mic, &chunk.samples[trim as usize..], ts);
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
            at: self.placer.end(),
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
