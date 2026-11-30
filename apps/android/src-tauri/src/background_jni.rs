//! The JNI side of `io.github.pitslug.earshot.BackgroundSync` (T10.8va): the background sync
//! run's entry, Android only. Its worker (WorkManager, T10.8vb) declares:
//!
//! ```kotlin
//! @JvmStatic
//! private external fun nativePass(dataDir: String, cacheDir: String): Int
//! ```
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

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::jint;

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
