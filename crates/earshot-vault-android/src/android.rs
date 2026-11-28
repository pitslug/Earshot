//! The JNI side of the vault's documents (T10.5bb): the native init of
//! `io.github.pitslug.earshot.SafDocuments` and [`JniCalls`], the [`Calls`] over that object's
//! static functions. All of this crate's `unsafe` (the exported symbol), Android only.
//!
//! The Kotlin object declares (SafDocuments.kt):
//!
//! ```kotlin
//! @JvmStatic external fun nativeInit(context: Context): Boolean
//! ```
//!
//! and one `@JvmStatic` function per [`bridge::METHODS`] entry. `nativeInit` keeps the Java VM,
//! the `SafDocuments` class it is called on (a thread Rust attaches later finds only the
//! system's classes by name) and the application context (asked of the context it is handed,
//! so an activity is never held), and answers whether Rust is ready. Its caller is the vault
//! plugin's `load` (T10.5bc); until then nothing calls it, and every call answers `Other` ("not
//! ready").
//!
//! # Threads
//!
//! Every call is a blocking binder call into the document provider: an export never runs on
//! Android's main thread. A call attaches its thread to the Java VM for its own duration
//! (a thread the VM already knows stays attached); a caller running a whole export holds one
//! [`Attachment`] ([`attach`]) so the calls inside it attach nothing.
//!
//! # Exceptions and frames
//!
//! A call works inside a local reference frame (and one per array element). The work inside a
//! frame runs under `catch_unwind`, so a panic cannot leave a frame pushed, and a call that
//! raised a Java exception clears it and reads only its class ([`exception_kind`]), never its
//! message, which can hold a document's name. A [`ClearOnDrop`] guard, declared after the
//! thread's attachment so it drops first, clears any exception still pending however the call
//! ends.

use std::fmt;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::errors::{Error as JniError, JniError as JniCode, Result as JniResult};
use jni::objects::{
    GlobalRef, JByteArray, JClass, JObject, JObjectArray, JString, JValue, JValueOwned,
};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};
use jni::{AttachGuard, JNIEnv, JavaVM};

use crate::bridge::{self, Method};
use crate::provider::{Calls, TreeDocuments, exception_kind};

/// The words of every error a Java exception or a failed JNI call becomes.
const JAVA_FAILED: &str = "the document provider raised an error";
/// Before `nativeInit`.
const NOT_READY: &str = "the vault is not ready on this phone";
/// The thread could not be attached to the Java VM.
const NO_THREAD: &str = "the vault could not be reached from this thread";
/// A call whose arguments are not its Kotlin function's (a programming error).
const WRONG_ARGS: &str = "the vault's call does not match its Kotlin function";

/// Local references a call needs at most at once (its strings and its result), and one array
/// element (its string and the class `get_string` looks up).
const CALL_FRAME: i32 = 16;
const ELEMENT_FRAME: i32 = 4;

/// What `nativeInit` hands Rust.
struct Jvm {
    vm: JavaVM,
    class: GlobalRef,
    context: GlobalRef,
}

static JVM: OnceLock<Jvm> = OnceLock::new();

/// `SafDocuments.nativeInit(context)`: keeps the VM, the class and the application context, and
/// answers whether Rust is ready (true also when an earlier call already made it so).
//
// SAFETY: the JVM resolves `nativeInit` of `io.github.pitslug.earshot.SafDocuments` to exactly
// this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the process has
// this name. earshot-android's test `android_pins::saf::pins_saf_documents_jni_names_and_signatures`
// pins the class, the method and its Kotlin signature against this function and
// `bridge::NATIVE_INIT` / `bridge::NATIVE_INIT_SIGNATURE`. It is a `@JvmStatic` function of a
// Kotlin `object`, so the JVM calls it with `JNIEnv*`, the declaring `jclass` and the `jobject`
// context, in this order, and takes a `jboolean` back. `JNIEnv`, `JClass` and `JObject` are
// `#[repr(transparent)]` wrappers of those pointers in `jni` 0.21, whose documented pattern this
// is, and the references they hold are local to this call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_SafDocuments_nativeInit<'local>(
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
/// (a return, an error, a panic). Declare it after the thread's [`AttachGuard`] so it drops
/// first, while the thread is still attached.
pub struct ClearOnDrop<'vm>(&'vm JavaVM);

impl<'vm> ClearOnDrop<'vm> {
    /// A guard over the VM `vm`.
    #[must_use]
    pub fn new(vm: &'vm JavaVM) -> Self {
        ClearOnDrop(vm)
    }
}

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        if let Ok(mut env) = self.0.get_env() {
            clear_exception(&mut env);
        }
    }
}

/// Takes the pending exception, if any, and returns its kind ([`exception_kind`]).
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
    Some(exception_kind(|class| {
        let is = env.is_instance_of(&thrown, class).unwrap_or(false);
        // `is_instance_of` looks the class up; a class this Android lacks raises an error.
        clear_exception(env);
        is
    }))
}

/// Runs `f` inside a local frame of `capacity` references, under `catch_unwind`: the frame is
/// popped whether `f` returns, fails or panics (a panic is an error).
fn in_frame<T>(
    env: &mut JNIEnv<'_>,
    capacity: i32,
    f: impl FnOnce(&mut JNIEnv<'_>) -> JniResult<T>,
) -> JniResult<T> {
    env.with_local_frame(capacity, |env| {
        catch_unwind(AssertUnwindSafe(|| f(env)))
            .unwrap_or(Err(JniError::JniCall(JniCode::Unknown)))
    })
}

/// The current thread attached to the Java VM until dropped: hold one around a whole export so
/// its calls attach nothing themselves. Never on Android's main thread (module docs).
pub struct Attachment {
    _guard: AttachGuard<'static>,
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attachment").finish_non_exhaustive()
    }
}

/// Attaches the current thread for as long as the [`Attachment`] lives (a thread already
/// attached stays so after it).
///
/// # Errors
/// `Other` before `nativeInit`, or when the thread cannot be attached.
pub fn attach() -> io::Result<Attachment> {
    let jvm = JVM.get().ok_or_else(|| io::Error::other(NOT_READY))?;
    let guard = jvm
        .vm
        .attach_current_thread()
        .map_err(|_| io::Error::other(NO_THREAD))?;
    Ok(Attachment { _guard: guard })
}

/// The documents of the tree `tree_uri` (a tree URI the person granted with the system folder
/// picker), over JNI.
#[must_use]
pub fn tree_documents(tree_uri: impl Into<String>) -> TreeDocuments<JniCalls> {
    TreeDocuments::new(JniCalls {
        tree: tree_uri.into(),
    })
}

/// [`Calls`] over the Kotlin `SafDocuments` object, on the tree it names.
pub struct JniCalls {
    tree: String,
}

/// Leaves the tree URI out: it names the person's folder.
impl fmt::Debug for JniCalls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniCalls").finish_non_exhaustive()
    }
}

/// An argument of a call besides the context and the tree.
enum Arg<'a> {
    Str(&'a str),
    Int(i32),
    Bytes(&'a [u8]),
}

impl JniCalls {
    /// Calls the static function `method` with the context (when it takes one), the tree and
    /// `args`, which must be its [`Method::args`] by name and in order, and turns its result
    /// into plain Rust with `out` inside the call's local frame.
    fn call<T>(
        &self,
        method: Method,
        args: &[(&str, Arg<'_>)],
        out: impl FnOnce(&mut JNIEnv<'_>, JValueOwned<'_>) -> JniResult<T>,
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
        let _clear = ClearOnDrop::new(&jvm.vm);
        let env: &mut JNIEnv<'_> = &mut guard;
        let run = |env: &mut JNIEnv<'_>| -> JniResult<T> {
            let mut objects: Vec<JObject<'_>> = Vec::with_capacity(args.len() + 1);
            objects.push(env.new_string(&self.tree)?.into());
            for (_, arg) in args {
                match arg {
                    Arg::Str(s) => objects.push(env.new_string(s)?.into()),
                    Arg::Bytes(b) => objects.push(env.byte_array_from_slice(b)?.into()),
                    Arg::Int(_) => {}
                }
            }
            let mut values: Vec<JValue<'_, '_>> = Vec::with_capacity(args.len() + 2);
            if method.takes_context() {
                values.push(JValue::Object(jvm.context.as_obj()));
            }
            values.push(JValue::Object(&objects[0]));
            let mut next = 1;
            for (_, arg) in args {
                match arg {
                    Arg::Int(i) => values.push(JValue::Int(*i)),
                    Arg::Str(_) | Arg::Bytes(_) => {
                        values.push(JValue::Object(&objects[next]));
                        next += 1;
                    }
                }
            }
            let class: &JClass<'_> = jvm.class.as_obj().into();
            let value = env.call_static_method(class, method.name, method.signature, &values);
            match value {
                Ok(v) => out(env, v),
                Err(e) => Err(e),
            }
        };
        // The exception is taken inside the frame, so its reference goes with the frame (an
        // export-long `Attachment` would otherwise keep one per failing call).
        let result: JniResult<Result<T, io::ErrorKind>> = env.with_local_frame(CALL_FRAME, |env| {
            let r = catch_unwind(AssertUnwindSafe(|| run(env)))
                .unwrap_or(Err(JniError::JniCall(JniCode::Unknown)));
            Ok(r.map_err(|_| take_exception(env).unwrap_or(io::ErrorKind::Other)))
        });
        let kind = match result {
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(kind)) => kind,
            // The frame could not be pushed (an `OutOfMemoryError` is pending).
            Err(_) => take_exception(env).unwrap_or(io::ErrorKind::Other),
        };
        Err(io::Error::new(kind, JAVA_FAILED))
    }
}

/// A Java `String[]` as Rust strings (null elements as `None`), each element in its own frame.
fn strings(env: &mut JNIEnv<'_>, value: JObject<'_>) -> JniResult<Vec<Option<String>>> {
    if value.is_null() {
        return Err(JniError::NullPtr("rows"));
    }
    let array = JObjectArray::from(value);
    let len = env.get_array_length(&array)?;
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    for i in 0..len {
        let cell = in_frame(env, ELEMENT_FRAME, |env| {
            let item = env.get_object_array_element(&array, i)?;
            if item.is_null() {
                return Ok(None);
            }
            let item = JString::from(item);
            let text: String = env.get_string(&item)?.into();
            Ok(Some(text))
        })?;
        out.push(cell);
    }
    Ok(out)
}

/// A Java `String` that may be null.
fn string(env: &mut JNIEnv<'_>, value: JObject<'_>) -> JniResult<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    let value = JString::from(value);
    Ok(Some(env.get_string(&value)?.into()))
}

impl Calls for JniCalls {
    fn tree_document_id(&self) -> io::Result<String> {
        self.call(bridge::TREE_DOCUMENT_ID, &[], |env, v| {
            string(env, v.l()?)?.ok_or(JniError::NullPtr("tree document id"))
        })
    }

    fn query(&self, doc: &str) -> io::Result<Vec<Option<String>>> {
        self.call(bridge::QUERY, &[("doc", Arg::Str(doc))], |env, v| {
            strings(env, v.l()?)
        })
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Option<String>>> {
        self.call(bridge::CHILDREN, &[("dir", Arg::Str(dir))], |env, v| {
            strings(env, v.l()?)
        })
    }

    fn create(&self, dir: &str, mime: &str, name: &str) -> io::Result<Option<String>> {
        let args = [
            ("dir", Arg::Str(dir)),
            ("mime", Arg::Str(mime)),
            ("name", Arg::Str(name)),
        ];
        self.call(bridge::CREATE, &args, |env, v| string(env, v.l()?))
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Option<String>> {
        let args = [("doc", Arg::Str(doc)), ("name", Arg::Str(name))];
        self.call(bridge::RENAME, &args, |env, v| string(env, v.l()?))
    }

    fn delete(&self, doc: &str) -> io::Result<bool> {
        self.call(bridge::DELETE, &[("doc", Arg::Str(doc))], |_, v| v.z())
    }

    fn read(&self, doc: &str, max: i32) -> io::Result<Vec<u8>> {
        let args = [("doc", Arg::Str(doc)), ("max", Arg::Int(max))];
        self.call(bridge::READ, &args, |env, v| {
            let bytes = v.l()?;
            if bytes.is_null() {
                return Err(JniError::NullPtr("content"));
            }
            env.convert_byte_array(JByteArray::from(bytes))
        })
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        let args = [("doc", Arg::Str(doc)), ("content", Arg::Bytes(content))];
        self.call(bridge::WRITE, &args, |_, v| v.v())
    }
}
