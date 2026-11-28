//! Microphone capture on Android (T10.3, PLAN D7) as the core [`AudioSource`].
//!
//! The Kotlin foreground service (`CaptureService.kt` in the app's Gradle project) reads PCM16
//! mono from `AudioRecord` on its own thread and hands each chunk to a JNI native method on the
//! service class ([`android`], Android only). The native method copies the chunk into Rust-owned
//! memory, queues it and returns: it never waits for the consumer. PCM never goes through Tauri's
//! plugin IPC or JSON.
//!
//! - [`Registry`] / [`begin`]: at most one capture session at a time, named by a [`SessionId`]
//!   the service is started with. A chunk naming any other id (a stale service) reaches nothing.
//! - [`Producer`]: the service's side of a session (what the JNI entry points call).
//! - [`AndroidSource`]: the consumer's side, an [`AudioSource`] with one mono mic track.
//!
//! The source keeps the contracts of the WASAPI live source (`earshot-capture-wasapi`'s `live`
//! module) and uses the same stamping and drop rules (`earshot_core::capture::PacketStamper` and
//! `QueueCap`), so the pipeline cannot tell them apart:
//! - frames are delivered at the recorder's rate, one `f32` sample per frame (mono), converted
//!   from PCM16 with [`earshot_core::audio::i16_to_f32`];
//! - timestamps are [`DeviceTime`] from the monotonic clock's nanoseconds (`System.nanoTime()` /
//!   `AudioTimestamp.TIMEBASE_MONOTONIC` on the Kotlin side, `CLOCK_MONOTONIC` here);
//! - frame 0 is the session origin: frames stamped before it are trimmed, a later first chunk is
//!   a legal gap; a chunk with no usable timestamp (none, or one later than the clock when it
//!   reached the JNI entry), or one starting at or before the previous
//!   chunk's start, is stamped at the previous chunk's end; one starting inside the previous chunk
//!   keeps its stamp and every frame (timestamp jitter, never repeated audio);
//! - [`AudioSource::pump`] only takes what is queued and never waits;
//! - the queue holds at most [`QUEUE_CAP`] of audio: past it chunks are dropped until the consumer
//!   has drained it to half, then the next kept chunk is preceded by one
//!   [`DiscontinuityKind::DataLost`](earshot_core::capture::DiscontinuityKind::DataLost) at its
//!   own time;
//! - [`EndOfStream`](earshot_core::capture::EndOfStream) is delivered exactly once, last: after a
//!   [`AudioSource::stop`] ([`EndReason::Stopped`](earshot_core::capture::EndReason::Stopped),
//!   once everything queued before the stop is delivered), or after a failure the service reports,
//!   which a pump returns once as a [`CaptureError`] before the
//!   [`EndReason::Failed`](earshot_core::capture::EndReason::Failed) end.

#![deny(unsafe_code)]

mod registry;
mod source;

// All `unsafe` of the crate: the JNI entry points and the monotonic clock.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod android;

#[cfg(test)]
mod tests;

use std::fmt;
use std::time::Duration;

use earshot_core::audio::SampleRate;
#[cfg(doc)]
use earshot_core::capture::{AudioSource, DeviceTime};

pub use registry::{Busy, Registry, SessionId, begin};
pub use source::{AndroidSource, Clock, Producer};

/// The rate the service asks `AudioRecord` for (Hz). 48 kHz is the phone's native capture rate;
/// the pipeline resamples to 16 kHz itself.
pub const DEFAULT_RATE: u32 = 48_000;

/// How much audio the queue between the service and the consumer may hold before chunks are
/// dropped: the WASAPI live source's cap (`LIVE_QUEUE_CAP`), because the runtime pumps both
/// the same way.
pub const QUEUE_CAP: Duration = Duration::from_secs(30);

/// The sample limit of the queue at `rate`: [`QUEUE_CAP`] of one mono track.
#[must_use]
pub fn queue_limit(rate: SampleRate) -> u64 {
    QUEUE_CAP.as_secs() * u64::from(rate.hz())
}

/// The timestamp the service passes for a chunk it could not stamp: any negative value.
pub const NO_TIMESTAMP: i64 = -1;

/// `AudioRecord` could not be created or started (the service's `FAIL_RECORDER`).
pub const FAIL_RECORDER: i32 = 1;
/// `AudioRecord.read` returned an error (the service's `FAIL_READ`).
pub const FAIL_READ: i32 = 2;
/// The service ended without being asked to (the service's `FAIL_SERVICE_ENDED`).
pub const FAIL_SERVICE_ENDED: i32 = 3;
/// Android refused to make the service a foreground service (the service's `FAIL_FOREGROUND`).
pub const FAIL_FOREGROUND: i32 = 4;
/// The service was already recording another session when asked to start this one (the
/// service's `FAIL_BUSY`).
pub const FAIL_BUSY: i32 = 5;

/// How long after the service's start was confirmed the first chunk may take before the session
/// ends with [`CaptureError::NoAudio`] (a judgement: `AudioRecord` normally delivers within a
/// fraction of a second; this catches a service that cannot reach Rust at all, such as a native
/// method that is not linked, which can tell nobody).
pub const FIRST_AUDIO_DEADLINE: Duration = Duration::from_secs(5);

/// Whether a session armed at `armed_at` (no deadline while `None`) has waited past
/// [`FIRST_AUDIO_DEADLINE`] at `now` without hearing a chunk. Both times are readings of one
/// monotonic clock.
#[must_use]
pub fn first_audio_overdue(armed_at: Option<Duration>, now: Duration, heard: bool) -> bool {
    !heard && armed_at.is_some_and(|armed| now.saturating_sub(armed) >= FIRST_AUDIO_DEADLINE)
}

/// Most frames one chunk may carry: 10 s at 48 kHz, far above the service's 20 ms reads.
pub const MAX_CHUNK_FRAMES: usize = 480_000;

/// How many samples the JNI entry copies from a Java array of `array_len` samples when the
/// service says it holds `frames`: never past the array, never negative, at most
/// [`MAX_CHUNK_FRAMES`]; 0 means nothing is copied.
#[must_use]
pub fn copy_len(frames: i32, array_len: i32) -> usize {
    usize::try_from(frames.min(array_len))
        .unwrap_or(0)
        .min(MAX_CHUNK_FRAMES)
}

/// Why the service stopped capturing on its own. Reported once by [`AudioSource::pump`], before
/// the failed end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    /// [`FAIL_RECORDER`]: the microphone could not be opened (no permission, or in use).
    RecorderUnavailable,
    /// [`FAIL_READ`]: reading the microphone failed.
    ReadFailed,
    /// [`FAIL_SERVICE_ENDED`]: the service was ended by the system.
    ServiceEnded,
    /// [`FAIL_FOREGROUND`]: Android did not allow the foreground service.
    ForegroundRefused,
    /// [`FAIL_BUSY`]: the service was still recording another session.
    ServiceBusy,
    /// No chunk arrived within [`FIRST_AUDIO_DEADLINE`] of the confirmed start (not a service
    /// code: the source decides it).
    NoAudio,
    /// A code this build does not know.
    Unknown(i32),
}

impl CaptureError {
    /// The error the service's failure `code` stands for.
    #[must_use]
    pub fn from_code(code: i32) -> Self {
        match code {
            FAIL_RECORDER => Self::RecorderUnavailable,
            FAIL_READ => Self::ReadFailed,
            FAIL_SERVICE_ENDED => Self::ServiceEnded,
            FAIL_FOREGROUND => Self::ForegroundRefused,
            FAIL_BUSY => Self::ServiceBusy,
            other => Self::Unknown(other),
        }
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecorderUnavailable => f.write_str("the microphone could not be opened"),
            Self::ReadFailed => f.write_str("reading the microphone failed"),
            Self::ServiceEnded => f.write_str("the recording service was ended by the system"),
            Self::ForegroundRefused => f.write_str("the recording service was not allowed"),
            Self::ServiceBusy => f.write_str("the recording service was busy with another session"),
            Self::NoAudio => f.write_str("the recording service sent no audio"),
            Self::Unknown(code) => write!(f, "capture failed (code {code})"),
        }
    }
}

impl std::error::Error for CaptureError {}
