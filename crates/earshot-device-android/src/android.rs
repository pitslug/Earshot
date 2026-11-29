//! The JNI side of `io.github.pitslug.earshot.DeviceReadings`: all of this crate's `unsafe`,
//! Android only.
//!
//! The Kotlin object declares (DeviceReadings.kt):
//!
//! ```kotlin
//! @JvmStatic
//! private external fun nativeInit(context: Context): Boolean
//! @JvmStatic
//! fun thermalStatus(context: Context): Int
//! @JvmStatic
//! fun plugged(context: Context): Int
//! ```
//!
//! `nativeInit` is a static method, so the JVM calls it with the `JNIEnv` and the class first.
//! The first time it runs it keeps the Java VM, a global reference to the class and one to the
//! application context (the same for the life of the process), reads both values once on the
//! calling thread and starts the poller thread, all through the host-tested `cache::start`; it
//! answers whether the readings are started. A later call only answers that, or starts again
//! if the poller could not be spawned (the cache was then reset to "not asked"). The class is
//! kept rather than looked up later because `FindClass` on a thread Rust attached uses the
//! system class loader, which does not see the app's classes.
//!
//! The poller attaches itself to the VM as a daemon thread for its life (it never ends, and a
//! daemon never holds the VM open) and calls `thermalStatus` and `plugged` every
//! [`POLL_INTERVAL`](crate::POLL_INTERVAL), keeping the answers in the crate's cache. If that
//! attach fails it says so once in the log (tag `earshot-device`, fixed words) and goes on: each
//! read then attaches for its own call. No panic crosses into the JVM (each body runs under
//! `catch_unwind`), and no Java exception is left pending, on the panic path too
//! ([`ClearOnDrop`]).
//!
//! `library_dir` (T10.4) calls the static `nativeLibraryDir(context): String` the same way, in a
//! local frame of its own, and reads the answer as a Rust string.
//!
//! `asset` (T10.6d) reads one of the APK's assets through the same kept context
//! (`context.getAssets().open(name)`, then `InputStream.read` into one Java byte array until the
//! end), in a local frame of its own, under `catch_unwind` and [`ClearOnDrop`] like every call
//! here.

use std::ffi::{CStr, c_char, c_int};
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};
use jni::{JNIEnv, JavaVM};

use crate::cache::{self, CACHE};
use crate::{POLL_INTERVAL, READ_SIGNATURE};

/// What `nativeInit` handed Rust.
struct Readings {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static READINGS: OnceLock<Readings> = OnceLock::new();

/// The name of the poller thread (fixed text: thread names reach crash reports).
const POLLER_THREAD: &str = "earshot-device-readings";

/// Clears any Java exception still pending when dropped, whatever way the scope is left.
struct ClearOnDrop<'a, 'local>(&'a mut JNIEnv<'local>);

impl<'local> Deref for ClearOnDrop<'_, 'local> {
    type Target = JNIEnv<'local>;
    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl DerefMut for ClearOnDrop<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
    }
}

impl Drop for ClearOnDrop<'_, '_> {
    fn drop(&mut self) {
        if self.0.exception_check().unwrap_or(false) {
            let _ = self.0.exception_clear();
        }
    }
}

/// `DeviceReadings.nativeInit(context)`: keeps the VM, the class and the application context,
/// reads once and starts the poller. Answers whether the readings are started.
//
// SAFETY: the JVM resolves the static `nativeInit` of `io.github.pitslug.earshot.DeviceReadings`
// to exactly this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the
// process has this name. earshot-android's test
// `android_pins::pins_device_readings_jni_names_and_bodies` pins the class, the method name and
// its Kotlin signature against this function, and `cargo xtask android build` checks the symbol
// is exported by the built library. The JVM calls it with the arguments of the Kotlin
// declaration above, in this order and with these JNI types: `JNIEnv*`, the `jclass` of the
// object (a static method, `@JvmStatic`), the `jobject` context, and reads a `jboolean` back.
// `JNIEnv`, `JClass` and `JObject` are `#[repr(transparent)]` wrappers of those pointers in
// `jni` 0.21, whose documented pattern this is; the references they hold are local to this
// call and outlive it only as the global references taken here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_DeviceReadings_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    class: JClass<'local>,
    context: JObject<'local>,
) -> jboolean {
    let mut env = ClearOnDrop(&mut env);
    let started = catch_unwind(AssertUnwindSafe(|| init(&mut env, &class, &context)));
    if started.unwrap_or(false) {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

fn init(env: &mut JNIEnv<'_>, class: &JClass<'_>, context: &JObject<'_>) -> bool {
    if READINGS.get().is_none() {
        if context.is_null() {
            return false;
        }
        let Ok(vm) = env.get_java_vm() else {
            return false;
        };
        let Ok(class) = env.new_global_ref(class) else {
            return false;
        };
        let Ok(context) = env.new_global_ref(context) else {
            return false;
        };
        let _ = READINGS.set(Readings { vm, class, context });
    }
    cache::start(&CACHE, read, cache::now(), || {
        std::thread::Builder::new()
            .name(POLLER_THREAD.to_owned())
            .spawn(poller)
            .map(drop)
    })
}

/// The poller: attached to the VM as a daemon for its life (it never ends), reads every
/// [`POLL_INTERVAL`].
fn poller() {
    let attached = READINGS.get().is_some_and(|readings| {
        catch_unwind(AssertUnwindSafe(|| {
            readings.vm.attach_current_thread_as_daemon().is_ok()
        }))
        .unwrap_or(false)
    });
    if !attached {
        log_error(c"device readings: the poller could not attach to the Java VM");
    }
    loop {
        std::thread::sleep(POLL_INTERVAL);
        CACHE.poll(read, cache::now());
    }
}

/// Android's `ANDROID_LOG_ERROR` priority (`android/log.h`).
const ANDROID_LOG_ERROR: c_int = 6;

#[link(name = "log")]
unsafe extern "C" {
    /// `__android_log_write` (`android/log.h`, the NDK's liblog).
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

/// Writes fixed `text` to the log under tag `earshot-device`.
fn log_error(text: &CStr) {
    // SAFETY: `__android_log_write` reads two NUL-terminated strings for the duration of the
    // call and keeps neither; both are `CStr`s that outlive it (a literal and the caller's).
    // liblog is part of every Android system image and the NDK sysroot.
    unsafe {
        __android_log_write(ANDROID_LOG_ERROR, c"earshot-device".as_ptr(), text.as_ptr());
    }
}

/// What the static `DeviceReadings.<method>(context): Int` answers, called on this thread;
/// `None` before `nativeInit` kept its references or when the call failed.
fn read(method: &str) -> Option<i32> {
    let readings = READINGS.get()?;
    catch_unwind(AssertUnwindSafe(|| call(readings, method)))
        .ok()
        .flatten()
}

fn call(readings: &Readings, method: &str) -> Option<i32> {
    // Detaches on drop only if this call attached the thread; the exception guard drops first.
    let mut attached = readings.vm.attach_current_thread().ok()?;
    let mut env = ClearOnDrop(&mut attached);
    let class: &JClass<'_> = readings.class.as_obj().into();
    let answer = env.call_static_method(
        class,
        method,
        READ_SIGNATURE,
        &[JValue::Object(readings.context.as_obj())],
    );
    answer.and_then(|v| v.i()).ok()
}

/// What the static `DeviceReadings.nativeLibraryDir(context): String` answers, called on this
/// thread (`crate::native_library_dir`); `None` before `nativeInit` kept its references, when the
/// call fails or the answer is empty.
pub(crate) fn library_dir() -> Option<String> {
    let readings = READINGS.get()?;
    // Detaches on drop only if this call attached the thread; the exception guard drops first.
    let mut attached = readings.vm.attach_current_thread().ok()?;
    let mut env = ClearOnDrop(&mut attached);
    // As `asset`: the panic is caught inside the local frame, so the frame is always popped; any
    // exception left pending is cleared by the guard.
    env.with_local_frame(4, |env| -> jni::errors::Result<Option<String>> {
        catch_unwind(AssertUnwindSafe(|| call_library_dir(env, readings))).unwrap_or(Ok(None))
    })
    .ok()
    .flatten()
}

/// `DeviceReadings.nativeLibraryDir(context)` inside the caller's local frame.
fn call_library_dir(
    env: &mut JNIEnv<'_>,
    readings: &Readings,
) -> jni::errors::Result<Option<String>> {
    let class: &JClass<'_> = readings.class.as_obj().into();
    let answer = env
        .call_static_method(
            class,
            crate::LIBRARY_DIR_METHOD,
            crate::LIBRARY_DIR_SIGNATURE,
            &[JValue::Object(readings.context.as_obj())],
        )?
        .l()?;
    if answer.is_null() {
        return Ok(None);
    }
    let text: String = env.get_string(&JString::from(answer))?.into();
    Ok(Some(text).filter(|t| !t.is_empty()))
}

/// How many bytes one `InputStream.read` of an asset asks for.
const ASSET_CHUNK: i32 = 64 * 1024;

/// The bytes of the APK's asset `name`, at most `max` (`crate::app_asset`): `None` before
/// `nativeInit` kept the context, or when any call fails. Attaches this thread for the call.
pub(crate) fn asset(name: &str, max: usize) -> Option<Vec<u8>> {
    let readings = READINGS.get()?;
    // Detaches on drop only if this call attached the thread; the exception guard drops first.
    let mut attached = readings.vm.attach_current_thread().ok()?;
    let mut env = ClearOnDrop(&mut attached);
    // The vault crate's `in_frame` rule: the panic is caught inside the local frame, so the
    // frame is always popped; any exception left pending is cleared by the guard.
    env.with_local_frame(8, |env| -> jni::errors::Result<Option<Vec<u8>>> {
        catch_unwind(AssertUnwindSafe(|| read_asset(env, readings, name, max))).unwrap_or(Ok(None))
    })
    .ok()
    .flatten()
}

/// `context.getAssets().open(name)`, read to its end in [`ASSET_CHUNK`] pieces and closed, inside
/// the caller's local frame (every local reference is freed with it, the stream's included).
fn read_asset(
    env: &mut JNIEnv<'_>,
    readings: &Readings,
    name: &str,
    max: usize,
) -> jni::errors::Result<Option<Vec<u8>>> {
    let assets = env
        .call_method(
            readings.context.as_obj(),
            "getAssets",
            "()Landroid/content/res/AssetManager;",
            &[],
        )?
        .l()?;
    let jname = env.new_string(name)?;
    let stream = env
        .call_method(
            &assets,
            "open",
            "(Ljava/lang/String;)Ljava/io/InputStream;",
            &[JValue::Object(&jname)],
        )?
        .l()?;
    let buf = match env.new_byte_array(ASSET_CHUNK) {
        Ok(buf) => buf,
        Err(e) => {
            // The stream is open: clear the failure's exception, close it, then report.
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            let _ = env.call_method(&stream, "close", "()V", &[]);
            return Err(e);
        }
    };
    let mut piece = vec![0i8; ASSET_CHUNK as usize];
    let bytes = crate::read_to_end(
        || {
            let n = env
                .call_method(&stream, "read", "([B)I", &[JValue::Object(&buf)])
                .and_then(|v| v.i())
                .ok()?;
            if n < 0 {
                return Some(None);
            }
            let n = usize::try_from(n).ok()?.min(piece.len());
            env.get_byte_array_region(&buf, 0, &mut piece[..n]).ok()?;
            Some(Some(
                piece[..n].iter().map(|b| b.to_ne_bytes()[0]).collect(),
            ))
        },
        max,
    );
    // A failed read may leave its exception pending, and no Java method may be called while one
    // is: clear it before closing the stream.
    if bytes.is_none() && env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    // A failed close changes nothing that was read.
    let _ = env.call_method(&stream, "close", "()V", &[]);
    Ok(bytes)
}
