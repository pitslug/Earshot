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
}

/// How `{:?}` of a byte list starts: the decimal bytes, comma separated.
fn decimal_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn keystore_secrets_debug_shows_no_secret() {
    let v = vault();
    save(&v).unwrap();
    let token = decimal_bytes(&TOKEN.as_bytes()[..8]);
    let key = decimal_bytes(&KEY[..4]);
    // The control: a plain byte list prints exactly these, so their absence below means
    // something.
    assert!(format!("{:?}", TOKEN.as_bytes().to_vec()).contains(&token));
    assert!(format!("{:?}", KEY.to_vec()).contains(&key));
    let token_read = format!("{:?}", v.secrets().get(Item::SyncToken).unwrap());
    let key_read = format!("{:?}", v.secrets().get(Item::SyncKey).unwrap());
    assert_eq!(token_read, "Secret(..)");
    assert_eq!(key_read, "Secret(..)");
    // Nor the vault, the loaded pair or the held secrets.
    let loaded = v.load().unwrap().unwrap();
    let shown = format!("{v:?} {loaded:?} {:?}", v.secrets().hold());
    for secret in [&token, &key, &TOKEN.to_owned()] {
        assert!(!shown.contains(secret.as_str()), "{shown}");
    }
}

#[test]
fn keystore_vault_a_save_over_a_pair_never_leaves_the_new_key_with_the_old_token() {
    // The app killed after the new key is written: here the token's write fails and so does
    // the key's clean-up, which is what such a stop leaves.
    let v = vault();
    save(&v).unwrap();
    let old_token = file(&v, Item::SyncToken).unwrap();
    fake(&v).fail(Op::Write, Some("sync-token"), io::ErrorKind::Other);
    fake(&v).fail(Op::Delete, Some("sync-key"), io::ErrorKind::Other);
    assert_eq!(
        v.save(
            &VaultKey::from_bytes([7; 32]),
            &DeviceToken::new("another-invented-token".to_owned()),
        ),
        Err(VaultError::Store)
    );
    assert!(file(&v, Item::SyncKey).is_some(), "the new key stayed");
    assert!(
        file(&v, Item::SyncToken).is_none(),
        "the old token went first"
    );
    assert!(
        v.load().unwrap().is_none(),
        "not set up, never a mismatched pair"
    );
    assert_ne!(file(&v, Item::SyncToken), Some(old_token));

    // When the old token cannot be removed, nothing is written: the old pair still loads.
    let v = vault();
    save(&v).unwrap();
    fake(&v).fail(Op::Delete, Some("sync-token"), io::ErrorKind::Other);
    assert_eq!(
        v.save(
            &VaultKey::from_bytes([7; 32]),
            &DeviceToken::new("another-invented-token".to_owned()),
        ),
        Err(VaultError::Store)
    );
    let back = v.load().unwrap().unwrap();
    assert_eq!(back.key.as_bytes(), &KEY);
    assert_eq!(back.token.as_str(), TOKEN);
}

#[test]
fn keystore_vault_a_load_never_reads_half_of_a_save() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let v = Arc::new(vault());
    save(&v).unwrap();
    // The load stops at its first read until told to go on; meanwhile another thread saves.
    let (in_load_tx, in_load_rx) = mpsc::channel::<()>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let go_rx = Mutex::new(go_rx);
    let armed = AtomicBool::new(true);
    fake(&v).on_read(Arc::new(move |name: &str| {
        if name == Item::SyncKey.file_name() && armed.swap(false, Ordering::SeqCst) {
            in_load_tx.send(()).unwrap();
            go_rx.lock().unwrap().recv().unwrap();
        }
    }));
    let loader = {
        let v = Arc::clone(&v);
        std::thread::spawn(move || v.load().unwrap().unwrap())
    };
    in_load_rx.recv().unwrap();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let saver = {
        let v = Arc::clone(&v);
        std::thread::spawn(move || {
            v.save(
                &VaultKey::from_bytes([7; 32]),
                &DeviceToken::new("another-invented-token".to_owned()),
            )
            .unwrap();
            done_tx.send(()).unwrap();
        })
    };
    // While the load holds the secrets the save cannot finish (without the hold it finishes at
    // once and the load reads the old key with the new token).
    assert!(done_rx.recv_timeout(Duration::from_millis(300)).is_err());
    go_tx.send(()).unwrap();
    let loaded = loader.join().unwrap();
    assert_eq!(loaded.key.as_bytes(), &KEY);
    assert_eq!(loaded.token.as_str(), TOKEN);
    saver.join().unwrap();
    let back = v.load().unwrap().unwrap();
    assert_eq!(back.key.as_bytes(), &[7; 32]);
    assert_eq!(back.token.as_str(), "another-invented-token");
}

#[test]
fn keystore_vault_a_load_reads_both_items_under_one_hold() {
    use std::sync::{Arc, Mutex, Weak};

    // The witness: at each read, how many holds the secrets have seen. One hold across the
    // load gives the same count at both reads; a hold per read would give two.
    let v = Arc::new(vault());
    save(&v).unwrap();
    let seen: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
    let weak: Weak<KeystoreVault<FakeCalls>> = Arc::downgrade(&v);
    let record = Arc::clone(&seen);
    fake(&v).on_read(Arc::new(move |name: &str| {
        if let Some(v) = weak.upgrade() {
            record
                .lock()
                .unwrap()
                .push((name.to_owned(), v.secrets().holds()));
        }
    }));
    assert!(v.load().unwrap().is_some());
    let seen = seen.lock().unwrap().clone();
    let names: Vec<&str> = seen.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(names, ["sync-key", "sync-token"]);
    assert_eq!(seen[0].1, seen[1].1, "one hold across both reads");
}

#[test]
fn keystore_secrets_remove_and_put_clear_a_left_temp_file() {
    let v = vault();
    save(&v).unwrap();
    let temp = format!("sync-key{TEMP_SUFFIX}");
    fake(&v)
        .state()
        .files
        .insert(temp.clone(), b"interrupted write".to_vec());
    v.secrets().remove(Item::SyncKey).unwrap();
    assert!(!fake(&v).state().files.contains_key(&temp));
    assert!(file(&v, Item::SyncKey).is_none());
    // Only the temp left: removal deletes it.
    fake(&v).state().files.insert(temp.clone(), vec![1]);
    v.secrets().remove(Item::SyncKey).unwrap();
    assert!(!fake(&v).state().files.contains_key(&temp));
    // A write deletes a left temp file first.
    fake(&v).state().files.insert(temp.clone(), vec![1]);
    v.secrets().put(Item::SyncKey, &KEY).unwrap();
    assert!(!fake(&v).state().files.contains_key(&temp));
    assert!(file(&v, Item::SyncKey).is_some());
    // A temp file that cannot be deleted fails the removal, after the item's file was tried.
    fake(&v).state().files.insert(temp.clone(), vec![1]);
    fake(&v).fail(Op::Delete, Some("sync-key.tmp"), io::ErrorKind::Other);
    assert!(v.secrets().remove(Item::SyncKey).is_err());
    assert!(file(&v, Item::SyncKey).is_none());
}

/// The address the tests' keys are saved for (`host:port`).
const ADDRESS: &str = "api.anthropic.com:443";

fn api_keys() -> KeystoreApiKeys<FakeCalls> {
    KeystoreApiKeys::new(Secrets::new(FakeCalls::default()))
}

#[test]
fn keystore_api_key_saved_key_loads_back_trimmed() {
    let k = api_keys();
    assert!(!k.has().unwrap());
    assert!(k.anthropic_key().unwrap().is_none());
    k.save("  sk-invented-api-key \n", ADDRESS).unwrap();
    assert!(k.has().unwrap());
    let saved = k.anthropic_key().unwrap().unwrap();
    assert_eq!(saved.address(), Some(ADDRESS));
    assert_eq!(
        saved.into_key(),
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
        let e = k.save(key, ADDRESS).unwrap_err();
        assert!(matches!(e, ApiKeyError::Invalid(_)), "{e:?}");
        assert!(!format!("{e} {e:?}").contains("kkkk"));
    }
    assert!(k.secrets().calls().state().calls.is_empty());
    k.save(&"k".repeat(MAX_API_KEY_BYTES), ADDRESS).unwrap();
    assert!(k.has().unwrap());
}

#[test]
fn keystore_api_key_a_damaged_key_reads_as_none_and_failures_name_no_key() {
    let k = api_keys();
    k.save("sk-invented-api-key", ADDRESS).unwrap();
    k.secrets().calls().change_key();
    assert!(k.anthropic_key().unwrap().is_none());
    assert!(!k.has().unwrap());
    // Not UTF-8, or blank once trimmed: no key.
    for bytes in [vec![0xFF, 0x00], b"   ".to_vec()] {
        k.secrets().put(Item::ApiKey, &bytes).unwrap();
        assert!(k.anthropic_key().unwrap().is_none());
    }

    let k = api_keys();
    k.save("sk-invented-api-key", ADDRESS).unwrap();
    for op in [Op::Read, Op::Unwrap, Op::Write, Op::Delete] {
        k.secrets().calls().fail(op, None, io::ErrorKind::Other);
        let e = match op {
            Op::Read | Op::Unwrap => k.anthropic_key().unwrap_err(),
            Op::Write => k.save("sk-invented-api-key", ADDRESS).unwrap_err(),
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

/// T10.10c: the item `api-key` holds the runtime's key record (the key with the address it was
/// saved for), pinned byte for byte, and is still wrapped with the item's own name bound: its
/// file under another item's name does not open.
#[test]
fn keystore_api_key_record_bytes_are_pinned_and_the_name_binding_is_unchanged() {
    let k = api_keys();
    k.save(" sk-invented-api-key ", ADDRESS).unwrap();
    let Read::Secret(plain) = k.secrets().get(Item::ApiKey).unwrap() else {
        panic!("saved");
    };
    assert_eq!(
        plain.as_slice(),
        b"\x01\x00\x00\x00api.anthropic.com:443\x00sk-invented-api-key"
    );
    assert_eq!(Item::ApiKey.file_name(), "api-key");
    assert_eq!(Item::ApiKey.aad(), b"earshot-keystore v1 api-key");
    // The wrapped file moved under another item's name: its name is bound in, so it does not
    // open there. The control: in its own place it does.
    let wrapped = k.secrets().calls().state().files["api-key"].clone();
    k.secrets()
        .calls()
        .state()
        .files
        .insert(Item::SyncToken.file_name().to_owned(), wrapped);
    assert!(matches!(
        k.secrets().get(Item::SyncToken).unwrap(),
        Read::Damaged
    ));
    assert!(matches!(
        k.secrets().get(Item::ApiKey).unwrap(),
        Read::Secret(_)
    ));
}

/// An item saved before T10.10c (the key's text alone) reads as the key with no address, which
/// the runtime uses only on the binding it read; an item of another record version reads as no
/// key, as a damaged one.
#[test]
fn keystore_api_key_old_item_reads_unaddressed_and_a_newer_one_as_none() {
    let k = api_keys();
    k.secrets()
        .put(Item::ApiKey, b"sk-invented-old-key")
        .unwrap();
    let old = k.anthropic_key().unwrap().unwrap();
    assert_eq!(old.address(), None);
    assert_eq!(
        old.into_key(),
        earshot_runtime::summary_settings::ApiKey::new("sk-invented-old-key").unwrap()
    );
    k.secrets()
        .put(
            Item::ApiKey,
            b"\x02\x00\x00\x00api.anthropic.com:443\x00sk-invented",
        )
        .unwrap();
    assert!(k.anthropic_key().unwrap().is_none());
    assert!(!k.has().unwrap());
}
