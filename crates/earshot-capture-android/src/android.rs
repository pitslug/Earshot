//! The JNI entry points of `io.github.pitslug.earshot.CaptureService` and the monotonic clock:
//! all of this crate's `unsafe`, Android only.
//!
//! The service class declares (CaptureService.kt):
//!
//! ```kotlin
//! external fun nativeChunk(session: Long, pcm: ShortArray, frames: Int, timeNanos: Long)
//! external fun nativeFailed(session: Long, code: Int)
//! ```
//!
//! Both are instance methods, so the JVM calls them with the `JNIEnv` and the service object
//! (`this`) first. They run in the app's own process, where this library is already loaded:
//! the service's companion object calls `System.loadLibrary("earshot_android_lib")`, the name
//! of the `earshot-android` cdylib this crate is linked into.
//!
//! Each entry point copies what it needs into Rust-owned memory, hands it to the active
//! session's [`Producer`](crate::Producer) and returns. Nothing in them waits on the consumer:
//! the producer's lock is held only to push a chunk. No panic crosses into the JVM (each body
//! runs under `catch_unwind`), and no Java exception is left pending on return.

use std::panic::{AssertUnwindSafe, catch_unwind};

use earshot_core::capture::DeviceTime;
use jni::JNIEnv;
use jni::objects::{JObject, JShortArray};
use jni::sys::{jint, jlong};

use crate::registry::{Registry, SessionId};

/// Most frames one chunk may carry: 10 s at 48 kHz, far above the service's 20 ms reads. A
/// larger `frames` from a bug is clamped to the array, and this bounds the copy.
const MAX_CHUNK_FRAMES: usize = 480_000;

/// `CaptureService.nativeChunk(session, pcm, frames, timeNanos)`: the first `frames` samples of
/// `pcm` (PCM16 mono), the first captured at `timeNanos` on the monotonic clock (negative: no
/// timestamp), for session `session`.
//
// SAFETY: the JVM resolves `nativeChunk` of `io.github.pitslug.earshot.CaptureService` to
// exactly this symbol (JNI's `Java_<class>_<method>` mangling; the test
// `capture_jni_names_match_the_service_class` pins both names), and no other symbol of the
// process has this name. It calls it with the arguments of the Kotlin declaration above, in this
// order and with these JNI types: `JNIEnv*`, the `jobject` `this`, `jlong`, `jshortArray`,
// `jint`, `jlong`. `JNIEnv`, `JObject` and `JShortArray` are `#[repr(transparent)]` wrappers of
// those pointers in `jni` 0.21, whose documented pattern this is, and the references they hold
// are local to this call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_CaptureService_nativeChunk<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    session: jlong,
    pcm: JShortArray<'local>,
    frames: jint,
    time_nanos: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        chunk(&mut env, session, &pcm, frames, time_nanos);
    }));
    clear_exception(&mut env);
}

fn chunk(env: &mut JNIEnv<'_>, session: jlong, pcm: &JShortArray<'_>, frames: jint, time: jlong) {
    let Some(producer) = Registry::global().producer(SessionId::from_raw(session)) else {
        return;
    };
    let Ok(len) = env.get_array_length(pcm) else {
        return;
    };
    let n = usize::try_from(frames.min(len))
        .unwrap_or(0)
        .min(MAX_CHUNK_FRAMES);
    if n == 0 {
        return;
    }
    let mut buf = vec![0_i16; n];
    // A checked copy (GetShortArrayRegion) of `n <= len` samples from index 0.
    if env.get_short_array_region(pcm, 0, &mut buf).is_err() {
        return;
    }
    producer.chunk(&buf, time);
}

/// `CaptureService.nativeFailed(session, code)`: the service stopped capturing on its own.
//
// SAFETY: as for `nativeChunk`: the symbol of `nativeFailed` of the same class, called with
// `JNIEnv*`, the `jobject` `this`, `jlong`, `jint`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_CaptureService_nativeFailed<'local>(
    mut env: JNIEnv<'local>,
    _this: JObject<'local>,
    session: jlong,
    code: jint,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(producer) = Registry::global().producer(SessionId::from_raw(session)) {
            producer.failed(code);
        }
    }));
    clear_exception(&mut env);
}

/// Leaves no Java exception pending (a failed JNI call above may have raised one): the audio
/// thread goes on with its next read either way.
fn clear_exception(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// Now on the monotonic clock (`CLOCK_MONOTONIC`), the clock `System.nanoTime()` and
/// `AudioTimestamp.TIMEBASE_MONOTONIC` read: the origin to begin a session with. `None` if the
/// clock could not be read.
#[must_use]
pub fn monotonic_now() -> Option<DeviceTime> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable `timespec` for the duration of the call, and
    // `CLOCK_MONOTONIC` is a clock every Android kernel provides. The call writes only `ts`.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if read != 0 {
        return None;
    }
    let secs = u64::try_from(ts.tv_sec).ok()?;
    let nanos = u64::try_from(ts.tv_nsec).ok()?;
    Some(DeviceTime::from_nanos(
        secs.checked_mul(1_000_000_000)?.checked_add(nanos)?,
    ))
}
