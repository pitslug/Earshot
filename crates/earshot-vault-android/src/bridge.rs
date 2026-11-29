//! The names the Kotlin `SafDocuments` object and this crate share (T10.5bb): its class, its
//! static functions with their parameters (in order) and JNI signatures, the columns of a row
//! and the native init's symbol. Plain data on every target, so earshot-android's
//! `android_pins` compares them with `SafDocuments.kt` on the host; `android.rs` calls only
//! these, passing named arguments that must be a method's [`Method::args`] in order.

/// The Kotlin object's class in JNI form
/// (`app/src/main/java/io/github/pitslug/earshot/SafDocuments.kt`).
pub const CLASS: &str = "io/github/pitslug/earshot/SafDocuments";

/// The JNI symbol of `SafDocuments.nativeInit(context: Context): Boolean` (`@JvmStatic
/// external`), which answers whether Rust is ready.
pub const NATIVE_INIT: &str = "Java_io_github_pitslug_earshot_SafDocuments_nativeInit";

/// The JNI signature of [`NATIVE_INIT`].
pub const NATIVE_INIT_SIGNATURE: &str = "(Landroid/content/Context;)Z";

/// A static function of `SafDocuments`.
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

    /// The parameters after the context (when taken) and the tree: what a call passes.
    #[must_use]
    pub fn args(&self) -> &'static [&'static str] {
        let rest = if self.takes_context() {
            &self.params[1..]
        } else {
            self.params
        };
        match rest.split_first() {
            Some((&TREE, args)) => args,
            _ => rest,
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
/// The tree URI parameter's name.
pub const TREE: &str = "tree";

/// `DocumentsContract.getTreeDocumentId`.
pub const TREE_DOCUMENT_ID: Method = Method {
    name: "treeDocumentId",
    params: &[TREE],
    signature: "(Ljava/lang/String;)Ljava/lang/String;",
};

/// One document's row (`buildDocumentUriUsingTree`).
pub const QUERY: Method = Method {
    name: "query",
    params: &[CONTEXT, TREE, "doc"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)[Ljava/lang/String;",
};

/// The rows of a folder (`buildChildDocumentsUriUsingTree`).
pub const CHILDREN: Method = Method {
    name: "children",
    params: &[CONTEXT, TREE, "dir"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)[Ljava/lang/String;",
};

/// `createDocument`: the new document's id (null when the provider made nothing).
pub const CREATE: Method = Method {
    name: "create",
    params: &[CONTEXT, TREE, "dir", "mime", "name"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
};

/// `renameDocument`: the document's id after it (null when the provider moved nothing).
pub const RENAME: Method = Method {
    name: "rename",
    params: &[CONTEXT, TREE, "doc", "name"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
};

/// `deleteDocument`.
pub const DELETE: Method = Method {
    name: "delete",
    params: &[CONTEXT, TREE, "doc"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z",
};

/// At most `max` bytes from the start of the file (`openInputStream`).
pub const READ: Method = Method {
    name: "read",
    params: &[CONTEXT, TREE, "doc", "max"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;I)[B",
};

/// `openFileDescriptor` mode `"w"`, written, synced, closed.
pub const WRITE: Method = Method {
    name: "write",
    params: &[CONTEXT, TREE, "doc", "content"],
    signature: "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;[B)V",
};

/// Every static function Rust calls.
pub const METHODS: [Method; 8] = [
    TREE_DOCUMENT_ID,
    QUERY,
    CHILDREN,
    CREATE,
    RENAME,
    DELETE,
    READ,
    WRITE,
];

/// The `DocumentsContract.Document` constants of a row's columns, in the order `SafDocuments`
/// gives them (`COLUMNS`): each row is this many strings, null where the provider gives none.
pub const COLUMNS: [&str; 5] = [
    "COLUMN_DOCUMENT_ID",
    "COLUMN_DISPLAY_NAME",
    "COLUMN_MIME_TYPE",
    "COLUMN_SIZE",
    "COLUMN_LAST_MODIFIED",
];

/// `DocumentsContract.Document.MIME_TYPE_DIR`: a folder's MIME type.
pub const MIME_DIR: &str = "vnd.android.document/directory";

/// The MIME type files are created with: no extension is added to the name.
pub const MIME_FILE: &str = "application/octet-stream";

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
    fn bridge_signature_args_read_each_type() {
        assert_eq!(
            signature_args("(Landroid/content/Context;I[B[Ljava/lang/String;)V"),
            [
                "Landroid/content/Context;",
                "I",
                "[B",
                "[Ljava/lang/String;"
            ]
        );
        assert!(signature_args("()V").is_empty());
    }

    #[test]
    fn bridge_every_method_has_one_name_per_argument_and_the_context_where_jni_has_it() {
        for m in METHODS {
            let args = signature_args(m.signature);
            assert_eq!(args.len(), m.params.len(), "{}", m.name);
            assert_eq!(
                m.takes_context(),
                args.first() == Some(&"Landroid/content/Context;"),
                "{}",
                m.name
            );
            let tree_at = usize::from(m.takes_context());
            assert_eq!(m.params[tree_at], TREE, "{}", m.name);
            assert_eq!(args[tree_at], "Ljava/lang/String;", "{}", m.name);
            assert_eq!(m.args(), &m.params[tree_at + 1..], "{}", m.name);
        }
        assert_eq!(
            signature_args(NATIVE_INIT_SIGNATURE),
            ["Landroid/content/Context;"]
        );
    }

    /// What the scan of `android.rs` reads: its text with every `#[cfg(test)]` item blanked,
    /// everything else as it was (T10.8k).
    fn shipped(source: &str) -> String {
        crate::source_scan::without_test_items(source)
    }

    /// For each `Calls` method of `android.rs`, in order: the `bridge::X` it calls with the
    /// argument labels it passes in order (`("label", Arg::...)`), or `None` for a method with no
    /// bridge call.
    fn android_calls(text: &str) -> Vec<Option<(String, Vec<String>)>> {
        let body = text
            .split_once("impl Calls for JniCalls {")
            .expect("impl Calls for JniCalls")
            .1;
        body.split("\n    fn ")
            .skip(1)
            .map(|f| {
                let (_, after) = f.split_once("bridge::")?;
                let name: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                let labels = f
                    .split("(\"")
                    .skip(1)
                    .filter_map(|p| p.split_once("\", Arg::").map(|(l, _)| l.to_owned()))
                    .collect();
                Some((name, labels))
            })
            .collect()
    }

    /// Every `Calls` method of `text` with its bridge call; panics on a method with none, which
    /// would reach Kotlin outside the pinned bridge.
    fn bridge_calls(text: &str) -> Vec<(String, Vec<String>)> {
        android_calls(text)
            .into_iter()
            .enumerate()
            .map(|(i, c)| c.unwrap_or_else(|| panic!("Calls method {i} makes no bridge call")))
            .collect()
    }

    /// The call scan, through its own matcher on what it reads, sees a bridge call placed in a
    /// method after each kind of test-only item, once (T10.8k). The planted items include
    /// methods with no bridge call, so only this control leaves them out.
    #[test]
    fn bridge_android_call_scan_finds_shipped_code_after_test_items() {
        let line =
            "self.call(bridge::READ, &[(\"doc\", Arg::Str(d)), (\"max\", Arg::Long(m))], f);";
        for planted in crate::source_scan::after_test_items(line) {
            // As `android.rs` holds them: methods indented inside the impl.
            let indented: String = planted.lines().map(|l| format!("    {l}\n")).collect();
            let text = format!("impl Calls for JniCalls {{\n{indented}}}\n");
            let found: Vec<_> = android_calls(&shipped(&text))
                .into_iter()
                .flatten()
                .collect();
            assert_eq!(
                found,
                [("READ".to_owned(), vec!["doc".to_owned(), "max".to_owned()])],
                "{text}"
            );
        }
    }

    #[test]
    fn bridge_android_calls_pass_each_methods_arguments_by_name_and_in_order() {
        let named: [(&str, Method); 8] = [
            ("TREE_DOCUMENT_ID", TREE_DOCUMENT_ID),
            ("QUERY", QUERY),
            ("CHILDREN", CHILDREN),
            ("CREATE", CREATE),
            ("RENAME", RENAME),
            ("DELETE", DELETE),
            ("READ", READ),
            ("WRITE", WRITE),
        ];
        assert!(named.iter().all(|(_, m)| METHODS.contains(m)));
        let calls = bridge_calls(&shipped(include_str!("android.rs")));
        assert_eq!(
            calls.len(),
            METHODS.len(),
            "one Calls method per bridge method"
        );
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
        assert_eq!(seen.len(), METHODS.len(), "every bridge method called once");
        // The scan sees a wrong label list.
        let wrong = "impl Calls for JniCalls {\n    fn create() {\n        let args = [(\"dir\", Arg::Str(d)), (\"name\", Arg::Str(n)), (\"mime\", Arg::Str(m))];\n        self.call(bridge::CREATE, &args, f)\n    }\n}";
        assert_eq!(
            bridge_calls(wrong),
            [(
                "CREATE".to_owned(),
                vec!["dir".to_owned(), "name".to_owned(), "mime".to_owned()]
            )]
        );
        assert!(!CREATE.args_match(&["dir", "name", "mime"]));
        // The scan refuses a method that reaches Kotlin without a bridge call.
        let unbridged = "impl Calls for JniCalls {\n    fn create() {\n        self.call(bridge::CREATE, &args, f)\n    }\n    fn other() {\n        self.raw_call(\"other\", f)\n    }\n}";
        assert_eq!(android_calls(unbridged)[1], None);
        assert!(std::panic::catch_unwind(|| bridge_calls(unbridged)).is_err());
    }

    #[test]
    fn bridge_a_call_must_pass_the_arguments_by_name_and_in_order() {
        assert!(CREATE.args_match(&["dir", "mime", "name"]));
        assert!(!CREATE.args_match(&["dir", "name", "mime"]));
        assert!(!CREATE.args_match(&["dir", "mime"]));
        assert!(TREE_DOCUMENT_ID.args_match(&[]));
        assert!(READ.args_match(&["doc", "max"]));
    }
}
