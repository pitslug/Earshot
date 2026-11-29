//! The vault's documents (T10.5bb): the Kotlin `SafDocuments` object against
//! earshot-vault-android's `bridge` and `android.rs`.

use earshot_vault_android::bridge;

use super::{KOTLIN_DIR, external_funs, kotlin_body, read};

fn saf_documents() -> String {
    read(&format!("{KOTLIN_DIR}/SafDocuments.kt"))
}

/// The JNI type of a Kotlin type as `SafDocuments` writes its parameters and results.
pub(super) fn jni_type(kotlin: &str) -> &'static str {
    match kotlin {
        "Context" => "Landroid/content/Context;",
        "String" | "String?" => "Ljava/lang/String;",
        "Int" => "I",
        "Long" => "J",
        "Boolean" => "Z",
        "ByteArray" | "ByteArray?" => "[B",
        "Array<String?>" => "[Ljava/lang/String;",
        "Unit" => "V",
        other => panic!("no JNI type for {other}"),
    }
}

/// A `@JvmStatic` function as declared: its name, parameter names in order, JNI signature and
/// whether it is `external`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Declared {
    pub(super) name: String,
    pub(super) params: Vec<String>,
    pub(super) signature: String,
    pub(super) external: bool,
}

/// The functions annotated `@JvmStatic` (the line before) in a Kotlin file, `external` ones
/// included.
pub(super) fn jvm_static_funs(text: &str) -> Vec<Declared> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    lines
        .windows(2)
        .filter(|w| w[0] == "@JvmStatic")
        .map(|w| {
            let (decl, external) = match w[1].strip_prefix("external fun ") {
                Some(d) => (d, true),
                None => (
                    w[1].strip_prefix("fun ").expect("fun after @JvmStatic"),
                    false,
                ),
            };
            let decl = decl.strip_suffix(" {").unwrap_or(decl);
            let open = decl.find('(').expect("(");
            let close = decl.find(')').expect(")");
            let name = &decl[..open];
            let params: Vec<(&str, &str)> = decl[open + 1..close]
                .split(", ")
                .filter(|p| !p.is_empty())
                .map(|p| p.split_once(": ").expect("NAME: TYPE"))
                .collect();
            let types: String = params.iter().map(|p| jni_type(p.1)).collect();
            let ret = decl[close + 1..].strip_prefix(": ").unwrap_or("Unit");
            Declared {
                name: name.to_owned(),
                params: params.iter().map(|p| p.0.to_owned()).collect(),
                signature: format!("({types}){}", jni_type(ret)),
                external,
            }
        })
        .collect()
}

#[test]
fn pins_kotlin_signature_parser_reads_types_in_order() {
    let funs = jvm_static_funs(
        "  @JvmStatic\n  fun a(c: Context, n: Int, b: ByteArray): String? {\n  @JvmStatic\n  external fun b(x: Long)\n  fun c(): Boolean {",
    );
    assert_eq!(
        funs,
        [
            Declared {
                name: "a".to_owned(),
                params: vec!["c".to_owned(), "n".to_owned(), "b".to_owned()],
                signature: "(Landroid/content/Context;I[B)Ljava/lang/String;".to_owned(),
                external: false,
            },
            Declared {
                name: "b".to_owned(),
                params: vec!["x".to_owned()],
                signature: "(J)V".to_owned(),
                external: true,
            },
        ]
    );
}

#[test]
fn pins_saf_documents_jni_names_and_signatures() {
    let kotlin = saf_documents();
    let package = "io.github.pitslug.earshot";
    assert!(kotlin.lines().any(|l| l == format!("package {package}")));
    assert!(kotlin.lines().any(|l| l == "object SafDocuments {"));
    assert_eq!(
        bridge::CLASS,
        format!("{}/SafDocuments", package.replace('.', "/"))
    );
    let funs = jvm_static_funs(&kotlin);
    // One native function: the init, taking the context and answering whether Rust is ready.
    let natives: Vec<&Declared> = funs.iter().filter(|f| f.external).collect();
    assert_eq!(natives.len(), 1);
    assert_eq!(natives[0].name, "nativeInit");
    assert_eq!(natives[0].signature, bridge::NATIVE_INIT_SIGNATURE);
    assert_eq!(natives[0].params, [bridge::CONTEXT]);
    assert_eq!(
        external_funs(&kotlin),
        ["nativeInit(context: Context): Boolean"]
    );
    // Every other static function is one Rust calls: its name, its parameters by name and in
    // order (so Rust's argument order, which `bridge::Method::args` checks at each call, is
    // Kotlin's), and its signature.
    let mut called: Vec<(String, Vec<String>, String)> = funs
        .iter()
        .filter(|f| !f.external)
        .map(|f| (f.name.clone(), f.params.clone(), f.signature.clone()))
        .collect();
    called.sort();
    let mut expected: Vec<(String, Vec<String>, String)> = bridge::METHODS
        .iter()
        .map(|m| {
            (
                m.name.to_owned(),
                m.params.iter().map(|p| (*p).to_owned()).collect(),
                m.signature.to_owned(),
            )
        })
        .collect();
    expected.sort();
    assert_eq!(called, expected);
    // The context flag Rust reads (`takes_context`) agrees with each declared signature.
    for f in funs.iter().filter(|f| !f.external) {
        let m = bridge::METHODS.iter().find(|m| m.name == f.name).unwrap();
        assert_eq!(
            m.takes_context(),
            f.signature.starts_with("(Landroid/content/Context;"),
            "{}",
            f.name
        );
    }
    // The init's symbol is the mangled class and method (no `_` to escape in either), and it
    // is the only function earshot-vault-android exports.
    assert!(!bridge::CLASS.contains('_') && !natives[0].name.contains('_'));
    assert_eq!(
        bridge::NATIVE_INIT,
        format!(
            "Java_{}_{}",
            bridge::CLASS.replace('/', "_"),
            natives[0].name
        )
    );
    let android = read("../../../crates/earshot-vault-android/src/android.rs");
    let exported: Vec<String> = android
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    assert_eq!(exported, [bridge::NATIVE_INIT]);
}

#[test]
fn pins_saf_documents_columns_are_the_rows_order() {
    let kotlin = saf_documents();
    let lines: Vec<&str> = kotlin.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|l| *l == "private val COLUMNS = arrayOf(")
        .expect("COLUMNS");
    let columns: Vec<&str> = lines[at + 1..]
        .iter()
        .take_while(|l| **l != ")")
        .map(|l| {
            l.strip_prefix("Document.")
                .and_then(|c| c.strip_suffix(','))
                .expect("Document.COLUMN_X,")
        })
        .collect();
    assert_eq!(columns, bridge::COLUMNS);
}

#[test]
fn pins_r8_keeps_saf_documents_static_functions() {
    let rules = read("gen/android/app/proguard-rules.pro");
    let lines: Vec<&str> = rules
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let at = lines
        .iter()
        .position(|l| *l == "-keep class io.github.pitslug.earshot.SafDocuments {")
        .expect("keep rule");
    assert_eq!(&lines[at + 1..at + 3], ["public static <methods>;", "}"]);
}

#[test]
fn pins_saf_documents_is_glue_only() {
    // Every function, line by line: one DocumentsContract or ContentResolver call each and the
    // values moved to Rust. A rule belongs in earshot-vault-android's `provider.rs`; a change
    // here is a review of the glue.
    let kotlin = saf_documents();
    let glue: [(&str, &[&str]); 10] = [
        (
            "fun treeDocumentId(tree: String): String {",
            &["return DocumentsContract.getTreeDocumentId(Uri.parse(tree))"],
        ),
        (
            "fun query(context: Context, tree: String, doc: String): Array<String?> {",
            &["return rows(context, uri(tree, doc))"],
        ),
        (
            "fun children(context: Context, tree: String, dir: String): Array<String?> {",
            &[
                "return rows(context, DocumentsContract.buildChildDocumentsUriUsingTree(Uri.parse(tree), dir))",
            ],
        ),
        (
            "fun create(context: Context, tree: String, dir: String, mime: String, name: String): String? {",
            &[
                "val made = DocumentsContract.createDocument(context.contentResolver, uri(tree, dir), mime, name)",
                "return made?.let { DocumentsContract.getDocumentId(it) }",
            ],
        ),
        (
            "fun rename(context: Context, tree: String, doc: String, name: String): String? {",
            &[
                "val renamed = DocumentsContract.renameDocument(context.contentResolver, uri(tree, doc), name)",
                "return renamed?.let { DocumentsContract.getDocumentId(it) }",
            ],
        ),
        (
            "fun delete(context: Context, tree: String, doc: String): Boolean {",
            &["return DocumentsContract.deleteDocument(context.contentResolver, uri(tree, doc))"],
        ),
        (
            "fun read(context: Context, tree: String, doc: String, max: Int): ByteArray {",
            &[
                "val input = context.contentResolver.openInputStream(uri(tree, doc)) ?: throw FileNotFoundException(\"no stream\")",
                "input.use { stream ->",
                "val out = ByteArrayOutputStream()",
                "val buf = ByteArray(BUFFER)",
                "while (out.size() < max) {",
                "val n = stream.read(buf, 0, minOf(BUFFER, max - out.size()))",
                "if (n < 0) break",
                "out.write(buf, 0, n)",
                "}",
                "return out.toByteArray()",
                "}",
            ],
        ),
        (
            "fun write(context: Context, tree: String, doc: String, content: ByteArray) {",
            &[
                "val file = context.contentResolver.openFileDescriptor(uri(tree, doc), \"w\") ?: throw FileNotFoundException(\"no file\")",
                "ParcelFileDescriptor.AutoCloseOutputStream(file).use { out ->",
                "out.write(content)",
                "out.flush()",
                "out.fd.sync()",
                "}",
            ],
        ),
        (
            "private fun uri(tree: String, doc: String): Uri {",
            &["return DocumentsContract.buildDocumentUriUsingTree(Uri.parse(tree), doc)"],
        ),
        (
            "private fun rows(context: Context, uri: Uri): Array<String?> {",
            &[
                "val cursor = context.contentResolver.query(uri, COLUMNS, null, null, null) ?: throw IllegalStateException(\"no cursor\")",
                "cursor.use { c ->",
                "val out = ArrayList<String?>()",
                "while (c.moveToNext()) {",
                "for (column in COLUMNS) {",
                "val i = c.getColumnIndex(column)",
                "out.add(if (i < 0 || c.isNull(i)) null else c.getString(i))",
                "}",
                "}",
                "return out.toTypedArray()",
                "}",
            ],
        ),
    ];
    for (signature, expected) in glue {
        assert_eq!(
            kotlin_body(&kotlin, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // Nothing else is declared at the object's level (two spaces in): the pinned functions,
    // the init, COLUMNS and BUFFER.
    let mut declared: Vec<&str> = kotlin
        .lines()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .map(str::trim)
        .filter(|l| {
            ["fun ", "val ", "var ", "const ", "class ", "object "]
                .iter()
                .any(|k| l.contains(k))
                && !l.starts_with('*')
                && !l.starts_with("/*")
        })
        .collect();
    let mut expected: Vec<&str> = glue.iter().map(|g| g.0).collect();
    expected.extend([
        "external fun nativeInit(context: Context): Boolean",
        "private val COLUMNS = arrayOf(",
        "private const val BUFFER = 65536",
    ]);
    declared.sort_unstable();
    expected.sort_unstable();
    assert_eq!(declared, expected);
    // No activity is named: the context is used only to reach the content resolver.
    assert!(!kotlin.contains("android.app."));
}
