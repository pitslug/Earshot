//! The vault folder (T10.5bc): the Kotlin `VaultPlugin` against earshot-android's
//! `vault_folder`. Its names, argument fields, answers and every body are pinned, because a
//! drift would fail only on the phone and no JVM test framework runs its Kotlin. So are the
//! FileProvider a long note is shared through (T10.5): its manifest entry and its one path.

use crate::recording::PLUGIN_PACKAGE;
use crate::vault_folder::{
    CANCELLED, CHOOSE_FOLDER, FAILED, FILE_PROVIDER_SUFFIX, GRANT_HELD, GrantArgs, Held, IS_READY,
    KeepArgs, NOT_KEPT, NOT_WRITTEN, PLUGIN_CLASS, PLUGIN_NAME, PickRefusal, Picked, RELEASE_GRANT,
    RELEASE_OTHERS, Ready, SHARE_NOTE, SHARE_NOTE_FILE, SHARED_NOTE_MAX_AGE_MS, SHARED_NOTES_DIR,
    ShareArgs, ShareFileArgs,
};

use super::{
    KOTLIN_DIR, commands, elements, int, kotlin_body, kotlin_consts, kotlin_fields, names_plugin,
    read,
};

fn vault_plugin() -> String {
    read(&format!("{KOTLIN_DIR}/VaultPlugin.kt"))
}

#[test]
fn pins_vault_plugin_names_codes_and_commands_match_vault_folder() {
    let plugin = vault_plugin();
    assert!(
        plugin
            .lines()
            .any(|l| l == format!("package {PLUGIN_PACKAGE}"))
    );
    let lines: Vec<&str> = plugin.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with(&format!("class {PLUGIN_CLASS}(")))
        .expect("the plugin class");
    assert_eq!(lines[at - 1], "@TauriPlugin", "no permissions of its own");
    let c = kotlin_consts(&plugin);
    assert_eq!(c.len(), 7, "{c:?}");
    assert_eq!(c["CANCELLED"], CANCELLED);
    assert_eq!(c["NOT_KEPT"], NOT_KEPT);
    assert_eq!(c["FAILED"], FAILED);
    assert_eq!(c["SHARED_DIR"], SHARED_NOTES_DIR);
    assert_eq!(c["AUTHORITY_SUFFIX"], FILE_PROVIDER_SUFFIX);
    assert_eq!(c["NOT_WRITTEN"], NOT_WRITTEN);
    assert_eq!(int(&c, "SHARED_MAX_AGE_MS"), SHARED_NOTE_MAX_AGE_MS);
    assert_eq!(SHARED_NOTE_MAX_AGE_MS, 24 * 60 * 60 * 1000, "a day");
    // Each code means what Rust reads it as.
    assert_eq!(
        PickRefusal::from_code(Some(CANCELLED)),
        PickRefusal::Cancelled
    );
    assert_eq!(PickRefusal::from_code(Some(NOT_KEPT)), PickRefusal::NotKept);
    assert_eq!(PickRefusal::from_code(Some(FAILED)), PickRefusal::Failed);
    assert_eq!(
        PickRefusal::from_code(Some(NOT_WRITTEN)),
        PickRefusal::NotWritten
    );
    // Every rejection with its code, so the copy each code maps to (vault_folder's tests) is
    // true on each path that raises it.
    let rejections: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("invoke.reject("))
        .collect();
    assert_eq!(
        rejections,
        [
            "invoke.reject(\"the folder picker could not open\", FAILED)",
            "invoke.reject(\"no folder was chosen\", CANCELLED)",
            "invoke.reject(\"the folder could not be kept\", NOT_KEPT)",
            "invoke.reject(\"the share sheet could not open\", FAILED)",
            "invoke.reject(\"the note could not be written for sharing\", NOT_WRITTEN)",
            "invoke.reject(\"the share sheet could not open the note\", FAILED)",
        ]
    );
    let mut cmds = commands(&plugin);
    cmds.sort();
    let mut expected = vec![
        IS_READY,
        CHOOSE_FOLDER,
        GRANT_HELD,
        RELEASE_GRANT,
        RELEASE_OTHERS,
        SHARE_NOTE,
        SHARE_NOTE_FILE,
    ];
    expected.sort_unstable();
    assert_eq!(cmds, expected);
    // The picker's result comes back to the one callback named in `chooseFolder`.
    let callbacks: Vec<&str> = lines
        .windows(2)
        .filter(|w| w[0] == "@ActivityCallback")
        .map(|w| w[1])
        .collect();
    assert_eq!(
        callbacks,
        ["fun folderChosen(invoke: Invoke, result: ActivityResult) {"]
    );
    assert_eq!(PLUGIN_NAME, "vault");
}

#[test]
fn pins_vault_plugin_args_and_answers_match_vault_folder() {
    let plugin = vault_plugin();
    let keys = |v: serde_json::Value| -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let fields = |class: &str, ty: &str| -> Vec<String> {
        let f = kotlin_fields(&plugin, class);
        assert!(f.iter().all(|(_, t)| t == ty), "{class}: {f:?}");
        let mut n: Vec<String> = f.into_iter().map(|f| f.0).collect();
        n.sort();
        n
    };
    let grant = serde_json::to_value(GrantArgs { uri: "x".into() }).unwrap();
    assert_eq!(fields("GrantArgs", "String"), keys(grant));
    for keep in [None, Some("x".to_owned())] {
        let keep = serde_json::to_value(KeepArgs { keep }).unwrap();
        assert_eq!(fields("KeepArgs", "String?"), keys(keep));
    }
    let share = serde_json::to_value(ShareArgs {
        title: "t".into(),
        text: "x".into(),
    })
    .unwrap();
    assert_eq!(fields("ShareArgs", "String"), keys(share));
    let share_file = serde_json::to_value(ShareFileArgs {
        title: "t".into(),
        file_name: "n.md".into(),
        text: "x".into(),
    })
    .unwrap();
    assert_eq!(fields("ShareFileArgs", "String"), keys(share_file));
    // The answers' keys, as the bodies below put them, read into Rust's types.
    let picked: Picked = serde_json::from_str(r#"{"uri":"content://a/tree/b"}"#).unwrap();
    assert_eq!(picked.uri, "content://a/tree/b");
    let ready: Ready = serde_json::from_str(r#"{"ready":true}"#).unwrap();
    assert!(ready.ready);
    let held: Held = serde_json::from_str(r#"{"held":true}"#).unwrap();
    assert!(held.held);
}

#[test]
fn pins_vault_plugin_bodies_line_by_line() {
    let plugin = vault_plugin();
    let bodies: [(&str, &[&str]); 10] = [
        (
            "override fun load(webView: WebView) {",
            &[
                "sweepShared()",
                "ready = try {",
                "SafDocuments.nativeInit(activity)",
                "} catch (e: Throwable) {",
                "false",
                "}",
            ],
        ),
        (
            "fun isReady(invoke: Invoke) {",
            &[
                "val answer = JSObject()",
                "answer.put(\"ready\", ready)",
                "invoke.resolve(answer)",
            ],
        ),
        (
            "fun chooseFolder(invoke: Invoke) {",
            &[
                "try {",
                "startActivityForResult(invoke, Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), \"folderChosen\")",
                "} catch (e: Exception) {",
                "invoke.reject(\"the folder picker could not open\", FAILED)",
                "}",
            ],
        ),
        (
            "fun folderChosen(invoke: Invoke, result: ActivityResult) {",
            &[
                "val tree = result.data?.data",
                "if (result.resultCode != Activity.RESULT_OK || tree == null) {",
                "invoke.reject(\"no folder was chosen\", CANCELLED)",
                "return",
                "}",
                "try {",
                "activity.contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)",
                "} catch (e: Exception) {",
                "invoke.reject(\"the folder could not be kept\", NOT_KEPT)",
                "return",
                "}",
                "val answer = JSObject()",
                "answer.put(\"uri\", tree.toString())",
                "invoke.resolve(answer)",
            ],
        ),
        (
            "fun grantHeld(invoke: Invoke) {",
            &[
                "val args = invoke.parseArgs(GrantArgs::class.java)",
                "val wanted = Uri.parse(args.uri)",
                "val held = activity.contentResolver.persistedUriPermissions.any { it.uri == wanted && it.isReadPermission && it.isWritePermission }",
                "val answer = JSObject()",
                "answer.put(\"held\", held)",
                "invoke.resolve(answer)",
            ],
        ),
        (
            "fun releaseGrant(invoke: Invoke) {",
            &[
                "val args = invoke.parseArgs(GrantArgs::class.java)",
                "try {",
                "activity.contentResolver.releasePersistableUriPermission(Uri.parse(args.uri), Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)",
                "} catch (e: Exception) {",
                "}",
                "invoke.resolve()",
            ],
        ),
        (
            "fun releaseOthers(invoke: Invoke) {",
            &[
                "val args = invoke.parseArgs(KeepArgs::class.java)",
                "val keep = args.keep?.let { Uri.parse(it) }",
                "for (grant in activity.contentResolver.persistedUriPermissions) {",
                "if (grant.uri == keep) continue",
                "val modes = (if (grant.isReadPermission) Intent.FLAG_GRANT_READ_URI_PERMISSION else 0) or (if (grant.isWritePermission) Intent.FLAG_GRANT_WRITE_URI_PERMISSION else 0)",
                "try {",
                "activity.contentResolver.releasePersistableUriPermission(grant.uri, modes)",
                "} catch (e: Exception) {",
                "}",
                "}",
                "invoke.resolve()",
            ],
        ),
        (
            "fun shareNote(invoke: Invoke) {",
            &[
                "val args = invoke.parseArgs(ShareArgs::class.java)",
                "val send = Intent(Intent.ACTION_SEND)",
                "send.type = \"text/markdown\"",
                "send.putExtra(Intent.EXTRA_SUBJECT, args.title)",
                "send.putExtra(Intent.EXTRA_TEXT, args.text)",
                "try {",
                "activity.startActivity(Intent.createChooser(send, null))",
                "} catch (e: Exception) {",
                "invoke.reject(\"the share sheet could not open\", FAILED)",
                "return",
                "}",
                "invoke.resolve()",
            ],
        ),
        (
            "fun shareNoteFile(invoke: Invoke) {",
            &[
                "val args = invoke.parseArgs(ShareFileArgs::class.java)",
                "val dir = File(File(activity.cacheDir, SHARED_DIR), UUID.randomUUID().toString())",
                "val note = File(dir, args.fileName)",
                "val uri: Uri",
                "try {",
                "sweepShared()",
                "if (note.parentFile != dir || note.name != args.fileName || args.fileName.startsWith(\".\")) throw IllegalArgumentException()",
                "dir.mkdirs()",
                "note.writeText(args.text)",
                "uri = FileProvider.getUriForFile(activity, activity.packageName + AUTHORITY_SUFFIX, note)",
                "} catch (e: Exception) {",
                "dir.deleteRecursively()",
                "invoke.reject(\"the note could not be written for sharing\", NOT_WRITTEN)",
                "return",
                "}",
                "val send = Intent(Intent.ACTION_SEND)",
                "send.type = \"text/markdown\"",
                "send.putExtra(Intent.EXTRA_SUBJECT, args.title)",
                "send.putExtra(Intent.EXTRA_STREAM, uri)",
                "send.clipData = ClipData.newRawUri(args.title, uri)",
                "send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)",
                "try {",
                "activity.startActivity(Intent.createChooser(send, null))",
                "} catch (e: Exception) {",
                "dir.deleteRecursively()",
                "invoke.reject(\"the share sheet could not open the note\", FAILED)",
                "return",
                "}",
                "invoke.resolve()",
            ],
        ),
        (
            "private fun sweepShared() {",
            &[
                "try {",
                "val now = System.currentTimeMillis()",
                "for (entry in File(activity.cacheDir, SHARED_DIR).listFiles() ?: emptyArray()) {",
                "val age = now - entry.lastModified()",
                "if (age > SHARED_MAX_AGE_MS || age < -SHARED_MAX_AGE_MS) entry.deleteRecursively()",
                "}",
                "} catch (e: Exception) {",
                "}",
            ],
        ),
    ];
    for (signature, expected) in bodies {
        assert_eq!(
            kotlin_body(&plugin, signature),
            expected,
            "the body of `{signature}`"
        );
    }
    // The ready flag starts false and only `load` sets it.
    let sets: Vec<&str> = plugin
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("ready = "))
        .collect();
    assert_eq!(sets, ["private var ready = false", "ready = try {"]);
}

#[test]
fn pins_the_window_cannot_reach_the_vault_plugin() {
    assert!(!names_plugin(
        &read("capabilities/default.json"),
        PLUGIN_NAME
    ));
    assert!(names_plugin(
        r#"{"permissions": [{"identifier": "vault:allow-choose-folder"}]}"#,
        PLUGIN_NAME
    ));
}

#[test]
fn pins_vault_plugin_shares_a_long_note_only_through_its_own_file_provider() {
    let plugin = vault_plugin();
    // The class the manifest names, imported from androidx (no copy of its own).
    assert!(
        plugin
            .lines()
            .any(|l| l == "import androidx.core.content.FileProvider")
    );
    // Only `shareNoteFile` grants anything on a shared note, and only reading: never writing,
    // never a persistable or prefix grant, and nothing Android's own world-readable modes give.
    let lines: Vec<&str> = plugin.lines().map(str::trim).collect();
    for word in [
        "FLAG_GRANT_WRITE_URI_PERMISSION",
        "FLAG_GRANT_PERSISTABLE_URI_PERMISSION",
        "FLAG_GRANT_PREFIX_URI_PERMISSION",
        "MODE_WORLD",
        "setReadable",
        "grantUriPermission",
        "getUriForFile",
        "EXTRA_STREAM",
        "deleteRecursively",
        "randomUUID",
    ] {
        let using: Vec<&str> = lines.iter().copied().filter(|l| l.contains(word)).collect();
        let allowed: &[&str] = match word {
            "FLAG_GRANT_WRITE_URI_PERMISSION" => &[
                "activity.contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)",
                "activity.contentResolver.releasePersistableUriPermission(Uri.parse(args.uri), Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)",
                "val modes = (if (grant.isReadPermission) Intent.FLAG_GRANT_READ_URI_PERMISSION else 0) or (if (grant.isWritePermission) Intent.FLAG_GRANT_WRITE_URI_PERMISSION else 0)",
            ],
            "getUriForFile" => &[
                "uri = FileProvider.getUriForFile(activity, activity.packageName + AUTHORITY_SUFFIX, note)",
            ],
            "EXTRA_STREAM" => &["send.putExtra(Intent.EXTRA_STREAM, uri)"],
            // Deletes only this share's own subfolder, or a swept one past the age limit.
            "deleteRecursively" => &[
                "dir.deleteRecursively()",
                "dir.deleteRecursively()",
                "if (age > SHARED_MAX_AGE_MS || age < -SHARED_MAX_AGE_MS) entry.deleteRecursively()",
            ],
            // One random subfolder per share, from a secure source.
            "randomUUID" => &[
                "val dir = File(File(activity.cacheDir, SHARED_DIR), UUID.randomUUID().toString())",
            ],
            _ => &[],
        };
        assert_eq!(using, allowed, "{word}");
    }
}

#[test]
fn pins_the_file_provider_is_private_and_shares_one_cache_folder() {
    let manifest = read("gen/android/app/src/main/AndroidManifest.xml");
    let providers = elements(&manifest, "provider");
    assert_eq!(providers.len(), 1, "one provider");
    let p = &providers[0];
    assert_eq!(p["android:name"], "androidx.core.content.FileProvider");
    assert_eq!(
        p["android:authorities"],
        format!("${{applicationId}}{FILE_PROVIDER_SUFFIX}"),
        "the authority VaultPlugin builds from the package name"
    );
    assert_eq!(p["android:exported"], "false", "never exported");
    assert_eq!(p["android:grantUriPermissions"], "true");
    assert!(
        !p.contains_key("android:readPermission")
            && !p.contains_key("android:writePermission")
            && !p.contains_key("android:permission"),
        "no permission of its own: a grant reaches only the app chosen"
    );
    let meta = elements(&manifest, "meta-data");
    assert_eq!(meta.len(), 1);
    assert_eq!(
        meta[0]["android:name"],
        "android.support.FILE_PROVIDER_PATHS"
    );
    assert_eq!(meta[0]["android:resource"], "@xml/file_paths");
    // Its one path: the shared notes' folder of the app's private cache.
    let paths = read("gen/android/app/src/main/res/xml/file_paths.xml");
    let tags: Vec<&str> = paths
        .split('<')
        .skip(1)
        .filter(|e| !e.starts_with(['?', '!', '/']))
        .map(|e| &e[..e.find(|c: char| c.is_whitespace() || c == '>').unwrap()])
        .collect();
    assert_eq!(tags, ["paths", "cache-path"], "no other kind of path");
    let cache = elements(&paths, "cache-path");
    assert_eq!(cache.len(), 1);
    assert_eq!(cache[0]["path"], format!("{SHARED_NOTES_DIR}/"));
    assert_eq!(cache[0]["name"], "shared_notes");
}
