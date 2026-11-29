//! The JNI side of the phone's secrets (T10.8c): the native init of
//! `io.github.pitslug.earshot.KeystoreSecrets` and [`JniCalls`], the [`Calls`] over that
//! object's static functions. All of this crate's `unsafe` (the exported symbol), Android only.
//!
//! The Kotlin object declares (KeystoreSecrets.kt):
//!
//! ```kotlin
//! @JvmStatic external fun nativeInit(context: Context): Boolean
//! ```
//!
//! and one `@JvmStatic` function per [`bridge::METHODS`] entry. `nativeInit` keeps the Java VM,
//! the `KeystoreSecrets` class it is called on (a thread Rust attaches later finds only the
//! system's classes by name) and the application context (asked of the context it is handed, so
//! an activity is never held), and answers whether Rust is ready. `MainActivity.onCreate` calls
//! it through `KeystoreSecrets.start`; before that every call answers `Other` ("not ready").
//!
//! # Threads
//!
//! Every call is a blocking Keystore (binder) or file call: never on Android's main thread. A
//! call attaches its thread to the Java VM for its own duration (a thread the VM already knows
//! stays attached).
//!
//! # Exceptions, frames and secrets
//!
//! A call works inside a local reference frame, under `catch_unwind`, so a panic cannot leave a
//! frame pushed; a call that raised a Java exception clears it and reads only its class
//! ([`bridge::exception_kind`]), never its message. A [`ClearOnDrop`] guard, declared after the
//! thread's attachment so it drops first, clears any exception still pending however the call
//! ends. The Java byte arrays that carried a secret (a wrap's plaintext, an unwrap's answer) are
//! overwritten with zeros before the frame is popped; copies the cipher and the Keystore service
//! make are theirs (best effort, as the desktop's Credential Manager copies).

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::errors::{Error as JniError, Result as JniResult};
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JValue, JValueOwned};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};
use jni::{JNIEnv, JavaVM};
use zeroize::Zeroizing;

use crate::bridge::{self, Method};
use crate::secrets::{Calls, Secrets};
use crate::vault::{KeystoreApiKeys, KeystoreVault};

/// The words of every error a Java exception or a failed JNI call becomes.
const JAVA_FAILED: &str = "the Android Keystore or the app's files raised an error";
/// Before `nativeInit`.
const NOT_READY: &str = "the phone's secrets are not ready";
/// The thread could not be attached to the Java VM.
const NO_THREAD: &str = "the phone's secrets could not be reached from this thread";
/// A call whose arguments are not its Kotlin function's (a programming error).
const WRONG_ARGS: &str = "the secrets' call does not match its Kotlin function";

/// Local references a call needs at most at once (its arguments and its result).
const CALL_FRAME: i32 = 16;

/// What `nativeInit` hands Rust.
struct Jvm {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static JVM: OnceLock<Jvm> = OnceLock::new();

/// `KeystoreSecrets.nativeInit(context)`: keeps the VM, the class and the application context,
/// and answers whether Rust is ready (true also when an earlier call already made it so).
//
// SAFETY: the JVM resolves `nativeInit` of `io.github.pitslug.earshot.KeystoreSecrets` to
// exactly this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the
// process has this name. earshot-android's test
// `android_pins::keystore::pins_keystore_secrets_jni_names_and_signatures` pins the class, the
// method and its Kotlin signature against this function and `bridge::NATIVE_INIT` /
// `bridge::NATIVE_INIT_SIGNATURE`, and `cargo xtask android build` checks the symbol is exported
// by the built library. It is a `@JvmStatic` function of a Kotlin `object`, so the JVM calls it
// with `JNIEnv*`, the declaring `jclass` and the `jobject` context, in this order, and takes a
// `jboolean` back. `JNIEnv`, `JClass` and `JObject` are `#[repr(transparent)]` wrappers of those
// pointers in `jni` 0.21, whose documented pattern this is, and the references they hold are
// local to this call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_KeystoreSecrets_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    class: JClass<'local>,
    context: JObject<'local>,
) -> jboolean {
    let ready = catch_unwind(AssertUnwindSafe(|| {
        if JVM.get().is_none()
            && let Ok(jvm) = init(&mut env, &class, &context)
        {
            let _ = JVM.set(jvm);
        }
        JVM.get().is_some()
    }))
    .unwrap_or(false);
    clear_exception(&mut env);
    if ready { JNI_TRUE } else { JNI_FALSE }
}

fn init(env: &mut JNIEnv<'_>, class: &JClass<'_>, context: &JObject<'_>) -> JniResult<Jvm> {
    let vm = env.get_java_vm()?;
    let app = env
        .call_method(
            context,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        )?
        .l()?;
    if app.is_null() {
        return Err(JniError::NullPtr("application context"));
    }
    Ok(Jvm {
        vm,
        class: env.new_global_ref(class)?,
        context: env.new_global_ref(app)?,
    })
}

/// Leaves no Java exception pending.
fn clear_exception(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// Clears any Java exception still pending on this thread when dropped, however the scope ends
/// (a return, an error, a panic). Declare it after the thread's attachment so it drops first,
/// while the thread is still attached.
struct ClearOnDrop<'vm>(&'vm JavaVM);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        if let Ok(mut env) = self.0.get_env() {
            clear_exception(&mut env);
        }
    }
}

/// Takes the pending exception, if any, and returns its kind ([`bridge::exception_kind`]).
fn take_exception(env: &mut JNIEnv<'_>) -> Option<io::ErrorKind> {
    if !env.exception_check().unwrap_or(false) {
        return None;
    }
    let thrown = env.exception_occurred();
    let _ = env.exception_clear();
    let thrown = thrown.ok()?;
    if thrown.is_null() {
        return Some(io::ErrorKind::Other);
    }
    Some(bridge::exception_kind(|class| {
        let is = env.is_instance_of(&thrown, class).unwrap_or(false);
        // `is_instance_of` looks the class up; a class this Android lacks raises an error.
        clear_exception(env);
        is
    }))
}

/// The kind of the failure that just happened: the pending exception's, else `Other`.
fn failure(env: &mut JNIEnv<'_>) -> io::ErrorKind {
    take_exception(env).unwrap_or(io::ErrorKind::Other)
}

/// Runs `f` inside a local frame of `capacity` references, under `catch_unwind`: the frame is
/// popped whether `f` returns, fails or panics (a panic is `Other`). `f` takes its own
/// exceptions ([`failure`]) inside the frame, so their references go with it; anything still
/// pending after a panic is cleared there too.
fn in_frame<T>(
    env: &mut JNIEnv<'_>,
    capacity: i32,
    f: impl FnOnce(&mut JNIEnv<'_>) -> Result<T, io::ErrorKind>,
) -> JniResult<Result<T, io::ErrorKind>> {
    env.with_local_frame(capacity, |env| {
        let r = catch_unwind(AssertUnwindSafe(|| f(env))).unwrap_or(Err(io::ErrorKind::Other));
        clear_exception(env);
        Ok(r)
    })
}

/// The vault key and token over JNI (T10.8d wires it).
#[must_use]
pub fn keystore_vault() -> KeystoreVault<JniCalls> {
    KeystoreVault::new(Secrets::new(JniCalls { _private: () }))
}

/// The API key over JNI (T10.10 wires it).
#[must_use]
pub fn keystore_api_keys() -> KeystoreApiKeys<JniCalls> {
    KeystoreApiKeys::new(Secrets::new(JniCalls { _private: () }))
}

/// [`Calls`] over the Kotlin `KeystoreSecrets` object.
#[derive(Debug)]
pub struct JniCalls {
    _private: (),
}

/// An argument of a call besides the context.
enum Arg<'a> {
    Str(&'a str),
    Int(i32),
    /// Bytes that are not secret (associated data, an IV, a ciphertext).
    Bytes(&'a [u8]),
    /// Bytes that are: the Java copy is zeroed after the call.
    Secret(&'a [u8]),
}

/// Overwrites a Java byte array with zeros (best effort; never with an exception pending).
fn zero_array(env: &mut JNIEnv<'_>, array: &JByteArray<'_>) {
    if let Ok(len) = env.get_array_length(array) {
        let zeros = vec![0i8; usize::try_from(len).unwrap_or(0)];
        let _ = env.set_byte_array_region(array, 0, &zeros);
    }
    clear_exception(env);
}

impl JniCalls {
    /// Calls the static function `method` with the context (when it takes one) and `args`,
    /// which must be its [`Method::args`] by name and in order, and turns its result into plain
    /// Rust with `out` inside the call's local frame (`out` takes its own exceptions).
    fn call<T>(
        &self,
        method: Method,
        args: &[(&str, Arg<'_>)],
        out: impl FnOnce(&mut JNIEnv<'_>, JValueOwned<'_>) -> Result<T, io::ErrorKind>,
    ) -> io::Result<T> {
        let names: Vec<&str> = args.iter().map(|a| a.0).collect();
        if !method.args_match(&names) {
            return Err(io::Error::other(WRONG_ARGS));
        }
        let jvm = JVM.get().ok_or_else(|| io::Error::other(NOT_READY))?;
        let mut guard = jvm
            .vm
            .attach_current_thread()
            .map_err(|_| io::Error::other(NO_THREAD))?;
        // After the attachment, so it drops first.
        let _clear = ClearOnDrop(&jvm.vm);
        let env: &mut JNIEnv<'_> = &mut guard;
        let run = |env: &mut JNIEnv<'_>| -> Result<T, io::ErrorKind> {
            let mut objects: Vec<JObject<'_>> = Vec::with_capacity(args.len());
            let mut secrets: Vec<usize> = Vec::new();
            for (_, arg) in args {
                let made: JniResult<JObject<'_>> = match arg {
                    Arg::Str(s) => env.new_string(s).map(JObject::from),
                    Arg::Bytes(b) => env.byte_array_from_slice(b).map(JObject::from),
                    Arg::Secret(b) => {
                        secrets.push(objects.len());
                        env.byte_array_from_slice(b).map(JObject::from)
                    }
                    Arg::Int(_) => continue,
                };
                match made {
                    Ok(o) => objects.push(o),
                    Err(_) => {
                        let kind = failure(env);
                        for &i in secrets.iter().filter(|&&i| i < objects.len()) {
                            zero_array(env, (&objects[i]).into());
                        }
                        return Err(kind);
                    }
                }
            }
            let mut values: Vec<JValue<'_, '_>> = Vec::with_capacity(args.len() + 1);
            if method.takes_context() {
                values.push(JValue::Object(jvm.context.as_obj()));
            }
            let mut next = 0;
            for (_, arg) in args {
                match arg {
                    Arg::Int(i) => values.push(JValue::Int(*i)),
                    Arg::Str(_) | Arg::Bytes(_) | Arg::Secret(_) => {
                        values.push(JValue::Object(&objects[next]));
                        next += 1;
                    }
                }
            }
            let class: &JClass<'_> = jvm.class.as_obj().into();
            let value = env.call_static_method(class, method.name, method.signature, &values);
            // The exception first (no JNI call may run while one is pending), then the
            // plaintext copies are zeroed whatever the call did.
            let thrown = value.is_err().then(|| failure(env));
            for &i in &secrets {
                zero_array(env, (&objects[i]).into());
            }
            match (value, thrown) {
                (Ok(v), _) => out(env, v),
                (Err(_), kind) => Err(kind.unwrap_or(io::ErrorKind::Other)),
            }
        };
        let kind = match in_frame(env, CALL_FRAME, run) {
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(kind)) => kind,
            // The frame could not be pushed (an `OutOfMemoryError` is pending). Its class is not
            // read: that would make local references outside any frame (the exception's and the
            // looked-up classes'), which a thread attached for a long run would keep. An OOM is
            // not one of `EXCEPTION_KINDS`, so it is `Other`; clearing makes no reference.
            Err(_) => {
                clear_exception(env);
                io::ErrorKind::Other
            }
        };
        Err(io::Error::new(kind, JAVA_FAILED))
    }
}

/// A Java `byte[]` answer; `None` for null.
fn bytes(env: &mut JNIEnv<'_>, value: JValueOwned<'_>) -> Result<Option<Vec<u8>>, io::ErrorKind> {
    let object = match value.l() {
        Ok(o) => o,
        Err(_) => return Err(failure(env)),
    };
    if object.is_null() {
        return Ok(None);
    }
    env.convert_byte_array(JByteArray::from(object))
        .map(Some)
        .map_err(|_| failure(env))
}

impl Calls for JniCalls {
    fn wrap(&self, aad: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
        let args = [("aad", Arg::Bytes(aad)), ("plain", Arg::Secret(plain))];
        self.call(bridge::WRAP, &args, |env, v| {
            bytes(env, v)?.ok_or(io::ErrorKind::Other)
        })
    }

    fn unwrap(&self, aad: &[u8], iv: &[u8], sealed: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        let args = [
            ("aad", Arg::Bytes(aad)),
            ("iv", Arg::Bytes(iv)),
            ("sealed", Arg::Bytes(sealed)),
        ];
        self.call(bridge::UNWRAP, &args, |env, v| {
            let answer = v.l().map_err(|_| failure(env))?;
            if answer.is_null() {
                return Err(io::ErrorKind::Other);
            }
            let array = JByteArray::from(answer);
            let plain = env.convert_byte_array(&array).map(Zeroizing::new);
            let failed = plain.is_err().then(|| failure(env));
            zero_array(env, &array);
            plain.map_err(|_| failed.unwrap_or(io::ErrorKind::Other))
        })
    }

    fn write(&self, name: &str, blob: &[u8]) -> io::Result<()> {
        let args = [("name", Arg::Str(name)), ("blob", Arg::Bytes(blob))];
        self.call(bridge::WRITE, &args, |env, v| {
            v.v().map_err(|_| failure(env))
        })
    }

    fn read(&self, name: &str, max: i32) -> io::Result<Option<Vec<u8>>> {
        let args = [("name", Arg::Str(name)), ("max", Arg::Int(max))];
        self.call(bridge::READ, &args, bytes)
    }

    fn delete(&self, name: &str) -> io::Result<bool> {
        self.call(bridge::DELETE, &[("name", Arg::Str(name))], |env, v| {
            v.z().map_err(|_| failure(env))
        })
    }
}
