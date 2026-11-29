use std::io;

use earshot_runtime::summary_settings::{ApiKeyError, ApiKeyStore};
use earshot_runtime::sync::{DeviceToken, SyncVault, VaultError, VaultKey};

use crate::fake::{FakeCalls, LEAKY_WORDS, Op};
use crate::secrets::KEYSTORE_FAILED;
use crate::*;

const TOKEN: &str = "invented-device-token-for-tests";
const KEY: [u8; 32] = [0x5A; 32];

fn vault() -> KeystoreVault<FakeCalls> {
    KeystoreVault::new(Secrets::new(FakeCalls::default()))
}

fn fake(v: &KeystoreVault<FakeCalls>) -> &FakeCalls {
    v.secrets().calls()
}

fn save(v: &KeystoreVault<FakeCalls>) -> Result<(), VaultError> {
    v.save(
        &VaultKey::from_bytes(KEY),
        &DeviceToken::new(TOKEN.to_owned()),
    )
}

fn file(v: &KeystoreVault<FakeCalls>, item: Item) -> Option<Vec<u8>> {
    fake(v).state().files.get(item.file_name()).cloned()
}

fn set_file(v: &KeystoreVault<FakeCalls>, item: Item, bytes: Vec<u8>) {
    fake(v)
        .state()
        .files
        .insert(item.file_name().to_owned(), bytes);
}

#[test]
fn keystore_vault_saved_key_and_token_load_back() {
    let v = vault();
    save(&v).unwrap();
    assert!(v.has().unwrap());
    let back = v.load().unwrap().unwrap();
    assert_eq!(back.key.as_bytes(), &KEY);
    assert_eq!(back.token.as_str(), TOKEN);
    // Saving again replaces both.
    v.save(
        &VaultKey::from_bytes([7; 32]),
        &DeviceToken::new("another-invented-token".to_owned()),
    )
    .unwrap();
    let back = v.load().unwrap().unwrap();
    assert_eq!(back.key.as_bytes(), &[7; 32]);
    assert_eq!(back.token.as_str(), "another-invented-token");
}

#[test]
fn keystore_vault_files_hold_neither_secret_in_the_clear() {
    let v = vault();
    save(&v).unwrap();
    let key = file(&v, Item::SyncKey).unwrap();
    let token = file(&v, Item::SyncToken).unwrap();
    assert!(key.starts_with(&MAGIC) && token.starts_with(&MAGIC));
    assert_eq!(key.len(), MAGIC.len() + IV_LEN + 32 + TAG_LEN);
    assert!(!key.windows(8).any(|w| w == [0x5A; 8]));
    assert!(!token.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
    // Only the two sync items' files exist.
    let names: Vec<String> = fake(&v).state().files.keys().cloned().collect();
    assert_eq!(names, ["sync-key", "sync-token"]);
}

#[test]
fn keystore_vault_nothing_saved_reads_as_not_set_up() {
    let v = vault();
    assert!(!v.has().unwrap());
    assert!(v.load().unwrap().is_none());
    // Reads never write.
    assert!(fake(&v).state().files.is_empty());
    assert!(!fake(&v).state().calls.contains(&Op::Write));
}

#[test]
fn keystore_vault_remove_deletes_both_and_twice_is_fine() {
    let v = vault();
    save(&v).unwrap();
    v.remove().unwrap();
    assert!(!v.has().unwrap());
    assert!(v.load().unwrap().is_none());
    assert!(fake(&v).state().files.is_empty());
    v.remove().unwrap();
}

#[test]
fn keystore_vault_remove_tries_both_and_fails_when_one_stays() {
    let v = vault();
    save(&v).unwrap();
    fake(&v).fail(Op::Delete, Some("sync-key"), io::ErrorKind::Other);
    assert_eq!(v.remove(), Err(VaultError::Store));
    // The token went; the key stays, so nothing reads as set up.
    assert!(file(&v, Item::SyncToken).is_none());
    assert!(file(&v, Item::SyncKey).is_some());
    assert!(v.load().unwrap().is_none());
    v.remove().unwrap();
    assert!(fake(&v).state().files.is_empty());
}

#[test]
fn keystore_vault_a_delete_that_says_false_counts_only_when_the_file_is_gone() {
    let v = vault();
    save(&v).unwrap();
    fake(&v).state().delete_says_false = true;
    v.remove().unwrap();
    assert!(fake(&v).state().files.is_empty());

    let v = vault();
    save(&v).unwrap();
    fake(&v).state().delete_does_nothing = true;
    assert_eq!(v.remove(), Err(VaultError::Store));
    assert!(file(&v, Item::SyncKey).is_some());
}

#[test]
fn keystore_vault_a_key_without_its_token_is_not_set_up() {
    let v = vault();
    save(&v).unwrap();
    fake(&v).state().files.remove("sync-token");
    assert!(v.load().unwrap().is_none());
    assert!(!v.has().unwrap());

    let v = vault();
    save(&v).unwrap();
    fake(&v).state().files.remove("sync-key");
    assert!(v.load().unwrap().is_none());
}

#[test]
fn keystore_vault_a_save_that_cannot_keep_the_token_removes_the_key() {
    let v = vault();
    fake(&v).fail(Op::Write, Some("sync-token"), io::ErrorKind::Other);
    assert_eq!(save(&v), Err(VaultError::Store));
    assert!(
        fake(&v).state().files.is_empty(),
        "no key left without a token"
    );
    // The same when the token's wrap fails.
    let v = vault();
    save(&v).unwrap();
    fake(&v).fail(Op::Write, Some("sync-key"), io::ErrorKind::Other);
    assert_eq!(save(&v), Err(VaultError::Store));
}

#[test]
fn keystore_vault_a_damaged_file_reads_as_not_set_up() {
    // A changed byte of the ciphertext: the tag fails.
    let v = vault();
    save(&v).unwrap();
    let mut key = file(&v, Item::SyncKey).unwrap();
    let last = key.len() - 1;
    key[last] ^= 1;
    set_file(&v, Item::SyncKey, key);
    assert!(v.load().unwrap().is_none());
    assert!(!v.has().unwrap());

    // The Keystore key changed (a restore onto another phone, a dropped key).
    let v = vault();
    save(&v).unwrap();
    fake(&v).change_key();
    assert!(v.load().unwrap().is_none());
    // Saving again works under the new key.
    save(&v).unwrap();
    assert!(v.load().unwrap().is_some());

    // Wrong magic, too short, too long, empty.
    for bytes in [
        {
            let mut b = file(&v, Item::SyncToken).unwrap();
            b[0] = b'X';
            b
        },
        MAGIC.to_vec(),
        [MAGIC.to_vec(), vec![0; IV_LEN + TAG_LEN - 1]].concat(),
        [MAGIC.to_vec(), vec![0; MAX_FILE]].concat(),
        Vec::new(),
    ] {
        let v = vault();
        save(&v).unwrap();
        set_file(&v, Item::SyncToken, bytes);
        assert!(v.load().unwrap().is_none());
    }
}

#[test]
fn keystore_vault_another_items_file_does_not_open_as_this_one() {
    // The token's file copied over the API key's name, and the key's over the token's: each was
    // wrapped with its own item's associated data.
    let v = vault();
    save(&v).unwrap();
    let key = file(&v, Item::SyncKey).unwrap();
    set_file(&v, Item::SyncToken, key);
    assert!(v.load().unwrap().is_none());
    assert!(matches!(
        v.secrets().get(Item::SyncToken).unwrap(),
        Read::Damaged
    ));
}

#[test]
fn keystore_vault_a_key_of_the_wrong_length_or_an_unreadable_token_is_not_set_up() {
    let v = vault();
    save(&v).unwrap();
    v.secrets().put(Item::SyncKey, &[1; 16]).unwrap();
    assert!(v.load().unwrap().is_none());

    for token in [vec![0xFF, 0xFE, 0xFD], vec![b'a'; MAX_TOKEN_BYTES + 1]] {
        let v = vault();
        save(&v).unwrap();
        v.secrets().put(Item::SyncToken, &token).unwrap();
        assert!(v.load().unwrap().is_none());
    }
    // The limit itself still reads.
    let v = vault();
    v.save(
        &VaultKey::from_bytes(KEY),
        &DeviceToken::new("t".repeat(MAX_TOKEN_BYTES)),
    )
    .unwrap();
    assert!(v.load().unwrap().is_some());
}

#[test]
fn keystore_vault_a_store_that_fails_to_answer_is_a_retry_not_unset() {
    // Either file's read failing, or an unwrap failing for a reason other than damage.
    for (op, name) in [
        (Op::Read, Some("sync-key")),
        (Op::Read, Some("sync-token")),
        (Op::Unwrap, None),
    ] {
        let v = vault();
        save(&v).unwrap();
        fake(&v).fail(op, name, io::ErrorKind::Other);
        assert_eq!(v.load().unwrap_err(), VaultError::Store, "{op:?} {name:?}");
        fake(&v).fail(op, name, io::ErrorKind::Other);
        assert_eq!(v.has().unwrap_err(), VaultError::Store, "{op:?} {name:?}");
        // Once the store answers again, both are there.
        assert!(v.load().unwrap().is_some());
    }
    // Saving with a failing wrap stores nothing.
    let v = vault();
    fake(&v).fail(Op::Wrap, None, io::ErrorKind::Other);
    assert_eq!(save(&v), Err(VaultError::Store));
    assert!(fake(&v).state().files.is_empty());
}

#[test]
fn keystore_secrets_a_file_that_goes_away_while_read_is_absent() {
    let v = vault();
    save(&v).unwrap();
    fake(&v).fail(Op::Read, Some("sync-key"), io::ErrorKind::NotFound);
    assert!(v.load().unwrap().is_none());
}

#[test]
fn keystore_secrets_a_wrap_of_the_wrong_shape_writes_nothing() {
    let v = vault();
    fake(&v).state().short_wrap = Some(IV_LEN + TAG_LEN - 1);
    let e = v.secrets().put(Item::SyncKey, &KEY).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert!(fake(&v).state().files.is_empty());
}

#[test]
fn keystore_secrets_refuse_a_secret_over_the_limit_before_any_call() {
    let v = vault();
    let e = v
        .secrets()
        .put(Item::ApiKey, &vec![1; MAX_SECRET + 1])
        .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    assert!(fake(&v).state().calls.is_empty());
    // The limit itself is kept and read back.
    v.secrets().put(Item::ApiKey, &vec![1; MAX_SECRET]).unwrap();
    let Read::Secret(back) = v.secrets().get(Item::ApiKey).unwrap() else {
        panic!("not read back")
    };
    assert_eq!(back.len(), MAX_SECRET);
}

#[test]
fn keystore_secrets_errors_carry_fixed_words_only() {
    // Every call fails once, with words that name a secret: none reaches an error.
    for op in [Op::Wrap, Op::Unwrap, Op::Write, Op::Read, Op::Delete] {
        let v = vault();
        save(&v).unwrap();
        fake(&v).fail(op, None, io::ErrorKind::PermissionDenied);
        let errors: Vec<io::Error> = [
            v.secrets().put(Item::SyncToken, TOKEN.as_bytes()).err(),
            v.secrets().get(Item::SyncToken).err(),
            v.secrets().remove(Item::SyncToken).err(),
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(errors.len(), 1, "{op:?}");
        for e in errors {
            let shown = format!("{e} {e:?}");
            assert!(!shown.contains("invented"), "{op:?}: {shown}");
            assert!(!shown.contains(LEAKY_WORDS), "{op:?}: {shown}");
            assert!(shown.contains(KEYSTORE_FAILED), "{op:?}: {shown}");
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "kind kept");
        }
    }
    // The vault's own errors are words with no payload; Debug of the vault and of what it read
    // shows no secret.
    let v = vault();
    save(&v).unwrap();
    let loaded = v.load().unwrap().unwrap();
    let shown = format!(
        "{v:?} {loaded:?} {:?}",
        v.secrets().get(Item::SyncToken).unwrap()
    );
    assert!(
        !shown.contains("invented") && !shown.contains("90, 90"),
        "{shown}"
    );
}

fn api_keys() -> KeystoreApiKeys<FakeCalls> {
    KeystoreApiKeys::new(Secrets::new(FakeCalls::default()))
}

#[test]
fn keystore_api_key_saved_key_loads_back_trimmed() {
    let k = api_keys();
    assert!(!k.has().unwrap());
    assert!(k.anthropic_key().unwrap().is_none());
    k.save("  sk-invented-api-key \n").unwrap();
    assert!(k.has().unwrap());
    let key = k.anthropic_key().unwrap().unwrap();
    assert_eq!(
        key,
        earshot_runtime::summary_settings::ApiKey::new("sk-invented-api-key").unwrap()
    );
    // Only the API key's own file.
    let names: Vec<String> = k.secrets().calls().state().files.keys().cloned().collect();
    assert_eq!(names, ["api-key"]);
    k.remove().unwrap();
    assert!(!k.has().unwrap());
    assert!(k.anthropic_key().unwrap().is_none());
    k.remove().unwrap();
}

#[test]
fn keystore_api_key_refuses_an_empty_or_overlong_key_and_stores_nothing() {
    let k = api_keys();
    for key in [
        "",
        "   \n".to_owned().as_str(),
        &"k".repeat(MAX_API_KEY_BYTES + 1),
    ] {
        let e = k.save(key).unwrap_err();
        assert!(matches!(e, ApiKeyError::Invalid(_)), "{e:?}");
        assert!(!format!("{e} {e:?}").contains("kkkk"));
    }
    assert!(k.secrets().calls().state().calls.is_empty());
    k.save(&"k".repeat(MAX_API_KEY_BYTES)).unwrap();
    assert!(k.has().unwrap());
}

#[test]
fn keystore_api_key_a_damaged_key_reads_as_none_and_failures_name_no_key() {
    let k = api_keys();
    k.save("sk-invented-api-key").unwrap();
    k.secrets().calls().change_key();
    assert!(k.anthropic_key().unwrap().is_none());
    assert!(!k.has().unwrap());
    // Not UTF-8, or blank once trimmed: no key.
    for bytes in [vec![0xFF, 0x00], b"   ".to_vec()] {
        k.secrets().put(Item::ApiKey, &bytes).unwrap();
        assert!(k.anthropic_key().unwrap().is_none());
    }

    let k = api_keys();
    k.save("sk-invented-api-key").unwrap();
    for op in [Op::Read, Op::Unwrap, Op::Write, Op::Delete] {
        k.secrets().calls().fail(op, None, io::ErrorKind::Other);
        let e = match op {
            Op::Read | Op::Unwrap => k.anthropic_key().unwrap_err(),
            Op::Write => k.save("sk-invented-api-key").unwrap_err(),
            _ => k.remove().unwrap_err(),
        };
        let shown = format!("{e} {e:?}");
        assert!(matches!(e, ApiKeyError::Store(_)), "{op:?}: {shown}");
        assert!(!shown.contains("invented"), "{op:?}: {shown}");
    }
}

#[test]
fn keystore_items_have_plain_distinct_file_names_and_associated_data() {
    let names: Vec<&str> = ITEMS.iter().map(|i| i.file_name()).collect();
    assert_eq!(names, ["sync-key", "sync-token", "api-key"]);
    for name in &names {
        assert!(
            name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
            "{name}"
        );
        assert!(!name.ends_with(".tmp"));
    }
    let mut aads: Vec<Vec<u8>> = ITEMS.iter().map(|i| i.aad()).collect();
    aads.sort();
    aads.dedup();
    assert_eq!(aads.len(), ITEMS.len());
    assert_eq!(Item::SyncKey.aad(), b"earshot-keystore v1 sync-key");
}
