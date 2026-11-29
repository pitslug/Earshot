//! The names the Kotlin `KeystoreSecrets` object and this crate share (T10.8c): its class, its
//! static functions with their parameters (in order) and JNI signatures, the native init's
//! symbol and the Java exceptions Rust tells apart. Plain data on every target, so
//! earshot-android's `android_pins` compares them with `KeystoreSecrets.kt` on the host;
//! `android.rs` calls only these, passing named arguments that must be a method's
//! [`Method::args`] in order.

use std::io;

/// The Kotlin object's class in JNI form
/// (`app/src/main/java/io/github/pitslug/earshot/KeystoreSecrets.kt`).
pub const CLASS: &str = "io/github/pitslug/earshot/KeystoreSecrets";

/// The JNI symbol of `KeystoreSecrets.nativeInit(context: Context): Boolean` (`@JvmStatic
/// external`), which answers whether Rust is ready.
pub const NATIVE_INIT: &str = "Java_io_github_pitslug_earshot_KeystoreSecrets_nativeInit";

/// The JNI signature of [`NATIVE_INIT`].
pub const NATIVE_INIT_SIGNATURE: &str = "(Landroid/content/Context;)Z";

/// The library the Kotlin side loads before the init (earshot-android's `[lib] name`).
pub const LIBRARY: &str = "earshot_android_lib";

/// The folder below the app's `filesDir` that holds the wrapped secrets (Kotlin `DIR`; excluded
/// from backup and device transfer with the rest of the app's data by
/// `earshot_no_backup_rules.xml` and `earshot_no_backup_extraction.xml`, T10.8j).
pub const DIR: &str = "secrets";

/// The Android Keystore alias of the AES key that wraps every secret (Kotlin `ALIAS`).
pub const ALIAS: &str = "earshot-secrets-v1";

/// A static function of `KeystoreSecrets`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    /// Its name.
    pub name: &'static str,
    /// Its Kotlin parameter names, in order.
    pub params: &'static [&'static str],
    /// Its JNI signature.
    pub signature: &'static str,
}

impl Method {
    /// Whether the first parameter is the application context.
    #[must_use]
    pub fn takes_context(&self) -> bool {
        self.params.first() == Some(&CONTEXT)
    }

    /// The parameters after the context (when taken): what a call passes.
    #[must_use]
    pub fn args(&self) -> &'static [&'static str] {
        if self.takes_context() {
            &self.params[1..]
        } else {
            self.params
        }
    }

    /// Whether `names` are exactly [`Method::args`], in order: what a call passes is checked
    /// against this before anything reaches Java.
    #[must_use]
    pub fn args_match(&self, names: &[&str]) -> bool {
        self.args() == names
    }
}

/// The context parameter's name.
pub const CONTEXT: &str = "context";

/// AES-GCM encryption under the Keystore key (created on first use): the cipher's IV, then the
/// ciphertext with its tag, `aad` bound in.
pub const WRAP: Method = Method {
    name: "wrap",
    params: &["aad", "plain"],
    signature: "([B[B)[B",
};

/// AES-GCM decryption under the Keystore key of what [`WRAP`] gave, split into IV and sealed.
/// It only looks the key up: no key raises `KeyPermanentlyInvalidatedException` (`InvalidData`).
pub const UNWRAP: Method = Method {
    name: "unwrap",
    params: &["aad", "iv", "sealed"],
    signature: "([B[B[B)[B",
};

/// Writes a file of [`DIR`] (a temp file, synced, then renamed over the name).
pub const WRITE: Method = Method {
    name: "write",
    params: &[CONTEXT, "name", "blob"],
    signature: "(Landroid/content/Context;Ljava/lang/String;[B)V",
};

/// At most `max` bytes of a file of [`DIR`]; null when there is no such file.
pub const READ: Method = Method {
    name: "read",
    params: &[CONTEXT, "name", "max"],
    signature: "(Landroid/content/Context;Ljava/lang/String;I)[B",
};

/// `File.delete` of a file of [`DIR`]: whether it deleted one.
pub const DELETE: Method = Method {
    name: "delete",
    params: &[CONTEXT, "name"],
    signature: "(Landroid/content/Context;Ljava/lang/String;)Z",
};

/// Every static function Rust calls.
pub const METHODS: [Method; 5] = [WRAP, UNWRAP, WRITE, READ, DELETE];

/// The Java exceptions a call can raise that Rust tells apart, by class (most specific first),
/// and the kind each becomes: a wrapped secret that cannot be opened (a wrong tag, or a key the
/// system invalidated) is damaged, a file that went away is missing. Any other exception is
/// `Other`. Their messages are never read.
pub const EXCEPTION_KINDS: [(&str, io::ErrorKind); 3] = [
    (
        "javax/crypto/AEADBadTagException",
        io::ErrorKind::InvalidData,
    ),
    (
        "android/security/keystore/KeyPermanentlyInvalidatedException",
        io::ErrorKind::InvalidData,
    ),
    ("java/io/FileNotFoundException", io::ErrorKind::NotFound),
];

/// The kind of a thrown exception: the first of [`EXCEPTION_KINDS`] it is an instance of
/// (`is_instance(class)`), else `Other`.
pub fn exception_kind(mut is_instance: impl FnMut(&str) -> bool) -> io::ErrorKind {
    EXCEPTION_KINDS
        .iter()
        .find(|(class, _)| is_instance(class))
        .map_or(io::ErrorKind::Other, |(_, kind)| *kind)
}

/// The JNI argument types of a signature, one entry per parameter.
#[must_use]
pub fn signature_args(signature: &str) -> Vec<&str> {
    let inner = signature
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .map_or("", |(args, _)| args);
    let mut out = Vec::new();
    let mut rest = inner;
    while !rest.is_empty() {
        let dims = rest.bytes().take_while(|&b| b == b'[').count();
        let end = match rest.as_bytes().get(dims) {
            Some(b'L') => rest.find(';').map_or(rest.len(), |i| i + 1),
            Some(_) => dims + 1,
            None => rest.len(),
        };
        out.push(&rest[..end]);
        rest = &rest[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keystore_bridge_every_method_has_one_name_per_argument_and_the_context_where_jni_has_it() {
        for m in METHODS {
            let args = signature_args(m.signature);
            assert_eq!(args.len(), m.params.len(), "{}", m.name);
            assert_eq!(
                m.takes_context(),
                args.first() == Some(&"Landroid/content/Context;"),
                "{}",
                m.name
            );
            assert_eq!(m.args(), &m.params[usize::from(m.takes_context())..]);
        }
        assert_eq!(
            signature_args(NATIVE_INIT_SIGNATURE),
            ["Landroid/content/Context;"]
        );
        assert_eq!(
            NATIVE_INIT,
            format!("Java_{}_nativeInit", CLASS.replace('/', "_"))
        );
    }

    #[test]
    fn keystore_bridge_exceptions_map_by_class_most_specific_first() {
        assert_eq!(
            exception_kind(|c| c == "javax/crypto/AEADBadTagException"),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            exception_kind(|c| c == "java/io/FileNotFoundException"),
            io::ErrorKind::NotFound
        );
        assert_eq!(exception_kind(|_| false), io::ErrorKind::Other);
        // An instance of every listed class takes the first.
        assert_eq!(exception_kind(|_| true), io::ErrorKind::InvalidData);
    }

    /// The `bridge::X` each `Calls` method of `android.rs` calls, with the argument labels it
    /// passes in order (`("label", Arg::...)`).
    fn android_calls(text: &str) -> Vec<(String, Vec<String>)> {
        let body = text
            .split_once("impl Calls for JniCalls {")
            .expect("impl Calls for JniCalls")
            .1;
        body.split("\n    fn ")
            .skip(1)
            .map(|f| {
                let (_, after) = f.split_once("bridge::").expect("a bridge call");
                let name: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                let labels = f
                    .split("(\"")
                    .skip(1)
                    .filter_map(|p| p.split_once("\", Arg::").map(|(l, _)| l.to_owned()))
                    .collect();
                (name, labels)
            })
            .collect()
    }

    #[test]
    fn keystore_bridge_android_calls_pass_each_methods_arguments_by_name_and_in_order() {
        let named: [(&str, Method); 5] = [
            ("WRAP", WRAP),
            ("UNWRAP", UNWRAP),
            ("WRITE", WRITE),
            ("READ", READ),
            ("DELETE", DELETE),
        ];
        assert!(named.iter().all(|(_, m)| METHODS.contains(m)));
        let calls = android_calls(include_str!("android.rs"));
        assert_eq!(calls.len(), METHODS.len(), "one Calls method per method");
        for (name, labels) in &calls {
            let method = named
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("bridge::{name}"))
                .1;
            assert_eq!(labels, method.args(), "bridge::{name}");
        }
        let mut seen: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), METHODS.len(), "every method called once");
        // The scan sees a wrong label list.
        let wrong = "impl Calls for JniCalls {\n    fn unwrap() {\n        let args = [(\"iv\", Arg::Bytes(i)), (\"aad\", Arg::Bytes(a)), (\"sealed\", Arg::Bytes(s))];\n        self.call(bridge::UNWRAP, &args, f)\n    }\n}";
        assert_eq!(
            android_calls(wrong),
            [(
                "UNWRAP".to_owned(),
                vec!["iv".to_owned(), "aad".to_owned(), "sealed".to_owned()]
            )]
        );
        assert!(!UNWRAP.args_match(&["iv", "aad", "sealed"]));
        assert!(UNWRAP.args_match(&["aad", "iv", "sealed"]));
        assert!(READ.args_match(&["name", "max"]));
    }
}
