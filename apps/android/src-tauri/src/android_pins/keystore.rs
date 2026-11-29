//! The phone's secrets (T10.8c): the Kotlin `KeystoreSecrets` object against
//! earshot-keystore-android's `bridge` and `android.rs`, the R8 rule, and the backup rules that
//! keep the wrapped secrets out of cloud backup and device transfer.

use earshot_keystore_android::{TAG_LEN, TEMP_SUFFIX, bridge};

use super::saf::{Declared, jvm_static_funs};
use super::{KOTLIN_DIR, elements, external_funs, kotlin_body, kotlin_consts, lib_name, read};

fn keystore_secrets() -> String {
    read(&format!("{KOTLIN_DIR}/KeystoreSecrets.kt"))
}

#[test]
fn pins_keystore_secrets_jni_names_and_signatures() {
    let kotlin = keystore_secrets();
    let package = "io.github.pitslug.earshot";
    assert!(kotlin.lines().any(|l| l == format!("package {package}")));
    assert!(kotlin.lines().any(|l| l == "object KeystoreSecrets {"));
    assert_eq!(
        bridge::CLASS,
        format!("{}/KeystoreSecrets", package.replace('.', "/"))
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
    // The init's symbol is the mangled class and method (no `_` to escape in either), and it is
    // the only function earshot-keystore-android exports.
    assert!(!bridge::CLASS.contains('_') && !natives[0].name.contains('_'));
    assert_eq!(
        bridge::NATIVE_INIT,
        format!(
            "Java_{}_{}",
            bridge::CLASS.replace('/', "_"),
            natives[0].name
        )
    );
    let android = read("../../../crates/earshot-keystore-android/src/android.rs");
    let exported: Vec<String> = android
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub extern \"system\" fn "))
        .map(|l| l[..l.find('<').or_else(|| l.find('(')).unwrap()].to_owned())
        .collect();
    assert_eq!(exported, [bridge::NATIVE_INIT]);
}

#[test]
fn pins_keystore_secrets_constants_match_the_crate() {
    let c = kotlin_consts(&keystore_secrets());
    assert_eq!(c["LIBRARY"], lib_name());
    assert_eq!(c["LIBRARY"], bridge::LIBRARY);
    assert_eq!(c["ALIAS"], bridge::ALIAS);
    assert_eq!(c["DIR"], bridge::DIR);
    assert_eq!(c["PROVIDER"], "AndroidKeyStore");
    assert_eq!(c["TRANSFORMATION"], "AES/GCM/NoPadding");
    assert_eq!(c["KEY_BITS"], "256");
    assert_eq!(c["TAG_BITS"], (TAG_LEN * 8).to_string());
    assert_eq!(c["LOG_TAG"], "earshot-keystore");
}

#[test]
fn pins_keystore_secrets_is_glue_only() {
    // Every function, line by line: one Keystore, cipher or file call each and the values moved
    // to Rust. A rule belongs in earshot-keystore-android's `secrets.rs` or `vault.rs`; a change
    // here is a review of the glue.
    let kotlin = keystore_secrets();
    // The temp file Rust deletes before a write and on removal is the one Kotlin writes.
    let temp_line = format!("val temp = File(dir, \"$name{TEMP_SUFFIX}\")");
    let glue: [(&str, &[&str]); 9] = [
        (
            "fun start(context: Context) {",
            &[
                "val started = try {",
                "System.loadLibrary(LIBRARY)",
                "nativeInit(context.applicationContext)",
                "} catch (e: Throwable) {",
                "false",
                "}",
                "if (!started && !failureLogged) {",
                "failureLogged = true",
                "Log.e(LOG_TAG, \"the phone's secrets are unavailable: they could not be started\")",
                "}",
            ],
        ),
        (
            "fun wrap(aad: ByteArray, plain: ByteArray): ByteArray {",
            &[
                "val cipher = Cipher.getInstance(TRANSFORMATION)",
                "cipher.init(Cipher.ENCRYPT_MODE, key())",
                "cipher.updateAAD(aad)",
                "val sealed = cipher.doFinal(plain)",
                "return cipher.iv + sealed",
            ],
        ),
        (
            "fun unwrap(aad: ByteArray, iv: ByteArray, sealed: ByteArray): ByteArray {",
            &[
                "val key = store().getKey(ALIAS, null) as? SecretKey ?: throw KeyPermanentlyInvalidatedException()",
                "val cipher = Cipher.getInstance(TRANSFORMATION)",
                "cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, iv))",
                "cipher.updateAAD(aad)",
                "return cipher.doFinal(sealed)",
            ],
        ),
        (
            "fun write(context: Context, name: String, blob: ByteArray) {",
            &[
                "val dir = dir(context)",
                temp_line.as_str(),
                "FileOutputStream(temp).use { out ->",
                "out.write(blob)",
                "out.flush()",
                "out.fd.sync()",
                "}",
                "if (!temp.renameTo(File(dir, name))) throw IOException(\"not renamed\")",
            ],
        ),
        (
            "fun read(context: Context, name: String, max: Int): ByteArray? {",
            &[
                "val file = File(File(context.filesDir, DIR), name)",
                "if (!file.isFile) return null",
                "file.inputStream().use { stream ->",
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
            "fun delete(context: Context, name: String): Boolean {",
            &["return File(File(context.filesDir, DIR), name).delete()"],
        ),
        (
            "private fun dir(context: Context): File {",
            &[
                "val dir = File(context.filesDir, DIR)",
                "if (!dir.isDirectory && !dir.mkdirs()) throw IOException(\"no folder\")",
                "return dir",
            ],
        ),
        (
            "private fun store(): KeyStore {",
            &[
                "val store = KeyStore.getInstance(PROVIDER)",
                "store.load(null)",
                "return store",
            ],
        ),
        (
            "private fun key(): SecretKey {",
            &[
                "val store = store()",
                "val existing = store.getKey(ALIAS, null) as? SecretKey",
                "if (existing != null) return existing",
                "if (store.containsAlias(ALIAS)) throw KeyStoreException(\"unreadable\")",
                "val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)",
                ".setBlockModes(KeyProperties.BLOCK_MODE_GCM)",
                ".setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)",
                ".setKeySize(KEY_BITS)",
                ".build()",
                "val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)",
                "generator.init(spec)",
                "return generator.generateKey()",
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
    // The key is made once even when two threads ask at once.
    let lines: Vec<&str> = kotlin.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|l| *l == "private fun key(): SecretKey {")
        .unwrap();
    assert_eq!(lines[at - 1], "@Synchronized");
    // Only a wrap can make the key: `key()` is called from `wrap` alone (an unwrap that made one
    // could replace the key every secret is wrapped under).
    let callers: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains("key()"))
        .collect();
    assert_eq!(
        callers,
        [
            "cipher.init(Cipher.ENCRYPT_MODE, key())",
            "private fun key(): SecretKey {",
        ]
    );
    assert!(
        kotlin_body(
            &kotlin,
            "fun wrap(aad: ByteArray, plain: ByteArray): ByteArray {"
        )
        .contains(&"cipher.init(Cipher.ENCRYPT_MODE, key())".to_owned())
    );
    // Nothing else is declared at the object's level (two spaces in): the pinned functions,
    // the init, the constants and the logged flag.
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
        "private var failureLogged = false",
        "private const val LIBRARY = \"earshot_android_lib\"",
        "private const val LOG_TAG = \"earshot-keystore\"",
        "private const val PROVIDER = \"AndroidKeyStore\"",
        "private const val ALIAS = \"earshot-secrets-v1\"",
        "private const val TRANSFORMATION = \"AES/GCM/NoPadding\"",
        "private const val KEY_BITS = 256",
        "private const val TAG_BITS = 128",
        "private const val DIR = \"secrets\"",
        "private const val BUFFER = 4096",
    ]);
    declared.sort_unstable();
    expected.sort_unstable();
    assert_eq!(declared, expected);
    // No activity is named, nothing is logged but the fixed start failure, and the key is never
    // made exportable or handed out.
    assert!(!kotlin.contains("android.app."));
    assert_eq!(kotlin.matches("Log.").count(), 1);
    assert!(!kotlin.contains(".encoded"));
}

#[test]
fn pins_r8_keeps_keystore_secrets_static_functions() {
    let rules = read("gen/android/app/proguard-rules.pro");
    let lines: Vec<&str> = rules
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let at = lines
        .iter()
        .position(|l| *l == "-keep class io.github.pitslug.earshot.KeystoreSecrets {")
        .expect("keep rule");
    assert_eq!(&lines[at + 1..at + 3], ["public static <methods>;", "}"]);
}

/// The `<exclude>` and `<include>` rules of an XML text, as (tag, domain, path).
fn rules_of(xml: &str) -> Vec<(&'static str, String, String)> {
    let mut out = Vec::new();
    for tag in ["exclude", "include"] {
        for a in elements(xml, tag) {
            out.push((tag, a["domain"].to_owned(), a["path"].to_owned()));
        }
    }
    out
}

#[test]
fn pins_the_secrets_never_go_to_backup_or_device_transfer() {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    let apps = elements(&manifest, "application");
    assert_eq!(apps.len(), 1);
    let app = &apps[0];
    // Android 8 to 11 read fullBackupContent, 12 and later dataExtractionRules.
    assert_eq!(app["android:fullBackupContent"], "@xml/backup_rules");
    assert_eq!(
        app["android:dataExtractionRules"],
        "@xml/data_extraction_rules"
    );
    // Whatever `allowBackup` says (unset: on), the secrets folder is excluded from both.
    let dir = bridge::DIR.to_owned();
    let excluded = vec![("exclude", "file".to_owned(), dir.clone())];

    let backup = read("gen/android/app/src/main/res/xml/backup_rules.xml");
    assert_eq!(backup.matches("<full-backup-content>").count(), 1);
    assert_eq!(rules_of(&backup), excluded);

    let extraction = read("gen/android/app/src/main/res/xml/data_extraction_rules.xml");
    assert_eq!(extraction.matches("<data-extraction-rules>").count(), 1);
    for section in ["cloud-backup", "device-transfer"] {
        let open = format!("<{section}>");
        let close = format!("</{section}>");
        assert_eq!(extraction.matches(&open).count(), 1, "{section}");
        let body = &extraction[extraction.find(&open).unwrap()..extraction.find(&close).unwrap()];
        assert_eq!(rules_of(body), excluded, "{section}");
    }
    assert_eq!(
        rules_of(&extraction).len(),
        2,
        "no rule outside the two sections"
    );
}
