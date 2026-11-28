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
//! calling thread, starts the poller thread and answers whether the readings are started; a
//! later call only answers that (or tries the poller again if it could not start). The class is
//! kept rather than looked up later because `FindClass` on a thread Rust attached uses the
//! system class loader, which does not see the app's classes.
//!
//! The poller attaches itself to the VM for its life and calls `thermalStatus` and `plugged`
//! every [`POLL_INTERVAL`](crate::POLL_INTERVAL), keeping the answers in the crate's cache. No
//! panic crosses into the JVM (each body runs under `catch_unwind`), and no Java exception is
//! left pending, on the panic path too ([`ClearOnDrop`]).

use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock, PoisonError};

use jni::objects::{GlobalRef, JClass, JObject, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};
use jni::{JNIEnv, JavaVM};

use crate::cache::CACHE;
use crate::{POLL_INTERVAL, READ_SIGNATURE};

/// What `nativeInit` handed Rust.
struct Readings {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static READINGS: OnceLock<Readings> = OnceLock::new();

/// Held while `nativeInit` decides, so two calls never start two pollers.
static STARTING: Mutex<()> = Mutex::new(());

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
    let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    if CACHE.started() {
        return true;
    }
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
    // The first reading, so a started cache always holds one.
    CACHE.poll(read);
    let spawned = std::thread::Builder::new()
        .name(POLLER_THREAD.to_owned())
        .spawn(poller);
    if spawned.is_err() {
        return false;
    }
    CACHE.mark_started();
    true
}

/// The poller: attached to the VM for its life (it never ends), reads every
/// [`POLL_INTERVAL`].
fn poller() {
    if let Some(readings) = READINGS.get() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            readings.vm.attach_current_thread_permanently().is_ok()
        }));
    }
    loop {
        std::thread::sleep(POLL_INTERVAL);
        CACHE.poll(read);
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
