//! Tests of the phone's vault folder record (T10.5bc). Every name contains `phone_vault`.

use super::*;
use crate::testutil::{TempDir, services};

const TREE: &str = "content://com.android.externalstorage.documents/tree/primary%3ANotes";

fn vault() -> PhoneVault {
    PhoneVault::new(TREE, "Notes").unwrap()
}

#[test]
fn phone_vault_accepts_a_pickers_tree_uri() {
    assert!(is_tree_uri(TREE));
    assert!(is_tree_uri("content://a.b/tree/x"));
}

#[test]
fn phone_vault_refuses_anything_but_a_tree_uri() {
    for uri in [
        "",
        "content://",
        "content:///tree/x",
        "content://a.b/tree/",
        "content://a.b/tree",
        "content://a.b/document/x",
        "content://a.b/tree/x/document/y",
        "content://a.b/tree/x/",
        "content://a.b/tree/x?y=1",
        "content://a.b/tree/x#y",
        "content://a.b/tree/x y",
        "content://a.b/tree/x\n",
        "file:///sdcard/Notes",
        "https://a.b/tree/x",
        "CONTENT://a.b/tree/x",
    ] {
        assert!(!is_tree_uri(uri), "{uri:?}");
        assert_eq!(
            PhoneVault::new(uri, "Notes"),
            Err(PhoneVaultRefusal::NotATree),
            "{uri:?}"
        );
    }
    let long = format!("content://a.b/tree/{}", "x".repeat(MAX_TREE_URI_BYTES));
    assert!(!is_tree_uri(&long));
    let at_limit = format!(
        "content://a.b/tree/{}",
        "x".repeat(MAX_TREE_URI_BYTES - "content://a.b/tree/".len())
    );
    assert!(is_tree_uri(&at_limit));
}

#[test]
fn phone_vault_names_are_trimmed_and_checked() {
    assert_eq!(PhoneVault::new(TREE, "  Notes \t").unwrap().name(), "Notes");
    // Control characters, and format (Cf) characters, which are invisible on the page.
    for name in [
        "",
        "   ",
        "No\ntes",
        "No\u{7}tes",
        "No\u{200B}tes",
        "No\u{202E}tes",
        "\u{FEFF}Notes",
        "No\u{AD}tes",
    ] {
        assert_eq!(
            PhoneVault::new(TREE, name),
            Err(PhoneVaultRefusal::BadName),
            "{name:?}"
        );
    }
    assert!(PhoneVault::new(TREE, &"n".repeat(MAX_NAME_CHARS)).is_ok());
    assert_eq!(
        PhoneVault::new(TREE, &"n".repeat(MAX_NAME_CHARS + 1)),
        Err(PhoneVaultRefusal::BadName)
    );
}

#[test]
fn phone_vault_debug_leaves_out_the_tree_uri_and_the_name() {
    let shown = format!("{:?}", vault());
    assert!(shown.starts_with("PhoneVault"), "{shown}");
    assert!(!shown.contains("Notes"), "{shown}");
    assert!(!shown.contains("content://"), "{shown}");
    assert!(!shown.contains("primary"), "{shown}");
}

#[test]
fn phone_vault_none_until_chosen_then_kept_then_cleared() {
    let dir = TempDir::new("phone-vault");
    let (svc, _) = services(&dir);
    let mut db = svc.store();
    assert_eq!(phone_vault(&db).unwrap(), None);
    set_phone_vault(&mut db, &vault()).unwrap();
    let read = phone_vault(&db).unwrap().unwrap();
    assert_eq!(read.tree_uri(), TREE);
    assert_eq!(read.name(), "Notes");
    let other = PhoneVault::new("content://a.b/tree/other", "Other").unwrap();
    set_phone_vault(&mut db, &other).unwrap();
    assert_eq!(phone_vault(&db).unwrap(), Some(other));
    clear_phone_vault(&mut db).unwrap();
    assert_eq!(phone_vault(&db).unwrap(), None);
    assert_eq!(db.local_value(PHONE_VAULT_KEY).unwrap(), None);
    clear_phone_vault(&mut db).unwrap();
}

#[test]
fn phone_vault_record_bytes_are_pinned() {
    let dir = TempDir::new("phone-vault");
    let (svc, _) = services(&dir);
    let mut db = svc.store();
    set_phone_vault(&mut db, &vault()).unwrap();
    let mut expected = 1u32.to_le_bytes().to_vec();
    expected.extend_from_slice(
        br#"{"tree_uri":"content://com.android.externalstorage.documents/tree/primary%3ANotes","name":"Notes"}"#,
    );
    assert_eq!(db.local_value(PHONE_VAULT_KEY).unwrap().unwrap(), expected);
    assert_eq!(DeviceRecord::PhoneVault.key().as_str(), PHONE_VAULT_KEY);
}

#[test]
fn phone_vault_unreadable_records_read_as_nothing_chosen() {
    let dir = TempDir::new("phone-vault");
    let (svc, _) = services(&dir);
    let mut db = svc.store();
    let key = DeviceRecord::PhoneVault.key();
    let mut other_version = 2u32.to_le_bytes().to_vec();
    other_version.extend_from_slice(br#"{"tree_uri":"content://a.b/tree/x","name":"Notes"}"#);
    let mut not_a_tree = 1u32.to_le_bytes().to_vec();
    not_a_tree.extend_from_slice(br#"{"tree_uri":"content://a.b/document/x","name":"Notes"}"#);
    let mut no_name = 1u32.to_le_bytes().to_vec();
    no_name.extend_from_slice(br#"{"tree_uri":"content://a.b/tree/x","name":" "}"#);
    for bytes in [
        vec![],
        vec![1, 0],
        1u32.to_le_bytes().to_vec(),
        other_version,
        not_a_tree,
        no_name,
    ] {
        crate::local::set(&mut db, &key, &bytes).unwrap();
        assert_eq!(phone_vault(&db).unwrap(), None, "{bytes:?}");
    }
}
