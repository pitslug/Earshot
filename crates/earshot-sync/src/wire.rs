//! The relay's JSON calls (docs/sync-spec.md section 3), shared by the sync client and
//! `earshot-sync-server` so the two can only drift in one commit.
//!
//! Binary fields are standard padded base64 ([`B64`]). Nothing here is secret except
//! [`RegisterRequest::setup_secret`] and [`RegisterResponse::token`], whose `Debug` shows
//! nothing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The header carrying the highest envelope format the calling device writes.
pub const FORMAT_HEADER: &str = "Earshot-Sync-Format";

/// The largest decoded row body the relay accepts (the client seals at most
/// [`crate::MAX_PLAINTEXT`], so a sealed row always fits).
pub const MAX_ROW_BODY: usize = 256 * 1024;

/// The largest request body the relay accepts.
pub const MAX_REQUEST: usize = 4 * 1024 * 1024;

/// The most row-number ranges a pull names in `mine` (T10.8p, docs/sync-spec.md section 19;
/// 16, a judgement: a tick's pushes are a few requests). Past it the oldest ranges go and their
/// rows come back as before, never left out.
pub const MAX_OWN_RANGES: usize = 16;

/// The rows a device's own pushes of one tick were numbered with (T10.8p, docs/sync-spec.md
/// section 19): the `mine` parameter of a pull, which asks the relay to leave out those rows
/// while the copy it holds is still the caller's. Held in memory for one tick only, never
/// stored: a range names only rows the store read and sent in this tick.
///
/// Always normalised: ascending, `lo <= hi`, no two ranges overlapping or exactly adjacent
/// (adjacent ones are one range), at most [`MAX_OWN_RANGES`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnRanges(Vec<(u64, u64)>);

impl OwnRanges {
    /// No ranges.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the rows numbered `lo..=hi`. Ignored when `lo > hi`, when `hi` is past what the
    /// relay numbers (`i64::MAX`) or when it overlaps a range held (a push of this tick never
    /// gets a number twice). Merged only with a range it is exactly adjacent to, never across a
    /// gap (another device's row may sit in it). Past [`MAX_OWN_RANGES`] the lowest-numbered,
    /// the oldest, goes.
    pub fn add(&mut self, lo: u64, hi: u64) {
        if lo > hi || hi > MAX_SEQ || self.0.iter().any(|&(a, b)| lo <= b && a <= hi) {
            return;
        }
        let at = self.0.partition_point(|&(a, _)| a < lo);
        self.0.insert(at, (lo, hi));
        // Merge with the next range, then with the previous, when exactly adjacent.
        if at + 1 < self.0.len() && self.0[at].1 + 1 == self.0[at + 1].0 {
            self.0[at].1 = self.0[at + 1].1;
            self.0.remove(at + 1);
        }
        if at > 0 && self.0[at - 1].1 + 1 == self.0[at].0 {
            self.0[at - 1].1 = self.0[at].1;
            self.0.remove(at);
        }
        while self.0.len() > MAX_OWN_RANGES {
            self.0.remove(0);
        }
    }

    /// The ranges, ascending.
    #[must_use]
    pub fn ranges(&self) -> &[(u64, u64)] {
        &self.0
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The `mine` query value (`<lo>-<hi>[,<lo>-<hi>...]`); `None` when there are no ranges.
    #[must_use]
    pub fn query_value(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let parts: Vec<String> = self.0.iter().map(|(a, b)| format!("{a}-{b}")).collect();
        Some(parts.join(","))
    }

    /// Reads a `mine` value; `None` when it cannot be used (empty, not decimal digits, a range
    /// with `lo > hi`, ranges out of order or overlapping, more than [`MAX_OWN_RANGES`], or a
    /// number past `i64::MAX`). The relay treats `None` as no `mine` at all: it fails open.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let number = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse().ok().filter(|n| *n <= MAX_SEQ)
        };
        let mut out: Vec<(u64, u64)> = Vec::new();
        for part in text.split(',') {
            let (lo, hi) = part.split_once('-')?;
            let (lo, hi) = (number(lo)?, number(hi)?);
            if lo > hi || out.last().is_some_and(|&(_, prev)| lo <= prev) {
                return None;
            }
            out.push((lo, hi));
            if out.len() > MAX_OWN_RANGES {
                return None;
            }
        }
        Some(Self(out))
    }
}

/// The highest row number a relay gives out (its sequence column is SQLite's signed 64 bits).
const MAX_SEQ: u64 = i64::MAX.unsigned_abs();

/// The largest decoded presence blob the relay accepts.
pub const MAX_PRESENCE: usize = 16 * 1024;

/// Rows per pull when the client names no limit, and the most it may name.
pub const PULL_DEFAULT: u32 = 200;
/// See [`PULL_DEFAULT`].
pub const PULL_MAX: u32 = 500;

/// How long a pairing slot lives, in seconds.
pub const SLOT_TTL_S: u64 = 600;

/// How far past the relay's own clock a pushed row's stamp may be before the push is refused
/// ([`ErrorWord::ClockAhead`], T14.44). 24 hours, a judgement: wide enough for any time zone
/// or daylight-saving mistake and for clocks that drift, far too narrow for a clock set to the
/// wrong day, month or year. It equals the window a device holds a pulled row by
/// (`earshot_store::MAX_CLOCK_AHEAD_MS`, pinned to this by a runtime test): the relay keeps
/// the copy with the latest stamp, so one row stamped in a far future would shadow every
/// later edit of it from a computer whose clock is right.
pub const MAX_STAMP_AHEAD_MS: u64 = 24 * 60 * 60 * 1000;

/// Bytes sent as standard padded base64.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct B64(pub Vec<u8>);

impl B64 {
    /// The bytes as the standard padded base64 text they are sent as (for a query parameter,
    /// which the caller percent-encodes).
    #[must_use]
    pub fn text(&self) -> String {
        STANDARD.encode(&self.0)
    }
}

impl std::fmt::Debug for B64 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "B64({} bytes)", self.0.len())
    }
}

impl Serialize for B64 {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for B64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD
            .decode(s.as_bytes())
            .map(B64)
            .map_err(|_| serde::de::Error::custom("not standard base64"))
    }
}

/// `POST /v1/devices`: register with the setup secret or a taken pairing slot.
#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// The device's id (16 bytes).
    pub device_id: B64,
    /// [`crate::Keys::key_check`] (32 bytes).
    pub key_check: B64,
    /// The container's setup secret (the first device, or any device the owner sets up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_secret: Option<String>,
    /// A pairing slot this device has taken ([`crate::PairingCode::slot`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<B64>,
}

impl std::fmt::Debug for RegisterRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterRequest")
            .field("setup_secret", &self.setup_secret.as_ref().map(|_| ".."))
            .field("slot", &self.slot.as_ref().map(|_| ".."))
            .finish_non_exhaustive()
    }
}

/// The answer to [`RegisterRequest`].
#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterResponse {
    /// The device's bearer token. Shown once; the relay keeps only its SHA-256.
    pub token: String,
}

impl std::fmt::Debug for RegisterResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegisterResponse(..)")
    }
}

/// `POST /v1/pairing`: offer the wrapped vault key in a slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingRequest {
    /// The slot ([`crate::PairingCode::slot`]).
    pub slot: B64,
    /// [`crate::PairingCode::wrap`]'s output.
    pub wrapped: B64,
}

/// The answer to [`PairingRequest`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PairingResponse {
    /// Seconds until the slot expires.
    pub expires_in_s: u64,
}

/// `POST /v1/pairing/take`: fetch a slot's wrapped key, once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeRequest {
    /// The slot.
    pub slot: B64,
}

/// The answer to [`TakeRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeResponse {
    /// The wrapped vault key.
    pub wrapped: B64,
}

/// A sealed row as pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireRow {
    /// The row key (16 bytes).
    pub key: B64,
    /// The row's `updated_at`: wall clock.
    pub wall_ms: u64,
    /// The row's `updated_at`: logical counter.
    pub logical: u32,
    /// The row's `updated_at`: node (16 bytes).
    pub node: B64,
    /// The sealed body.
    pub body: B64,
}

/// The length of a vault epoch ([`PushResponse::epoch`]).
pub const EPOCH_LEN: usize = 16;

/// `POST /v1/rows`.
///
/// `seen_seq` and `epoch` are new in T14.45 and optional both ways: a relay from before them
/// ignores fields it does not know (its request types never refused unknown fields), and a
/// client from before them sends neither.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushRequest {
    /// The highest envelope format the device writes.
    pub format: u32,
    /// The rows.
    pub rows: Vec<WireRow>,
    /// The highest sequence number of this vault the device has seen (its pull cursor, or what
    /// an earlier answer named). A relay that holds less has lost rows: it was restored from an
    /// older copy (T14.45).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_seq: Option<u64>,
    /// The vault epoch the device last saw, when it has seen one. The relay hears
    /// [`Self::seen_seq`] only together with the vault's own epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<B64>,
}

/// The answer to [`PushRequest`].
///
/// `epoch` and `max_seq` are new in T14.45; a client from before them ignores fields it does
/// not know, and a relay from before them sends neither.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushResponse {
    /// Rows stored.
    pub accepted: u32,
    /// Keys of rows the relay already held at the same or a later stamp.
    pub superseded: Vec<B64>,
    /// The vault's highest sequence number.
    pub seq: u64,
    /// The vault's epoch ([`EPOCH_LEN`] bytes): the same for as long as the relay's history is
    /// unbroken, across restarts and updates; new when the relay finds it has lost rows a device
    /// had seen. A device that sees it change reads the vault from the start and sends every
    /// row again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<B64>,
    /// The vault's highest sequence number before this request (before any of its rows was
    /// stored, and before the relay moved its numbering past what the device said it had
    /// seen). Below what the device has seen, the relay lost rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<u64>,
}

/// A row as pulled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulledRow {
    /// The relay's sequence number for it.
    pub seq: u64,
    /// The row key.
    pub key: B64,
    /// `updated_at`: wall clock.
    pub wall_ms: u64,
    /// `updated_at`: logical counter.
    pub logical: u32,
    /// `updated_at`: node.
    pub node: B64,
    /// The sealed body.
    pub body: B64,
}

/// The answer to `GET /v1/rows?after=<seq>&limit=<n>` (since T14.45 a device may add
/// `&seen=<seq>&epoch=<base64>`, the pull's [`PushRequest::seen_seq`] and
/// [`PushRequest::epoch`]; a relay from before them ignores both).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullResponse {
    /// Rows after the cursor, ascending.
    pub rows: Vec<PulledRow>,
    /// Whether another page exists.
    pub more: bool,
    /// The vault's format.
    pub vault_format: u32,
    /// The vault's epoch ([`PushResponse::epoch`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<B64>,
    /// The vault's highest sequence number before this request ([`PushResponse::max_seq`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seq: Option<u64>,
}

/// `POST /v1/presence`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceRequest {
    /// The sealed presence blob.
    pub blob: B64,
}

/// One device's presence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceEntry {
    /// The device.
    pub device_id: B64,
    /// Seconds since the relay received its blob, by the relay's clock.
    pub age_s: u64,
    /// The sealed blob.
    pub blob: B64,
}

/// The answer to `GET /v1/presence`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresenceResponse {
    /// Every registered device that has sent a blob.
    pub devices: Vec<PresenceEntry>,
}

/// One registered device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDevice {
    /// The device.
    pub device_id: B64,
    /// When it registered (Unix seconds, the relay's clock).
    pub created_unix_s: u64,
    /// Seconds since it last called the relay.
    pub age_s: u64,
}

/// The answer to `GET /v1/vault`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultResponse {
    /// The vault's format.
    pub vault_format: u32,
    /// Registered devices that are not revoked.
    pub devices: Vec<VaultDevice>,
}

/// `POST /v1/devices/revoke`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeRequest {
    /// The device to revoke (the caller itself for "Remove this computer").
    pub device_id: B64,
}

/// The answer to `GET /v1/health` (no auth; for checking a deployment by hand).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Always true when the relay answers.
    pub ok: bool,
    /// The relay's version (the workspace version).
    pub version: String,
}

/// An error answer: `{"error": <word>}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    /// [`ErrorWord::word`].
    pub error: String,
}

/// Every error the relay answers with. The client maps each to fixed copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorWord {
    /// 400: the request is not what the call takes.
    BadRequest,
    /// 401: no token, or a token the relay does not know or has revoked.
    UnknownDevice,
    /// 403: the setup secret is wrong.
    BadSecret,
    /// 404: no such pairing slot (unknown, expired or used).
    NoSlot,
    /// 404: no such call (an unknown path or method).
    NotFound,
    /// 409: the device's key check is not the vault's: join with a pairing code.
    KeyMismatch,
    /// 409: the vault holds rows of a newer format than the device writes: update Earshot.
    UpdateNeeded,
    /// 409: a pairing code cannot register a device id that is registered and not revoked (a
    /// revoked one comes back with a code); only the setup secret re-registers a live one.
    DeviceExists,
    /// 409: a pushed row is stamped more than [`MAX_STAMP_AHEAD_MS`] past the relay's clock
    /// (T14.44); nothing of the push is stored. A client from before this word existed reads
    /// it as an answer it does not understand: a failed push it retries, its rows still queued.
    ClockAhead,
    /// 413: over a size limit.
    TooLarge,
    /// 429: too many failed attempts from this address; wait a minute.
    SlowDown,
    /// 500: the relay's own problem (its database).
    Internal,
}

impl ErrorWord {
    /// Every word, for tests and the client's copy table.
    pub const ALL: [Self; 12] = [
        Self::BadRequest,
        Self::UnknownDevice,
        Self::BadSecret,
        Self::NoSlot,
        Self::NotFound,
        Self::KeyMismatch,
        Self::UpdateNeeded,
        Self::DeviceExists,
        Self::ClockAhead,
        Self::TooLarge,
        Self::SlowDown,
        Self::Internal,
    ];

    /// The word on the wire.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::UnknownDevice => "unknown_device",
            Self::BadSecret => "bad_secret",
            Self::NoSlot => "no_slot",
            Self::NotFound => "not_found",
            Self::KeyMismatch => "key_mismatch",
            Self::UpdateNeeded => "update_needed",
            Self::DeviceExists => "device_exists",
            Self::ClockAhead => "clock_ahead",
            Self::TooLarge => "too_large",
            Self::SlowDown => "slow_down",
            Self::Internal => "internal",
        }
    }

    /// The HTTP status it comes with.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::UnknownDevice => 401,
            Self::BadSecret => 403,
            Self::NoSlot | Self::NotFound => 404,
            Self::KeyMismatch | Self::UpdateNeeded | Self::DeviceExists | Self::ClockAhead => 409,
            Self::TooLarge => 413,
            Self::SlowDown => 429,
            Self::Internal => 500,
        }
    }

    /// The word for a wire word, `None` for one this build does not know.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.word() == word)
    }
}
