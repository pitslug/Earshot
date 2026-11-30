//! The JNI side of `io.github.pitslug.earshot.BackgroundSync` (T10.8va, T10.8vb): the background
//! sync run's entry and the seam through which Rust schedules and cancels the work, Android only.
//! Its worker (WorkManager, T10.8vb) declares:
//!
//! ```kotlin
//! @JvmStatic
//! private external fun nativeInit(context: Context): Boolean
//! @JvmStatic
//! private external fun nativePass(dataDir: String, cacheDir: String): Int
//! @JvmStatic
//! fun schedule(context: Context)
//! @JvmStatic
//! fun cancel(context: Context)
//! ```
//!
//! `nativeInit` (from `BackgroundSync.start` in `MainActivity.onCreate`, and from the worker
//! before its pass) keeps the Java VM, a global reference to the class and one to the application
//! context, the first time, as earshot-device-android keeps `DeviceReadings`' (`FindClass` on a
//! thread Rust attached sees only system classes), and hands [`JniWork`] to
//! `crate::background_work` without taking any lock; a thread of its own then reads the state
//! afresh and schedules if the work should run (`after_attach`, which never cancels), never on
//! Android's main thread. [`JniWork`] attaches the calling thread as a daemon and calls the
//! static `schedule` or `cancel` with the context, glue only: what to call is
//! `crate::background_work`'s decision.
//!
//!
//! and calls it on the worker's own thread (never Android's main thread: it blocks for the run),
//! with `Context.dataDir` and `Context.cacheDir`, after the phone's other native inits it needs
//! (`KeystoreSecrets.nativeInit`, for the vault). It installs the panic hook first, as `run()`
//! does (a process WorkManager started has run no `run()`), then runs one background pass in the
//! process's shared state (`phone_shared::run_in_background`) and answers its
//! [`Background::code`](crate::phone_sync::Background::code). No panic crosses into the JVM (the
//! body runs under `catch_unwind`: a panic answers "run again later"), and no Java exception is
//! left pending ([`ClearOnDrop`]). The only `unsafe` of the entry is its exported name.

use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jint};
use jni::{JNIEnv, JavaVM};

use crate::background_work::{
    self, APPLY_THREAD, CANCEL_METHOD, SCHEDULE_METHOD, WORK_SIGNATURE, WorkSeam,
};

use crate::phone_sync::Background;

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

/// `BackgroundSync.nativePass(dataDir, cacheDir)`: one background sync run (module docs).
//
// SAFETY: the JVM resolves the static `nativePass` of `io.github.pitslug.earshot.BackgroundSync`
// to exactly this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the
// process has this name; `cargo xtask android build` checks the symbol is exported by the built
// library (`xtask::android::JNI_SOURCES`). The JVM calls it with the arguments of the Kotlin
// declaration above, in this order and with these JNI types: `JNIEnv*`, the `jclass` of the
// object (a static method, `@JvmStatic`), two `jstring`s, and reads a `jint` back. `JNIEnv`,
// `JClass` and `JString` are `#[repr(transparent)]` wrappers of those pointers in `jni` 0.21,
// whose documented pattern this is; the references they hold are local to this call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_BackgroundSync_nativePass<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    cache_dir: JString<'local>,
) -> jint {
    crate::crash::install_panic_hook();
    let mut env = ClearOnDrop(&mut env);
    let ran = catch_unwind(AssertUnwindSafe(|| {
        let Some(data) = text_of(&mut env, &data_dir) else {
            return Background::Retry;
        };
        let cache = text_of(&mut env, &cache_dir);
        crate::phone_shared::run_in_background(
            &PathBuf::from(data),
            cache.map(PathBuf::from).as_deref(),
        )
    }));
    ran.unwrap_or(Background::Retry).code()
}

/// The Rust text of `s`; `None` for a null or unreadable string, or an empty one.
fn text_of(env: &mut JNIEnv<'_>, s: &JString<'_>) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let text: String = env.get_string(s).ok()?.into();
    (!text.is_empty()).then_some(text)
}

/// What `nativeInit` handed Rust.
struct Kept {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static KEPT: OnceLock<Kept> = OnceLock::new();

/// `BackgroundSync.nativeInit(context)`: keeps the VM, the class and the application context
/// (the first time), hands [`JniWork`] to the process's background work and has a thread of its
/// own read the state afresh and schedule if the work should run. Answers whether Rust is ready.
//
// SAFETY: the JVM resolves the static `nativeInit` of `io.github.pitslug.earshot.BackgroundSync`
// to exactly this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the
// process has this name; earshot-android's `android_pins::background` pins the Kotlin
// declaration against it and `cargo xtask android build` checks the symbol is exported. The JVM
// calls it with `JNIEnv*`, the declaring `jclass` (a `@JvmStatic` function) and the `jobject`
// context, in this order, and takes a `jboolean` back. `JNIEnv`, `JClass` and `JObject` are
// `#[repr(transparent)]` wrappers of those pointers in `jni` 0.21, whose documented pattern this
// is; the references they hold are local to this call and outlive it only as the global
// references taken here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_BackgroundSync_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    class: JClass<'local>,
    context: JObject<'local>,
) -> jboolean {
    let mut env = ClearOnDrop(&mut env);
    let ready =
        catch_unwind(AssertUnwindSafe(|| init(&mut env, &class, &context))).unwrap_or(false);
    if ready { JNI_TRUE } else { JNI_FALSE }
}

fn init(env: &mut JNIEnv<'_>, class: &JClass<'_>, context: &JObject<'_>) -> bool {
    if KEPT.get().is_none() {
        if context.is_null() {
            return false;
        }
        let (Ok(vm), Ok(class), Ok(context)) = (
            env.get_java_vm(),
            env.new_global_ref(class),
            env.new_global_ref(context),
        ) else {
            return false;
        };
        let _ = KEPT.set(Kept { vm, class, context });
    }
    // Only the seam is stored here (no lock is taken on Android's main thread); the fresh
    // reading and any call happen on a thread of its own. One that cannot start leaves the
    // decision to the next state change.
    let work = background_work::process();
    if work.attach(Arc::new(JniWork)) {
        let work = Arc::clone(work);
        let _ = std::thread::Builder::new()
            .name(APPLY_THREAD.to_owned())
            .spawn(move || {
                work.after_attach();
            });
    }
    true
}

/// The Kotlin seam over JNI (module docs).
struct JniWork;

impl WorkSeam for JniWork {
    fn schedule(&self) -> bool {
        call(SCHEDULE_METHOD)
    }

    fn cancel(&self) -> bool {
        call(CANCEL_METHOD)
    }
}

/// The static `BackgroundSync.<method>(context)`, called on this thread attached as a daemon;
/// whether it returned without an exception.
fn call(method: &str) -> bool {
    let Some(kept) = KEPT.get() else {
        return false;
    };
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(mut attached) = kept.vm.attach_current_thread_as_daemon() else {
            return false;
        };
        let mut env = ClearOnDrop(&mut attached);
        let class: &JClass<'_> = kept.class.as_obj().into();
        env.call_static_method(
            class,
            method,
            WORK_SIGNATURE,
            &[JValue::Object(kept.context.as_obj())],
        )
        .is_ok()
    }))
    .unwrap_or(false)
}
