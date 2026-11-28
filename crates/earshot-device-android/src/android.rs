//! The JNI side of `io.github.pitslug.earshot.DeviceReadings`: all of this crate's `unsafe`,
//! Android only.
//!
//! The Kotlin object declares (DeviceReadings.kt):
//!
//! ```kotlin
//! @JvmStatic
//! private external fun nativeInit(context: Context)
//! @JvmStatic
//! fun thermalStatus(context: Context): Int
//! @JvmStatic
//! fun plugged(context: Context): Int
//! ```
//!
//! `nativeInit` is a static method, so the JVM calls it with the `JNIEnv` and the class first.
//! It keeps the Java VM, a global reference to the class and one to the application context,
//! the first time it runs (the application context is the same for the life of the process).
//! The class is kept rather than looked up later because `FindClass` on a thread Rust attached
//! uses the system class loader, which does not see the app's classes.
//!
//! [`read`] then calls `thermalStatus` or `plugged` on the calling thread, attaching it to the
//! VM for the call if it is not attached. No panic crosses into the JVM (each body runs under
//! `catch_unwind`), and no Java exception is left pending on return.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::objects::{GlobalRef, JClass, JObject, JValue};
use jni::{JNIEnv, JavaVM};

use crate::READ_SIGNATURE;

/// What `nativeInit` handed Rust.
struct Readings {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static READINGS: OnceLock<Readings> = OnceLock::new();

/// `DeviceReadings.nativeInit(context)`: keeps the VM, the class and the application context
/// for [`read`]. Only the first call counts.
//
// SAFETY: the JVM resolves the static `nativeInit` of `io.github.pitslug.earshot.DeviceReadings`
// to exactly this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the
// process has this name. earshot-android's test
// `android_pins::pins_device_readings_jni_names_and_bodies` pins the class, the method name and
// its Kotlin signature against this function. The JVM calls it with the arguments of the Kotlin
// declaration above, in this order and with these JNI types: `JNIEnv*`, the `jclass` of the
// object (a static method, `@JvmStatic`), the `jobject` context. `JNIEnv`, `JClass` and
// `JObject` are `#[repr(transparent)]` wrappers of those pointers in `jni` 0.21, whose
// documented pattern this is; the references they hold are local to this call and outlive it
// only as the global references taken here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_DeviceReadings_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    class: JClass<'local>,
    context: JObject<'local>,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| init(&mut env, &class, &context)));
    clear_exception(&mut env);
}

fn init(env: &mut JNIEnv<'_>, class: &JClass<'_>, context: &JObject<'_>) {
    if READINGS.get().is_some() || context.is_null() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else {
        return;
    };
    let Ok(class) = env.new_global_ref(class) else {
        return;
    };
    let Ok(context) = env.new_global_ref(context) else {
        return;
    };
    let _ = READINGS.set(Readings { vm, class, context });
}

/// What the static `DeviceReadings.<method>(context): Int` answers, called on this thread;
/// `None` before `nativeInit` ran or when the call failed.
pub(crate) fn read(method: &str) -> Option<i32> {
    let readings = READINGS.get()?;
    catch_unwind(AssertUnwindSafe(|| call(readings, method)))
        .ok()
        .flatten()
}

fn call(readings: &Readings, method: &str) -> Option<i32> {
    // Detaches on drop only if this call attached the thread.
    let mut env = readings.vm.attach_current_thread().ok()?;
    let class: &JClass<'_> = readings.class.as_obj().into();
    let answer = env.call_static_method(
        class,
        method,
        READ_SIGNATURE,
        &[JValue::Object(readings.context.as_obj())],
    );
    let value = answer.and_then(|v| v.i()).ok();
    clear_exception(&mut env);
    value
}

/// Leaves no Java exception pending (a failed JNI call above may have raised one).
fn clear_exception(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}
