//! Tests of sealing, row keys, the audio guard and pairing codes (T11.2a).

use earshot_core::identity::{DeviceId, EntityId, HlcTimestamp, SyncMeta};
use earshot_core::model::Meeting;
use earshot_core::prompt::Template;

use crate::seal::seal_plaintext;
use crate::*;

const DEVICE: DeviceId =
    DeviceId::from_bytes([0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 9]);

fn id(n: u8) -> EntityId {
    EntityId::from_bytes([0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, n])
}

fn stamp(wall_ms: u64, logical: u32) -> HlcTimestamp {
    HlcTimestamp {
        wall_ms,
        logical,
        node: DEVICE,
    }
}

fn key(n: u8) -> VaultKey {
    VaultKey::from_bytes([n; 32])
}

/// An invented meeting.
fn meeting(n: u8, title: &str) -> Meeting {
    let at = stamp(1_800_000_000_000, 0);
    Meeting {
        id: id(n),
        meta: SyncMeta {
            created_at: at,
            updated_at: stamp(1_800_000_000_500, 2),
            deleted: false,
            origin_device_id: DEVICE,
        },
        title: title.into(),
        started_unix_ms: 1_800_000_000_000,
        utc_offset_minutes: 600,
        duration_ms: Some(60_000),
        tags: vec!["planning".into()],
        template: Template::General,
        folder_id: None,
        summary_kept_local: true,
    }
}

fn opened(o: Opened) -> OpenedRow {
    match o {
        Opened::Row(r) => r,
        Opened::NewerFormat(f) => panic!("newer format {f}"),
    }
}

#[test]
fn sync_sealed_row_opens_to_the_same_envelope() {
    let keys = key(1).keys();
    let m = meeting(1, "Invented planning chat");
    let sealed = seal_row(&keys, &m).unwrap();
    assert_eq!(sealed.key, keys.row_key(m.id));
    assert_eq!(sealed.stamp, m.meta.updated_at);
    // The relay sees neither the title nor the id.
    let hay = String::from_utf8_lossy(&sealed.body);
    assert!(!hay.contains("Invented"));
    assert!(!hay.contains(&m.id.to_string()));
    let row = opened(open_row(&keys, sealed.key, sealed.stamp, &sealed.body).unwrap());
    assert_eq!(row.format, ENVELOPE_FORMAT);
    assert_eq!(row.entity, "meeting");
    assert_eq!(row.id, m.id);
    assert_eq!(row.meta, m.meta);
    let back: Meeting = serde_json::from_value(serde_json::json!({
        "id": row.id, "meta": row.meta,
        "title": row.record["title"], "started_unix_ms": row.record["started_unix_ms"],
        "utc_offset_minutes": row.record["utc_offset_minutes"],
        "duration_ms": row.record["duration_ms"], "tags": row.record["tags"],
        "template": row.record["template"], "folder_id": row.record["folder_id"],
        "summary_kept_local": row.record["summary_kept_local"],
    }))
    .unwrap();
    assert_eq!(back, m);
    // Two seals of one row differ (a fresh nonce each time) and both open.
    let again = seal_row(&keys, &m).unwrap();
    assert_ne!(again.body, sealed.body);
    open_row(&keys, again.key, again.stamp, &again.body).unwrap();
}

#[test]
fn sync_sealed_row_refuses_any_change() {
    let keys = key(1).keys();
    let m = meeting(1, "Invented");
    let s = seal_row(&keys, &m).unwrap();
    // Every byte flipped, one at a time: the leading byte is the version, the rest the tag.
    for i in 0..s.body.len() {
        let mut body = s.body.clone();
        body[i] ^= 0x01;
        let want = if i == 0 {
            Unreadable::Version
        } else {
            Unreadable::Tag
        };
        assert_eq!(
            open_row(&keys, s.key, s.stamp, &body),
            Err(want),
            "byte {i}"
        );
    }
    // Another vault, another row key, another stamp: all refused by the tag.
    assert_eq!(
        open_row(&key(2).keys(), s.key, s.stamp, &s.body),
        Err(Unreadable::Tag)
    );
    assert_eq!(
        open_row(&keys, keys.row_key(id(2)), s.stamp, &s.body),
        Err(Unreadable::Tag)
    );
    let other_node = HlcTimestamp {
        node: DeviceId::from_bytes([7; 16]),
        ..s.stamp
    };
    for other in [
        stamp(1_800_000_000_501, 2),
        stamp(1_800_000_000_500, 3),
        other_node,
    ] {
        assert_eq!(open_row(&keys, s.key, other, &s.body), Err(Unreadable::Tag));
    }
    // Cut short.
    assert_eq!(
        open_row(&keys, s.key, s.stamp, &s.body[..20]),
        Err(Unreadable::Version)
    );
    // Control: the untouched body opens.
    open_row(&keys, s.key, s.stamp, &s.body).unwrap();
}

#[test]
fn sync_row_filed_under_another_id_or_stamp_is_refused() {
    let keys = key(1).keys();
    let m = meeting(1, "Invented");
    let plaintext = {
        let mut v = serde_json::to_value(earshot_core::identity::sync_envelope(&m)).unwrap();
        v["format"] = 1.into();
        serde_json::to_vec(&v).unwrap()
    };
    // Sealed consistently, but filed under another row's key: the id check catches it.
    let s = seal_plaintext(&keys, keys.row_key(id(2)), m.meta.updated_at, &plaintext).unwrap();
    assert_eq!(
        open_row(&keys, s.key, s.stamp, &s.body),
        Err(Unreadable::Id)
    );
    // Filed at another stamp than its own updated_at: the stamp check catches it.
    let later = stamp(1_800_000_009_000, 0);
    let s = seal_plaintext(&keys, keys.row_key(m.id), later, &plaintext).unwrap();
    assert_eq!(
        open_row(&keys, s.key, s.stamp, &s.body),
        Err(Unreadable::Stamp)
    );
    // Control: filed where it belongs, it opens.
    let s = seal_plaintext(&keys, keys.row_key(m.id), m.meta.updated_at, &plaintext).unwrap();
    opened(open_row(&keys, s.key, s.stamp, &s.body).unwrap());
}

#[test]
fn sync_newer_format_is_kept_not_refused_and_bad_json_is_unreadable() {
    let keys = key(1).keys();
    let k = keys.row_key(id(1));
    let at = stamp(1_800_000_000_500, 2);
    // A newer Earshot may change the envelope's shape: only the format is read.
    let newer = ENVELOPE_FORMAT + 1;
    let plain = format!(r#"{{"format":{newer},"anything":["new"]}}"#);
    let s = seal_plaintext(&keys, k, at, plain.as_bytes()).unwrap();
    assert_eq!(
        open_row(&keys, k, at, &s.body),
        Ok(Opened::NewerFormat(newer))
    );
    for bad in [
        &br#"{"format":1}"#[..],
        b"[]",
        b"not json",
        br#"{"format":"1"}"#,
    ] {
        let s = seal_plaintext(&keys, k, at, bad).unwrap();
        assert_eq!(
            open_row(&keys, k, at, &s.body),
            Err(Unreadable::Json),
            "{bad:?}"
        );
    }
}

#[test]
fn sync_row_keys_and_key_checks_depend_on_the_vault_and_the_id() {
    let (a, b) = (key(1).keys(), key(2).keys());
    assert_eq!(a.row_key(id(1)), key(1).keys().row_key(id(1)));
    assert_ne!(a.row_key(id(1)), a.row_key(id(2)));
    assert_ne!(a.row_key(id(1)), b.row_key(id(1)));
    assert_eq!(a.key_check(), key(1).keys().key_check());
    assert_ne!(a.key_check(), b.key_check());
    // The row key is not the id: the relay learns no creation time.
    assert_ne!(&a.row_key(id(1)).0, id(1).as_uuid().as_bytes());
    // Known answers: the wire format, computed independently of this crate with Python's
    // standard library (RFC 5869 HKDF-SHA256 with an empty salt, then HMAC-SHA256; the
    // vault key 32 bytes of 0x01, the id `id(1)`). A change here makes every vault unreadable.
    assert_eq!(hex(&a.row_key(id(1)).0), ROW_KEY_PIN);
    assert_eq!(hex(&a.key_check()), KEY_CHECK_PIN);
}

const ROW_KEY_PIN: &str = "91d0cac5483a56b6d884fc127ea3645a";
const KEY_CHECK_PIN: &str = "df1680d315d39ba6cbbda7f847ed496208a7e0bb769486868a6bbd27d67d2ea6";

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The associated data and the sealed layout are wire format too: seal and open share the
/// code, so a change of field order, byte order or label would pass every round trip. These
/// bytes are written out by hand from docs/sync-spec.md section 2.3.
#[test]
fn sync_associated_data_and_sealed_layout_are_the_spec_bytes() {
    let key = RowKey([0xAA; 16]);
    let at = HlcTimestamp {
        wall_ms: 0x0102_0304_0506_0708,
        logical: 0x090A_0B0C,
        node: DeviceId::from_bytes([0xBB; 16]),
    };
    let mut want = b"earshot-row-v1".to_vec();
    want.extend([0xAA; 16]);
    want.extend([1, 2, 3, 4, 5, 6, 7, 8]);
    want.extend([9, 10, 11, 12]);
    want.extend([0xBB; 16]);
    assert_eq!(crate::seal::row_aad(&key, &at), want);
    let mut want = b"earshot-presence-v1".to_vec();
    want.extend(DEVICE.as_uuid().as_bytes());
    assert_eq!(crate::seal::presence_aad(DEVICE), want);
    // 0x01 | 24-byte nonce | ciphertext | 16-byte tag.
    let keys = key_of(1);
    let s = seal_presence(&keys, DEVICE, b"abc").unwrap();
    assert_eq!(s[0], 0x01);
    assert_eq!(s.len(), 1 + 24 + 3 + 16);
}

fn key_of(n: u8) -> Keys {
    key(n).keys()
}

#[test]
fn sync_presence_opens_only_for_its_own_device() {
    let keys = key(1).keys();
    let blob = br#"{"v":1,"name":"Desk"}"#;
    let s = seal_presence(&keys, DEVICE, blob).unwrap();
    assert_eq!(open_presence(&keys, DEVICE, &s).unwrap(), blob);
    let other = DeviceId::from_bytes([7; 16]);
    assert_eq!(open_presence(&keys, other, &s), Err(Unreadable::Tag));
    // A presence blob is not a row, even under the same vault.
    assert_eq!(
        open_row(&keys, keys.row_key(id(1)), stamp(0, 0), &s),
        Err(Unreadable::Tag)
    );
}

#[test]
fn sync_audio_and_oversized_plaintext_are_refused_before_sealing() {
    let keys = key(1).keys();
    for title in [
        "fLaC",
        "before OggS after",
        // Printable size bytes, and a real header's, which JSON escapes.
        "RIFF1234WAVE",
        "RIFF\u{24}\u{8}\u{0}\u{0}WAVEfmt ",
        "RIFF\u{ff}\u{ff}\u{ff}\u{7f}WAVE",
        "[102,76,97,67,0,0,0,34]",
        "[82,73,70,70,36,0]",
        "[79,103,103,83]",
        "ZkxhQwAAACI=",
        "UklGRiQAAABXQVZF",
        "T2dnUwACAAAA",
    ] {
        assert_eq!(
            seal_row(&keys, &meeting(1, title)),
            Err(SealError::Refused(PlaintextRefused::AudioSignature)),
            "{title:?}"
        );
    }
    let big = "a".repeat(MAX_PLAINTEXT);
    assert_eq!(
        seal_row(&keys, &meeting(1, &big)),
        Err(SealError::Refused(PlaintextRefused::TooLarge))
    );
    // Words a transcript can hold are not audio: "RIFF" alone, a lower-case "flac", numbers.
    for title in [
        "A RIFF on the old plan",
        "we exported it as flac",
        "82, 73, 70 and 70 are the totals",
    ] {
        seal_row(&keys, &meeting(1, title)).unwrap();
    }
    assert_eq!(check_plaintext(&vec![b'a'; MAX_PLAINTEXT]), Ok(()));
    assert_eq!(
        check_plaintext(&vec![b'a'; MAX_PLAINTEXT + 1]),
        Err(PlaintextRefused::TooLarge)
    );
}

#[test]
fn sync_pairing_code_round_trips_as_typed() {
    for _ in 0..64 {
        let code = PairingCode::generate().unwrap();
        let shown = code.to_string();
        let groups: Vec<&str> = shown.split('-').collect();
        assert_eq!(
            groups.iter().map(|g| g.len()).collect::<Vec<_>>(),
            [5, 5, 5, 5, 6],
            "{shown}"
        );
        assert!(
            shown
                .chars()
                .all(|c| c == '-' || "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c))
        );
        // Lower case, no dashes, spaces: the same code.
        let typed = shown.to_lowercase().replace('-', " ");
        let back = PairingCode::parse(&typed).unwrap();
        assert_eq!(back.slot(), code.slot());
        assert_eq!(back.to_string(), shown);
    }
    // Crockford's look-alikes: I and L read as 1, O as 0.
    let ones = PairingCode::parse("11111-00000-11111-00000-111110").unwrap();
    let typed = PairingCode::parse("iIlLl-oOoOo-11111-00000-11111o").unwrap();
    assert_eq!(ones.slot(), typed.slot());
    assert_eq!(
        PairingCode::parse("U1111-00000-11111-00000-111110").err(),
        Some(BadCode::Character)
    );
    assert_eq!(
        PairingCode::parse("11111-00000").err(),
        Some(BadCode::Length)
    );
    assert_eq!(
        PairingCode::parse("11111-00000-11111-00000-1111100").err(),
        Some(BadCode::Length)
    );
    // The last character holds 3 bits: one with a spare bit set is a typing mistake.
    assert_eq!(
        PairingCode::parse("11111-00000-11111-00000-111111").err(),
        Some(BadCode::Padding)
    );
}

#[test]
fn sync_pairing_code_wraps_the_vault_key_for_the_joining_device() {
    let vault = VaultKey::generate().unwrap();
    let code = PairingCode::generate().unwrap();
    let wrapped = code.wrap(&vault).unwrap();
    assert!(!wrapped.windows(32).any(|w| w == vault.as_bytes()));
    let joined = PairingCode::parse(&code.to_string())
        .unwrap()
        .unwrap_key(&wrapped)
        .unwrap();
    assert_eq!(joined.as_bytes(), vault.as_bytes());
    assert_eq!(joined.keys().key_check(), vault.keys().key_check());
    // Another code opens nothing.
    let wrong = PairingCode::generate().unwrap();
    assert_eq!(wrong.unwrap_key(&wrapped).err(), Some(Unreadable::Tag));
    // The slot names the code without revealing the wrapping key or the vault key.
    let slot = code.slot();
    assert!(!vault.as_bytes().windows(SLOT_LEN).any(|w| w == slot));
}

#[test]
fn sync_debug_never_shows_key_material() {
    let vault = key(0xAB);
    let code = PairingCode::parse("ABCDE-FGHJK-MNPQR-STVWX-YZ0120").unwrap();
    for shown in [
        format!("{vault:?}"),
        format!("{:?}", vault.keys()),
        format!("{code:?}"),
    ] {
        assert!(
            !shown.contains("ab") && !shown.contains("AB") && !shown.contains("171"),
            "{shown}"
        );
        assert!(shown.ends_with("(..)"), "{shown}");
    }
}

/// T12.77b8, T12.93 and T12.92: rows of formats 1 to 3, written before a raise, still open
/// under format 4; a format-2 speaker row reads as not ignored.
#[test]
fn sync_format_one_rows_still_open_after_the_raise() {
    assert_eq!(ENVELOPE_FORMAT, 4);
    let keys = key(1).keys();
    let m = meeting(1, "Invented review");
    for format in [1, 2, 3] {
        let mut plain = serde_json::to_value(earshot_core::identity::sync_envelope(&m)).unwrap();
        plain["format"] = format.into();
        let bytes = serde_json::to_vec(&plain).unwrap();
        let s = seal_plaintext(&keys, keys.row_key(m.id), m.meta.updated_at, &bytes).unwrap();
        let row = opened(open_row(&keys, s.key, s.stamp, &s.body).unwrap());
        assert_eq!((row.format, row.entity.as_str()), (format, "meeting"));
        let back: Meeting = serde_json::from_value(row.record).unwrap();
        assert_eq!(back, m);
    }
}

/// T12.93: a speaker row sealed by a format-2 build (no `ignored` field) opens and reads as
/// not ignored; a format-3 row carries the flag both ways.
#[test]
fn sync_speaker_row_carries_the_ignore_and_a_format_two_row_reads_not_ignored() {
    use earshot_core::diar::SpeakerRole;
    use earshot_core::model::Speaker;
    let keys = key(1).keys();
    let mut s = Speaker {
        id: id(7),
        meta: meeting(1, "x").meta,
        meeting_id: id(1),
        role: SpeakerRole::Remote,
        display_name: "Speaker 2".into(),
        person_id: None,
        ignored: true,
    };
    let sealed = seal_row(&keys, &s).unwrap();
    let row = opened(open_row(&keys, sealed.key, sealed.stamp, &sealed.body).unwrap());
    assert_eq!(row.format, ENVELOPE_FORMAT);
    let back: Speaker = serde_json::from_value(row.record).unwrap();
    assert_eq!(back, s);
    let mut plain = serde_json::to_value(earshot_core::identity::sync_envelope(&s)).unwrap();
    plain["format"] = 2.into();
    plain["record"].as_object_mut().unwrap().remove("ignored");
    let bytes = serde_json::to_vec(&plain).unwrap();
    let sealed = seal_plaintext(&keys, keys.row_key(s.id), s.meta.updated_at, &bytes).unwrap();
    let row = opened(open_row(&keys, sealed.key, sealed.stamp, &sealed.body).unwrap());
    assert_eq!(row.format, 2);
    let back: Speaker = serde_json::from_value(row.record).unwrap();
    s.ignored = false;
    assert_eq!(back, s);
}

/// T12.77b8: a voice sample of the largest dimension seals under the real `MAX_PLAINTEXT`,
/// with values chosen to print at their longest in both of serde_json's forms (exponent and
/// decimal).
#[test]
fn sync_voice_sample_of_the_largest_dimension_seals_within_the_plaintext_limit() {
    use earshot_core::diar::EmbeddingModelId;
    use earshot_core::voiceprint::{
        MAX_EMBEDDING_DIM, MAX_SAMPLE_SPEECH_MS, SampleRecord, VoiceprintSample,
    };
    let n = MAX_EMBEDDING_DIM;
    // One component carries the length; every other prints in exponent form at its longest.
    let mut exponent = vec![-f32::MIN_POSITIVE; n];
    exponent[0] = 0.999_999_94;
    // Every component the same, as long as a decimal f32 of that size prints.
    #[allow(clippy::cast_precision_loss)]
    let decimal = vec![-(1.0 / (n as f32).sqrt()).next_down(); n];
    for (what, vector) in [("exponent", exponent), ("decimal", decimal)] {
        let at = stamp(1_800_000_000_500, u32::MAX);
        let s = VoiceprintSample::from_stored(SampleRecord {
            id: id(1),
            meta: SyncMeta {
                created_at: at,
                updated_at: at,
                deleted: false,
                origin_device_id: DEVICE,
            },
            voiceprint_id: Some(id(2)),
            person_id: Some(id(3)),
            model: Some(EmbeddingModelId::new("m".repeat(64))),
            vector,
            speech_ms: Some(MAX_SAMPLE_SPEECH_MS),
            meeting_id: Some(id(4)),
            speaker_id: Some(id(5)),
        })
        .unwrap();
        let mut plain = serde_json::to_value(earshot_core::identity::sync_envelope(&s)).unwrap();
        plain["format"] = ENVELOPE_FORMAT.into();
        let len = serde_json::to_vec(&plain).unwrap().len();
        // About 99 kB in exponent form (2026-11-18): about half the limit to spare.
        assert!(len < MAX_PLAINTEXT, "{what}: {len} bytes");
        let sealed = seal_row(&keys_for_samples(), &s).unwrap();
        let row =
            opened(open_row(&keys_for_samples(), sealed.key, sealed.stamp, &sealed.body).unwrap());
        let back: VoiceprintSample = serde_json::from_value(row.record).unwrap();
        assert_eq!(back, s, "{what}");
    }
}

fn keys_for_samples() -> Keys {
    key(2).keys()
}

/// T12.92: a final segment row carries its final-pass run at format 4; a row sealed by a
/// format-3 build (no `pass_run`) opens and reads as having no run, which sync never drops.
#[test]
fn sync_segment_row_carries_its_pass_run_and_a_format_three_row_reads_none() {
    use earshot_core::asr::{MeetingTime, Segment, Word};
    use earshot_core::model::{SegmentRow, TranscriptPass};
    let keys = key(1).keys();
    let mut segment = Segment::from_words(
        id(8),
        id(2),
        vec![Word::new("Invented", 0, 400, 0.9)],
        MeetingTime::ZERO,
    );
    segment.speaker_id = Some(id(7));
    let mut s = SegmentRow {
        meta: meeting(1, "x").meta,
        meeting_id: id(1),
        pass: TranscriptPass::Final,
        segment,
        text_edited_at: None,
        pass_run: Some(id(9)),
    };
    let sealed = seal_row(&keys, &s).unwrap();
    let row = opened(open_row(&keys, sealed.key, sealed.stamp, &sealed.body).unwrap());
    assert_eq!(row.format, ENVELOPE_FORMAT);
    assert!(row.record.get("pass_run").is_some());
    let back: SegmentRow = serde_json::from_value(row.record).unwrap();
    assert_eq!(back, s);
    let mut plain = serde_json::to_value(earshot_core::identity::sync_envelope(&s)).unwrap();
    plain["format"] = 3.into();
    plain["record"].as_object_mut().unwrap().remove("pass_run");
    let bytes = serde_json::to_vec(&plain).unwrap();
    let sealed = seal_plaintext(&keys, keys.row_key(id(8)), s.meta.updated_at, &bytes).unwrap();
    let row = opened(open_row(&keys, sealed.key, sealed.stamp, &sealed.body).unwrap());
    assert_eq!(row.format, 3);
    let back: SegmentRow = serde_json::from_value(row.record).unwrap();
    s.pass_run = None;
    assert_eq!(back, s);
    // A row with no run leaves the field out, so its bytes are a format-3 row's.
    let plain = serde_json::to_value(earshot_core::identity::sync_envelope(&s)).unwrap();
    assert!(plain["record"].get("pass_run").is_none());
}

// ---- T14.45: the vault epoch travels in fields a 0.4.2 build never sees ----

/// The relay's row calls as 0.4.2 declared them (`v0.4.2:crates/earshot-sync/src/wire.rs`): the
/// same fields, the same derives, and no `deny_unknown_fields`, so serde skips what they do not
/// name. Frozen here: they are what a released client and relay parse with.
mod v042 {
    use serde::{Deserialize, Serialize};

    use crate::wire::{B64, PulledRow, WireRow};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PushRequest {
        pub format: u32,
        pub rows: Vec<WireRow>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PushResponse {
        pub accepted: u32,
        pub superseded: Vec<B64>,
        pub seq: u64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PullResponse {
        pub rows: Vec<PulledRow>,
        pub more: bool,
        pub vault_format: u32,
    }
}

fn wire_row_of(n: u8) -> wire::WireRow {
    wire::WireRow {
        key: wire::B64(vec![n; 16]),
        wall_ms: 1_800_000_000_000 + u64::from(n),
        logical: 2,
        node: wire::B64(vec![9; 16]),
        body: wire::B64(vec![n, n, n]),
    }
}

/// What this build sends and answers is read by a 0.4.2 client and relay as before: the new
/// fields are skipped and every old one carries what it did.
#[test]
fn sync_wire_a_0_4_2_build_reads_this_builds_rows_calls() {
    let epoch = wire::B64(vec![7; wire::EPOCH_LEN]);
    // A push from this build, as a 0.4.2 relay parses it.
    let request = wire::PushRequest {
        format: 2,
        rows: vec![wire_row_of(1), wire_row_of(2)],
        seen_seq: Some(41),
        epoch: Some(epoch.clone()),
    };
    let json = serde_json::to_string(&request).unwrap();
    assert!(json.contains("\"seen_seq\":41") && json.contains("\"epoch\":\""));
    let old: v042::PushRequest = serde_json::from_str(&json).unwrap();
    assert_eq!((old.format, &old.rows), (2, &request.rows));
    // A push answer from this build's relay, as a 0.4.2 client parses it.
    let answer = wire::PushResponse {
        accepted: 1,
        superseded: vec![wire::B64(vec![2; 16])],
        seq: 43,
        epoch: Some(epoch.clone()),
        max_seq: Some(41),
    };
    let json = serde_json::to_string(&answer).unwrap();
    let old: v042::PushResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(
        (old.accepted, &old.superseded, old.seq),
        (1, &answer.superseded, 43)
    );
    // A pull answer from this build's relay, as a 0.4.2 client parses it.
    let page = wire::PullResponse {
        rows: vec![wire::PulledRow {
            seq: 5,
            key: wire::B64(vec![1; 16]),
            wall_ms: 10,
            logical: 0,
            node: wire::B64(vec![9; 16]),
            body: wire::B64(vec![1]),
        }],
        more: true,
        vault_format: 2,
        epoch: Some(epoch),
        max_seq: Some(9),
    };
    let json = serde_json::to_string(&page).unwrap();
    let old: v042::PullResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(
        (&old.rows, old.more, old.vault_format),
        (&page.rows, true, 2)
    );
}

/// What a 0.4.2 client sends and a 0.4.2 relay answers is read by this build: the fields they
/// lack read as absent, never as an error. A request of this build with nothing to say of the
/// vault is byte for byte a 0.4.2 request.
#[test]
fn sync_wire_this_build_reads_a_0_4_2_builds_rows_calls() {
    let old_request = v042::PushRequest {
        format: 2,
        rows: vec![wire_row_of(3)],
    };
    let json = serde_json::to_string(&old_request).unwrap();
    let new: wire::PushRequest = serde_json::from_str(&json).unwrap();
    assert_eq!((new.format, &new.rows), (2, &old_request.rows));
    assert!(new.seen_seq.is_none() && new.epoch.is_none());
    let plain = wire::PushRequest {
        format: 2,
        rows: vec![wire_row_of(3)],
        seen_seq: None,
        epoch: None,
    };
    assert_eq!(serde_json::to_string(&plain).unwrap(), json);

    let old_answer = v042::PushResponse {
        accepted: 2,
        superseded: Vec::new(),
        seq: 12,
    };
    let json = serde_json::to_string(&old_answer).unwrap();
    assert_eq!(json, r#"{"accepted":2,"superseded":[],"seq":12}"#);
    let new: wire::PushResponse = serde_json::from_str(&json).unwrap();
    assert_eq!((new.accepted, new.seq), (2, 12));
    assert!(new.epoch.is_none() && new.max_seq.is_none());

    let json = r#"{"rows":[],"more":false,"vault_format":2}"#;
    let new: wire::PullResponse = serde_json::from_str(json).unwrap();
    assert!(new.rows.is_empty() && !new.more);
    assert!(new.epoch.is_none() && new.max_seq.is_none());
    // The epoch as a query parameter is the text its JSON field carries.
    let epoch = wire::B64(vec![0xFB, 0xFF, 0xFE]);
    assert_eq!(epoch.text(), "+//+");
    assert_eq!(serde_json::to_string(&epoch).unwrap(), "\"+//+\"");
}

// ---- T10.8p: the rows a device's own pushes of one tick were numbered with ----

#[test]
fn sync_own_ranges_are_sorted_and_merged_only_when_exactly_adjacent() {
    let mut r = wire::OwnRanges::new();
    assert!(r.is_empty() && r.query_value().is_none());
    r.add(61, 70);
    r.add(50, 59);
    // Another device's row 60 sits between: never merged across the gap.
    assert_eq!(r.ranges(), &[(50, 59), (61, 70)]);
    assert_eq!(r.query_value().as_deref(), Some("50-59,61-70"));
    // Exactly adjacent on both sides: one range.
    r.add(60, 60);
    assert_eq!(r.ranges(), &[(50, 70)]);
    r.add(71, 71);
    r.add(40, 49);
    assert_eq!(r.ranges(), &[(40, 71)]);
}

#[test]
fn sync_own_ranges_ignore_reversed_overlapping_and_out_of_range_input() {
    let mut r = wire::OwnRanges::new();
    r.add(10, 20);
    r.add(5, 4);
    r.add(15, 25);
    r.add(1, 10);
    r.add(1, u64::MAX);
    assert_eq!(r.ranges(), &[(10, 20)]);
}

#[test]
fn sync_own_ranges_past_the_cap_drop_the_oldest() {
    let mut r = wire::OwnRanges::new();
    for k in 0..=wire::MAX_OWN_RANGES as u64 {
        r.add(k * 10, k * 10 + 5);
    }
    assert_eq!(r.ranges().len(), wire::MAX_OWN_RANGES);
    assert_eq!(r.ranges()[0], (10, 15), "the lowest-numbered went");
    let last = wire::MAX_OWN_RANGES as u64 * 10;
    assert_eq!(r.ranges().last(), Some(&(last, last + 5)));
}

#[test]
fn sync_own_ranges_round_trip_and_unusable_values_read_as_none() {
    let mut r = wire::OwnRanges::new();
    r.add(3, 3);
    r.add(7, 9);
    let text = r.query_value().unwrap();
    assert_eq!(wire::OwnRanges::parse(&text), Some(r));
    assert_eq!(
        wire::OwnRanges::parse("1-2,3-4").unwrap().ranges(),
        &[(1, 2), (3, 4)],
        "adjacent but not merged is still usable"
    );
    let too_many: Vec<String> = (0..=wire::MAX_OWN_RANGES)
        .map(|k| format!("{0}-{0}", k * 2))
        .collect();
    let past = format!("1-{}", u64::try_from(i64::MAX).unwrap() + 1);
    for bad in [
        "",
        "1",
        "1-",
        "-2",
        "a-2",
        "+1-2",
        " 1-2",
        "1-2,",
        "3-2",
        "1-5,5-6",
        "5-6,1-2",
        "1-2;3-4",
        too_many.join(",").as_str(),
        past.as_str(),
    ] {
        assert_eq!(wire::OwnRanges::parse(bad), None, "{bad:?}");
    }
    let at_cap: Vec<String> = (0..wire::MAX_OWN_RANGES)
        .map(|k| format!("{0}-{0}", k * 2))
        .collect();
    assert!(wire::OwnRanges::parse(&at_cap.join(",")).is_some());
}
