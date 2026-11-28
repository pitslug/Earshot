//! The JNI side of the vault's documents (T10.5bb): the native init of
//! `io.github.pitslug.earshot.SafDocuments` and [`JniCalls`], the [`Calls`] over that object's
//! static functions. All of this crate's `unsafe` (the exported symbol), Android only.
//!
//! The Kotlin object declares (SafDocuments.kt):
//!
//! ```kotlin
//! @JvmStatic external fun nativeInit(context: Context)
//! ```
//!
//! and one `@JvmStatic` function per [`bridge::METHODS`] entry. `nativeInit` keeps the Java VM,
//! the `SafDocuments` class (found from inside the native call, where the app's class loader
//! resolves it; a thread Rust attaches later would only see the system's classes) and the
//! application context (asked of the context it is handed, so an activity is never held). Its
//! caller is the vault plugin's `load` (T10.5bc); until then nothing calls it, and every call
//! answers `Other` ("not ready").
//!
//! A call attaches the current thread for its duration (a thread the JVM already knows stays
//! attached), works inside a local reference frame (and one per array element), and leaves no
//! Java exception pending: a call that raised one clears it and reads only its class
//! ([`exception_kind`]), never its message, which can hold a document's name.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use jni::errors::Result as JniResult;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JObjectArray, JString, JValue};
use jni::{JNIEnv, JavaVM};

use crate::bridge;
use crate::provider::{Calls, TreeDocuments, exception_kind};

/// The words of every error a Java exception or a failed JNI call becomes.
const JAVA_FAILED: &str = "the document provider raised an error";
/// Before `nativeInit`.
const NOT_READY: &str = "the vault is not ready on this phone";
/// The thread could not be attached to the Java VM.
const NO_THREAD: &str = "the vault could not be reached from this thread";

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

/// `SafDocuments.nativeInit(context)`: keeps the VM, the class and the application context.
/// Only the first call that succeeds counts (the application context is the process's).
//
// SAFETY: the JVM resolves `nativeInit` of `io.github.pitslug.earshot.SafDocuments` to exactly
// this symbol by JNI's `Java_<class>_<method>` mangling, and no other symbol of the process has
// this name. earshot-android's test `android_pins::pins_saf_documents_jni_names_and_signatures`
// pins the class, the method and its Kotlin signature against this function and
// `bridge::NATIVE_INIT`. It is a `@JvmStatic` function of a Kotlin `object`, so the JVM calls it
// with `JNIEnv*`, the declaring `jclass` and the `jobject` context, in this order. `JNIEnv`,
// `JClass` and `JObject` are `#[repr(transparent)]` wrappers of those pointers in `jni` 0.21,
// whose documented pattern this is, and the references they hold are local to this call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_pitslug_earshot_SafDocuments_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    context: JObject<'local>,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if JVM.get().is_none()
            && let Ok(jvm) = init(&mut env, &context)
        {
            let _ = JVM.set(jvm);
        }
    }));
    clear_exception(&mut env);
}

fn init(env: &mut JNIEnv<'_>, context: &JObject<'_>) -> JniResult<Jvm> {
    let vm = env.get_java_vm()?;
    let class = env.find_class(bridge::CLASS)?;
    let app = env
        .call_method(
            context,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        )?
        .l()?;
    if app.is_null() {
        return Err(jni::errors::Error::NullPtr("application context"));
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

/// The documents of the tree `tree_uri` (a tree URI the person granted with the system folder
/// picker), over JNI.
#[must_use]
pub fn tree_documents(tree_uri: impl Into<String>) -> TreeDocuments<JniCalls> {
    TreeDocuments::new(JniCalls {
        tree: tree_uri.into(),
    })
}

/// [`Calls`] over the Kotlin `SafDocuments` object, on the tree it names.
#[derive(Debug)]
pub struct JniCalls {
    tree: String,
}

/// Arguments of a call besides the context and the tree.
enum Arg<'a> {
    Str(&'a str),
    Int(i32),
    Bytes(&'a [u8]),
}

impl JniCalls {
    /// Calls the static function `method` with the context (unless `context` is false), the
    /// tree and `args`, and turns its result into plain Rust with `out` inside the call's
    /// local frame.
    fn call<T>(
        &self,
        method: (&str, &str),
        context: bool,
        args: &[Arg<'_>],
        out: impl FnOnce(&mut JNIEnv<'_>, jni::objects::JValueOwned<'_>) -> JniResult<T>,
    ) -> io::Result<T> {
        let jvm = JVM.get().ok_or_else(|| io::Error::other(NOT_READY))?;
        let mut guard = jvm
            .vm
            .attach_current_thread()
            .map_err(|_| io::Error::other(NO_THREAD))?;
        let env: &mut JNIEnv<'_> = &mut guard;
        let result: JniResult<Result<T, io::ErrorKind>> = env.with_local_frame(CALL_FRAME, |env| {
            let run = |env: &mut JNIEnv<'_>| -> JniResult<T> {
                let mut objects: Vec<JObject<'_>> = Vec::with_capacity(args.len() + 1);
                objects.push(env.new_string(&self.tree)?.into());
                for arg in args {
                    match arg {
                        Arg::Str(s) => objects.push(env.new_string(s)?.into()),
                        Arg::Bytes(b) => objects.push(env.byte_array_from_slice(b)?.into()),
                        Arg::Int(_) => {}
                    }
                }
                let mut values: Vec<JValue<'_, '_>> = Vec::with_capacity(args.len() + 2);
                if context {
                    values.push(JValue::Object(jvm.context.as_obj()));
                }
                values.push(JValue::Object(&objects[0]));
                let mut next = 1;
                for arg in args {
                    match arg {
                        Arg::Int(i) => values.push(JValue::Int(*i)),
                        Arg::Str(_) | Arg::Bytes(_) => {
                            values.push(JValue::Object(&objects[next]));
                            next += 1;
                        }
                    }
                }
                let class: &JClass<'_> = jvm.class.as_obj().into();
                let value = env.call_static_method(class, method.0, method.1, &values)?;
                out(env, value)
            };
            Ok(match run(env) {
                Ok(v) => Ok(v),
                Err(_) => Err(take_exception(env).unwrap_or(io::ErrorKind::Other)),
            })
        });
        let kind = match result {
            Ok(Ok(v)) => return Ok(v),
            Ok(Err(kind)) => kind,
            // The frame could not be pushed (an `OutOfMemoryError` is pending).
            Err(_) => take_exception(env).unwrap_or(io::ErrorKind::Other),
        };
        clear_exception(env);
        Err(io::Error::new(kind, JAVA_FAILED))
    }
}

/// A Java `String[]` as Rust strings (null elements as `None`), each element in its own frame.
fn strings(env: &mut JNIEnv<'_>, value: JObject<'_>) -> JniResult<Vec<Option<String>>> {
    if value.is_null() {
        return Err(jni::errors::Error::NullPtr("rows"));
    }
    let array = JObjectArray::from(value);
    let len = env.get_array_length(&array)?;
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    for i in 0..len {
        let cell = env.with_local_frame(ELEMENT_FRAME, |env| -> JniResult<Option<String>> {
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
        self.call(bridge::TREE_DOCUMENT_ID, false, &[], |env, v| {
            string(env, v.l()?)?.ok_or(jni::errors::Error::NullPtr("tree document id"))
        })
    }

    fn query(&self, doc: &str) -> io::Result<Vec<Option<String>>> {
        self.call(bridge::QUERY, true, &[Arg::Str(doc)], |env, v| {
            strings(env, v.l()?)
        })
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Option<String>>> {
        self.call(bridge::CHILDREN, true, &[Arg::Str(dir)], |env, v| {
            strings(env, v.l()?)
        })
    }

    fn create(&self, dir: &str, mime: &str, name: &str) -> io::Result<Option<String>> {
        let args = [Arg::Str(dir), Arg::Str(mime), Arg::Str(name)];
        self.call(bridge::CREATE, true, &args, |env, v| string(env, v.l()?))
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Option<String>> {
        let args = [Arg::Str(doc), Arg::Str(name)];
        self.call(bridge::RENAME, true, &args, |env, v| string(env, v.l()?))
    }

    fn delete(&self, doc: &str) -> io::Result<bool> {
        self.call(bridge::DELETE, true, &[Arg::Str(doc)], |_, v| v.z())
    }

    fn read(&self, doc: &str, max: i32) -> io::Result<Vec<u8>> {
        let args = [Arg::Str(doc), Arg::Int(max)];
        self.call(bridge::READ, true, &args, |env, v| {
            let bytes = v.l()?;
            if bytes.is_null() {
                return Err(jni::errors::Error::NullPtr("content"));
            }
            env.convert_byte_array(JByteArray::from(bytes))
        })
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        let args = [Arg::Str(doc), Arg::Bytes(content)];
        self.call(bridge::WRITE, true, &args, |_, v| v.v())
    }
}
