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

    #[test]
    fn bridge_a_call_must_pass_the_arguments_by_name_and_in_order() {
        assert!(CREATE.args_match(&["dir", "mime", "name"]));
        assert!(!CREATE.args_match(&["dir", "name", "mime"]));
        assert!(!CREATE.args_match(&["dir", "mime"]));
        assert!(TREE_DOCUMENT_ID.args_match(&[]));
        assert!(READ.args_match(&["doc", "max"]));
    }
}
