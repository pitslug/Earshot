//! The names the Kotlin `SafDocuments` object and this crate share (T10.5bb): its class, its
//! static functions with their JNI signatures, the columns of a row and the native init's
//! symbol. Plain data on every target, so earshot-android's `android_pins` compares them with
//! `SafDocuments.kt` on the host; `android.rs` calls only these.

/// The Kotlin object's class in JNI form (`app/src/main/java/io/github/pitslug/earshot/SafDocuments.kt`).
pub const CLASS: &str = "io/github/pitslug/earshot/SafDocuments";

/// The JNI symbol of `SafDocuments.nativeInit(context: Context)` (`@JvmStatic external`).
pub const NATIVE_INIT: &str = "Java_io_github_pitslug_earshot_SafDocuments_nativeInit";

/// `treeDocumentId(tree: String): String`: `DocumentsContract.getTreeDocumentId`.
pub const TREE_DOCUMENT_ID: (&str, &str) =
    ("treeDocumentId", "(Ljava/lang/String;)Ljava/lang/String;");

/// `query(context, tree, doc): Array<String?>`: one document's row (`buildDocumentUriUsingTree`).
pub const QUERY: (&str, &str) = (
    "query",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)[Ljava/lang/String;",
);

/// `children(context, tree, dir): Array<String?>`: the rows of a folder
/// (`buildChildDocumentsUriUsingTree`).
pub const CHILDREN: (&str, &str) = (
    "children",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)[Ljava/lang/String;",
);

/// `create(context, tree, dir, mime, name): String?`: `createDocument`, the new document's id
/// (null when the provider made nothing).
pub const CREATE: (&str, &str) = (
    "create",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
);

/// `rename(context, tree, doc, name): String?`: `renameDocument`, the document's id after it
/// (null when the provider moved nothing).
pub const RENAME: (&str, &str) = (
    "rename",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
);

/// `delete(context, tree, doc): Boolean`: `deleteDocument`.
pub const DELETE: (&str, &str) = (
    "delete",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z",
);

/// `read(context, tree, doc, max: Int): ByteArray`: at most `max` bytes from the start of the
/// file (`openInputStream`).
pub const READ: (&str, &str) = (
    "read",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;I)[B",
);

/// `write(context, tree, doc, content: ByteArray)`: `openFileDescriptor` mode `"w"`, written,
/// synced, closed.
pub const WRITE: (&str, &str) = (
    "write",
    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;[B)V",
);

/// Every static function Rust calls, as (name, JNI signature).
pub const METHODS: [(&str, &str); 8] = [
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
