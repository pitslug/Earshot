//! The vault folder (T10.5bc): the Kotlin `VaultPlugin` against earshot-android's
//! `vault_folder`. Its names, argument fields, answers and every body are pinned, because a
//! drift would fail only on the phone and no JVM test framework runs its Kotlin.

use crate::recording::PLUGIN_PACKAGE;
use crate::vault_folder::{
    CANCELLED, CHOOSE_FOLDER, FAILED, GRANT_HELD, GrantArgs, Held, IS_READY, KeepArgs, NOT_KEPT,
    PLUGIN_CLASS, PLUGIN_NAME, PickRefusal, Picked, RELEASE_GRANT, RELEASE_OTHERS, Ready,
    SHARE_NOTE, ShareArgs,
};

use super::{KOTLIN_DIR, commands, kotlin_body, kotlin_consts, kotlin_fields, names_plugin, read};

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
    assert_eq!(c.len(), 3, "{c:?}");
    assert_eq!(c["CANCELLED"], CANCELLED);
    assert_eq!(c["NOT_KEPT"], NOT_KEPT);
    assert_eq!(c["FAILED"], FAILED);
    // Each code means what Rust reads it as.
    assert_eq!(
        PickRefusal::from_code(Some(CANCELLED)),
        PickRefusal::Cancelled
    );
    assert_eq!(PickRefusal::from_code(Some(NOT_KEPT)), PickRefusal::NotKept);
    assert_eq!(PickRefusal::from_code(Some(FAILED)), PickRefusal::Failed);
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
    let bodies: [(&str, &[&str]); 8] = [
        (
            "override fun load(webView: WebView) {",
            &[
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
