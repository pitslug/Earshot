//! The Summaries page settings (T7.4g): who writes the summary, the endpoint of "your own
//! endpoint" and the live summaries switch. Device-local (`local_state`, never synced, no
//! migration), one key each, written only through [`set_summary_settings`] in one
//! transaction, or with the order (`crate::summary_order`). Since T14.72 the writer is only the
//! order's mirror and the endpoint's provider only the online service picked
//! ([`crate::summary_order::set_online_service`]): saving these settings changes neither, and
//! settings whose provider differs from the stored one are refused
//! ([`SummarySettingsError::StaleProvider`]).
//!
//! - **Who writes the summary** ([`SummaryWriter`]): on this computer (the Models page's
//!   local model, the default), your own endpoint, Claude through the user's own Claude Code
//!   (T7.4ga; PLAN.md 3.9 exception: the prompt text is handed to the CLI, which sends it to
//!   Anthropic on the user's Claude.ai sign-in), OpenAI through the user's own Codex (T7.4gc;
//!   the same exception: Codex sends the text to OpenAI on the user's ChatGPT sign-in), or no
//!   summary.
//! - **The Claude Code model** (`settings/summary-claude-code-model`): what `--model` asks for
//!   (an alias such as `opus` or a full id), empty for Claude Code's own default; checked with
//!   [`earshot_llm::claude_code::check_model`].
//! - **The Claude Code effort** (`settings/summary-claude-code-effort`, T12.18): what
//!   `--effort` asks for, one word of [`Effort`] (`low` to `max`), empty for Claude Code's own
//!   default. The run passes it only when the installed CLI's `claude --help` lists the option.
//!   A stored word this build does not know reads as the default, reported.
//! - **The Codex model** (`settings/summary-codex-model`): what `-m` asks for (for example
//!   `gpt-5.6-luna`), empty for Codex's own default; checked with
//!   [`earshot_llm::codex::check_model`].
//! - **Your own endpoint** ([`EndpointProvider`], URL, model): checked with the rule a
//!   [`crate::summary::SummaryService`] applies ([`crate::summary::summary_allowlist`]: http
//!   only to loopback or a private LAN address, https otherwise, no credentials in the URL),
//!   plus no query or fragment (the address is shown on the page and stored as typed), and
//!   no part the client appends itself: Anthropic takes the API root only (no path), an
//!   OpenAI-compatible server its API base (usually `.../v1`) without `/chat/completions`. The
//!   endpoint is kept when another choice is made, so switching back needs no retyping.
//! - **The Anthropic API key** is never a setting: the app keeps it in the operating
//!   system's credential store and hands it over at use time through [`ApiKeyStore`]
//!   (PLAN T7.4g). Nothing here stores or prints it. It goes only where it was saved for
//!   (T14.31): an Anthropic address over plain http is refused unless it is this computer
//!   ([`earshot_net::is_loopback_url`]; the LAN is not enough for a key). The key's record
//!   names the host and port of the address it was saved for ([`KeyRecord`], T10.10c), and
//!   `settings/anthropic-key-address` mirrors that address for the page ([`bind_address`]).
//!   A key whose address differs from the one in the settings reads as no key: the mirror
//!   decides before the key is read ([`api_key_bound`], [`key_need`]), and the record's own
//!   address decides after it is read ([`endpoint_with_key`]), so a settings change and
//!   change back while the key is read (A, B, then A again) never sends a key saved for B to
//!   A. The summary is then skipped with the no-key banner and the page asks for the key
//!   again. A key saved before T10.10c has no address in its record and goes by the mirror
//!   alone, as before ([`SavedKey::unaddressed`]); one saved before T14.31 has neither and
//!   counts as saved for [`ANTHROPIC_DEFAULT_URL`] only. What this guards
//!   against is a changed address (a typo, a later edit, another provider's address), not a
//!   process that can edit the store: the bound address sits in the same store as the
//!   endpoint, so whatever can rewrite one can rewrite both. The key is bound to the address
//!   stored when it is saved, not to one typed on the page and not yet saved (the page saves
//!   the key on its own): a key saved before its address is asked for again once the address
//!   is saved.
//! - **Summarise during the meeting**: `settings/live-summaries`
//!   ([`crate::live_summaries::LIVE_SUMMARIES_KEY`]), honoured only with a summary on this
//!   computer (`host::live_summaries_for`).
//!
//! A stored value this build does not know reads as the default and is reported
//! ([`UnknownSetting`]), as the Models page settings do; a stored endpoint the rules refuse
//! reads as no endpoint, and "your own endpoint" without a usable one reads as the default
//! (on this computer), reported.

use std::fmt;

use earshot_store::Store;

use crate::RuntimeError;
use crate::live_summaries::{LIVE_SUMMARIES_KEY, StoredSwitch, live_summaries_setting};
pub use crate::local::UnknownSetting;
use crate::local::{DeviceRecord, Setting, read_setting};
use crate::summary::{SummaryConfig, summary_allowlist};
pub use earshot_llm::claude_code::Effort;
pub use earshot_llm::{ANTHROPIC_DEFAULT_URL, ApiKey};

#[cfg(test)]
#[path = "summary_settings_tests.rs"]
mod tests;

/// `local_state` key of who writes the summary.
pub const SUMMARY_WRITER_KEY: &str = "settings/summary-writer";
/// `local_state` key of the endpoint's provider.
pub const SUMMARY_PROVIDER_KEY: &str = "settings/summary-provider";
/// `local_state` key of the endpoint URL.
pub const SUMMARY_ENDPOINT_KEY: &str = "settings/summary-endpoint";
/// `local_state` key of the endpoint's model name.
pub const SUMMARY_ENDPOINT_MODEL_KEY: &str = "settings/summary-endpoint-model";
/// `local_state` key of the model Claude Code is asked for (T7.4ga).
pub const SUMMARY_CLAUDE_CODE_MODEL_KEY: &str = "settings/summary-claude-code-model";
/// `local_state` key of the model Codex is asked for (T7.4gc).
pub const SUMMARY_CODEX_MODEL_KEY: &str = "settings/summary-codex-model";
/// `local_state` key of the effort Claude Code is asked for (T12.18).
pub const SUMMARY_CLAUDE_CODE_EFFORT_KEY: &str = "settings/summary-claude-code-effort";
/// `local_state` key of the address the Anthropic API key was saved for (T14.31): `host:port`
/// as [`key_address`] gives it, never the key; the mirror of the address the key's own record
/// names (T10.10c). Written only by [`bind_address`] (through [`bind_api_key`] too) and
/// [`unbind_api_key`].
pub const ANTHROPIC_KEY_ADDRESS_KEY: &str = "settings/anthropic-key-address";

/// Longest model name accepted, in characters (as the message says; T12.36 follow-up).
pub const MAX_MODEL_NAME: usize = 200;
/// Longest endpoint URL accepted (bytes).
pub const MAX_URL: usize = 2048;

/// Who writes the summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SummaryWriter {
    /// The local model of the Models page; nothing leaves this computer.
    #[default]
    OnThisComputer,
    /// The user's own endpoint ([`SummarySettings::provider`], `url`, `model`).
    OwnEndpoint,
    /// Claude through the user's installed Claude Code CLI on their Claude.ai sign-in
    /// ([`SummarySettings::claude_model`]; T7.4ga).
    ClaudeCode,
    /// OpenAI through the user's installed Codex CLI on their ChatGPT sign-in
    /// ([`SummarySettings::codex_model`]; T7.4gc).
    Codex,
    /// No summary: transcript and speakers only.
    NoSummary,
}

impl SummaryWriter {
    /// Every value.
    pub const ALL: [Self; 5] = [
        Self::OnThisComputer,
        Self::OwnEndpoint,
        Self::ClaudeCode,
        Self::Codex,
        Self::NoSummary,
    ];

    /// The stored name: `local`, `endpoint`, `claude-code`, `codex`, `none`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnThisComputer => "local",
            Self::OwnEndpoint => "endpoint",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::NoSummary => "none",
        }
    }

    /// Reads [`SummaryWriter::as_str`].
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.as_str() == name)
    }
}

/// Which API the endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointProvider {
    /// An OpenAI-compatible server (`<url>/chat/completions`).
    #[default]
    OpenAiCompatible,
    /// The Anthropic Messages API (`<url>/v1/messages`) with the user's API key.
    Anthropic,
}

impl EndpointProvider {
    /// Every value.
    pub const ALL: [Self; 2] = [Self::OpenAiCompatible, Self::Anthropic];

    /// The stored name: `openai`, `anthropic`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai",
            Self::Anthropic => "anthropic",
        }
    }

    /// Reads [`EndpointProvider::as_str`].
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }
}

/// Every Summaries page setting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SummarySettings {
    /// Who writes the summary.
    pub writer: SummaryWriter,
    /// The endpoint's provider (kept when another writer is chosen).
    pub provider: EndpointProvider,
    /// The endpoint URL as typed (trimmed), empty when none is set.
    pub url: String,
    /// The model name sent to the endpoint (trimmed), empty when none is set.
    pub model: String,
    /// Summarise during the meeting (honoured only on this computer).
    pub live: bool,
    /// The model Claude Code is asked for (trimmed), empty for Claude Code's own default.
    pub claude_model: String,
    /// The effort Claude Code is asked for, `None` for Claude Code's own default (T12.18).
    pub claude_effort: Option<Effort>,
    /// The model Codex is asked for (trimmed), empty for Codex's own default (T7.4gc).
    pub codex_model: String,
}

impl SummarySettings {
    /// Whether the endpoint fields are filled in (not whether they pass the rules).
    #[must_use]
    pub fn has_endpoint(&self) -> bool {
        !self.url.is_empty() && !self.model.is_empty()
    }

    /// The endpoint's host as the page names it ("api.anthropic.com"), `None` without a
    /// usable URL.
    #[must_use]
    pub fn endpoint_host(&self) -> Option<String> {
        let url = earshot_net::validate_url(&self.url).ok()?;
        url.host_str()
            .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_owned())
    }

    /// Whether the endpoint is this computer or the local network (no warning on the
    /// page); `false` without a usable URL.
    #[must_use]
    pub fn endpoint_is_local(&self) -> bool {
        earshot_net::validate_url(&self.url).is_ok_and(|u| earshot_net::is_local_url(&u))
    }

    /// The service configuration of the endpoint with `api_key` (Anthropic only; an
    /// OpenAI-compatible endpoint is sent none).
    #[must_use]
    pub fn endpoint_config(&self, api_key: Option<ApiKey>) -> SummaryConfig {
        match self.provider {
            EndpointProvider::OpenAiCompatible => SummaryConfig::new(&self.url, &self.model),
            EndpointProvider::Anthropic => {
                SummaryConfig::anthropic(&self.url, &self.model, api_key)
            }
        }
    }
}

/// Why a Summaries setting was refused (nothing was stored).
#[derive(Debug)]
pub enum SummarySettingsError {
    /// "Your own endpoint" without an address.
    MissingUrl,
    /// "Your own endpoint" without a model name.
    MissingModel,
    /// The address is not one Earshot sends to (the reason, never the address).
    BadUrl(String),
    /// The model name is too long or holds control characters.
    BadModel,
    /// The Claude Code model name cannot be passed to Claude Code (why).
    BadClaudeModel(&'static str),
    /// The Codex model name cannot be passed to Codex (why).
    BadCodexModel(&'static str),
    /// The settings were read before the online service changed: their provider differs from
    /// the stored one (T14.72, docs/summary-order.md 12.7a).
    StaleProvider,
    /// The order would hold an online writer that is not the service picked (12.5).
    NotTheService,
    /// Reading or writing the store failed.
    Store(RuntimeError),
}

impl fmt::Display for SummarySettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingUrl => write!(f, "enter the endpoint's address"),
            Self::MissingModel => write!(f, "enter the model name the endpoint expects"),
            Self::BadUrl(why) => write!(f, "this address cannot be used: {why}"),
            Self::BadModel => write!(
                f,
                "the model name must be at most {MAX_MODEL_NAME} characters, without line breaks"
            ),
            Self::BadClaudeModel(why) => {
                write!(f, "this Claude Code model name cannot be used: {why}")
            }
            Self::BadCodexModel(why) => {
                write!(f, "this Codex model name cannot be used: {why}")
            }
            Self::StaleProvider => f.write_str(crate::summary_order::SETTINGS_CHANGED),
            Self::NotTheService => f.write_str(crate::summary_order::NOT_THE_SERVICE),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SummarySettingsError {}

impl From<RuntimeError> for SummarySettingsError {
    fn from(e: RuntimeError) -> Self {
        Self::Store(e)
    }
}

/// Why the API key could not be used or kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeyError {
    /// No key is saved (Anthropic needs one), or the saved key was saved for another address
    /// ([`api_key_bound`], T14.31): either way the user saves it again.
    Missing,
    /// This platform has no credential store Earshot uses.
    Unsupported,
    /// The key is not one Earshot can store (empty, too long, spaces or line breaks).
    Invalid(&'static str),
    /// The credential store failed (its own error text; never the key).
    Store(String),
}

impl fmt::Display for ApiKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(
                f,
                "summaries go to Anthropic, but no API key is saved: add it in Settings, \
                 Summaries, or choose another way to summarise"
            ),
            Self::Unsupported => write!(
                f,
                "keeping an API key needs Windows Credential Manager, which this system does \
                 not have"
            ),
            Self::Invalid(why) => write!(f, "this API key cannot be saved: {why}"),
            Self::Store(e) => write!(f, "Windows Credential Manager failed: {e}"),
        }
    }
}

impl std::error::Error for ApiKeyError {}

/// Where the app keeps the Anthropic API key (Windows Credential Manager in the desktop
/// app, Android Keystore on the phone, a fake in tests). Read only when a summary service is
/// built.
pub trait ApiKeyStore {
    /// The saved key with the address it was saved for, `None` when there is none: one read of
    /// one record ([`KeyRecord`]), so the key and its address always belong together.
    ///
    /// # Errors
    /// The store failed ([`ApiKeyError::Store`], [`ApiKeyError::Unsupported`]).
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError>;
}

/// A saved Anthropic API key and the address it was saved for (T10.10c), as one read of the
/// key record gives them. `Debug` shows the address and never the key ([`ApiKey`] is
/// redacted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedKey {
    key: ApiKey,
    address: Option<String>,
}

impl SavedKey {
    /// `key` saved for `address` (`host:port`, as [`key_address`] gives it).
    #[must_use]
    pub fn for_address(key: ApiKey, address: impl Into<String>) -> Self {
        Self {
            key,
            address: Some(address.into()),
        }
    }

    /// `key` from a record saved before T10.10c, which names no address: it counts as saved
    /// for the address `settings/anthropic-key-address` binds ([`endpoint_with_key`]).
    #[must_use]
    pub fn unaddressed(key: ApiKey) -> Self {
        Self { key, address: None }
    }

    /// The address the record names, `None` for a record from before T10.10c.
    #[must_use]
    pub fn address(&self) -> Option<&str> {
        self.address.as_deref()
    }

    /// The key itself.
    #[must_use]
    pub fn into_key(self) -> ApiKey {
        self.key
    }
}

/// The version of the key record [`KeyRecord`] writes (T10.10c).
pub const KEY_RECORD_VERSION: u32 = 1;

/// [`KeyRecord::new`] writes each version byte as one `char`, which is one UTF-8 byte only
/// below 0x80, and the reader tells versioned records from old ones by a first byte below 0x20.
const _: () = assert!(KEY_RECORD_VERSION > 0 && KEY_RECORD_VERSION < 0x20);

/// The bytes a credential store keeps for the Anthropic API key (T10.10c): the key together
/// with the address it was saved for, so a read can never pair a key with another save's
/// address. The one format of both apps (Windows Credential Manager's blob; the phone's
/// Keystore item `api-key`, encrypted there with the item's name bound, as before):
///
/// `version u32 LE (1) | address UTF-8 | 0x00 | key UTF-8`
///
/// A record from before T10.10c is the key's text alone. Every key ever saved passed
/// [`checked_key`] (no control character), so its first byte is never below 0x20, while a
/// versioned record's is (version 1 is `01 00 00 00`): the two cannot be confused. The bytes
/// are wiped when the record is dropped; `Debug` shows nothing of them.
pub struct KeyRecord(String);

impl KeyRecord {
    /// The record of `key` (after [`checked_key`]) saved for `address` ([`anthropic_key_address`]).
    ///
    /// # Errors
    /// [`ApiKeyError::Invalid`] for a key [`checked_key`] refuses; [`ApiKeyError::Store`] for an
    /// address that is empty or holds a control character (fixed words, never the key).
    pub fn new(address: &str, key: &str) -> Result<Self, ApiKeyError> {
        let key = checked_key(key)?;
        if address.is_empty() || address.chars().any(char::is_control) {
            return Err(ApiKeyError::Store(KEY_ADDRESS_UNUSABLE.to_owned()));
        }
        let mut text = String::with_capacity(4 + address.len() + 1 + key.len());
        // The version's bytes are ASCII (U+0001 and U+0000; a const assert beside `KEY_RECORD_VERSION`), so each is
        // one UTF-8 byte, the record stays a `String` and is wiped with
        // `earshot_net::wipe_string`.
        for b in KEY_RECORD_VERSION.to_le_bytes() {
            text.push(char::from(b));
        }
        text.push_str(address);
        text.push('\0');
        text.push_str(key);
        Ok(Self(text))
    }

    /// The bytes to store.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl Drop for KeyRecord {
    fn drop(&mut self) {
        earshot_net::wipe_string(&mut self.0);
    }
}

impl fmt::Debug for KeyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyRecord(<redacted>)")
    }
}

/// Why a stored key record cannot be read: damaged, or written by a newer version. Each app
/// words it as before (the desktop: a store error asking to save the key again; the phone: no
/// key, as a damaged item).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnreadableKeyRecord;

/// The key and address `bytes` hold ([`KeyRecord`]): `None` for an empty record, a key with no
/// address for a record from before T10.10c. A record of white space only reads as `None`, as
/// such a blob did before T10.10c.
///
/// # Errors
/// [`UnreadableKeyRecord`]: not UTF-8, an unknown version, no address, a control character, or
/// a blank key in a versioned record.
pub fn read_key_record(bytes: &[u8]) -> Result<Option<SavedKey>, UnreadableKeyRecord> {
    let Some(&first) = bytes.first() else {
        return Ok(None);
    };
    let text = std::str::from_utf8(bytes).map_err(|_| UnreadableKeyRecord)?;
    // Before T10.10c a blank blob was no key (`ApiKey::new` gave `None`); it still is. A
    // versioned record never is white space (U+0001 is not).
    if text.trim().is_empty() {
        return Ok(None);
    }
    if first >= 0x20 {
        // A record from before T10.10c: the key alone (`ApiKey::new` trims, as before).
        return ApiKey::new(text)
            .map(|k| Some(SavedKey::unaddressed(k)))
            .ok_or(UnreadableKeyRecord);
    }
    let rest = text
        .strip_prefix(VERSION_1_PREFIX)
        .ok_or(UnreadableKeyRecord)?;
    let (address, key) = rest.split_once('\0').ok_or(UnreadableKeyRecord)?;
    if address.is_empty()
        || address.chars().any(char::is_control)
        || key.chars().any(char::is_control)
    {
        return Err(UnreadableKeyRecord);
    }
    let key = ApiKey::new(key).ok_or(UnreadableKeyRecord)?;
    Ok(Some(SavedKey::for_address(key, address)))
}

/// [`KEY_RECORD_VERSION`] 1 as the record's first four characters.
const VERSION_1_PREFIX: &str = "\u{1}\0\0\0";

/// Why a key record could not be made for an address (fixed words; a usable address, as
/// [`anthropic_key_address`] gives it, never reaches it).
const KEY_ADDRESS_UNUSABLE: &str = "the Anthropic address cannot be read";

/// Longest API key accepted, in bytes (Credential Manager allows 2560 for a generic blob; the
/// phone's Keystore keeps the same limit).
pub const MAX_KEY_BYTES: usize = 1024;

/// `key` trimmed, or why it cannot be stored: empty, longer than [`MAX_KEY_BYTES`], or with
/// spaces or control characters inside (a paste that took more than the key). The one rule of
/// both apps (T10.10a moved it here from the desktop). The reason never quotes the key.
///
/// # Errors
/// [`ApiKeyError::Invalid`].
pub fn checked_key(key: &str) -> Result<&str, ApiKeyError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(ApiKeyError::Invalid("it is empty"));
    }
    if key.len() > MAX_KEY_BYTES {
        return Err(ApiKeyError::Invalid("it is longer than an API key can be"));
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ApiKeyError::Invalid(
            "it holds spaces or line breaks; paste only the key",
        ));
    }
    Ok(key)
}

/// What the endpoint writer step gets from the stored settings (T10.10a: the one rule, used by
/// the desktop's `host` and the phone's writers).
pub enum EndpointSetup {
    /// The service configuration to build (Anthropic: with the key).
    Config(SummaryConfig),
    /// Anthropic without a usable key: no summary, with why. Never another provider.
    NoKey(ApiKeyError),
}

/// Whether the endpoint under `settings` needs the Anthropic key, judged with the store (the
/// key's binding to its address, T14.31) but without reading the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyNeed {
    /// OpenAI-compatible: sent no key.
    None,
    /// Anthropic, and the saved key (if any) was saved for another address: never read or sent.
    NotBound,
    /// Anthropic with a key saved for this address: read it.
    Bound,
}

/// The [`KeyNeed`] of `settings`.
///
/// # Errors
/// Store errors.
pub fn key_need(store: &Store, settings: &SummarySettings) -> Result<KeyNeed, RuntimeError> {
    Ok(match settings.provider {
        EndpointProvider::OpenAiCompatible => KeyNeed::None,
        EndpointProvider::Anthropic if api_key_bound(store, settings)? => KeyNeed::Bound,
        EndpointProvider::Anthropic => KeyNeed::NotBound,
    })
}

/// The endpoint's configuration under `settings` with `need` ([`key_need`]): the key read from
/// `keys` only for [`KeyNeed::Bound`], so a caller can read it with no store lock held.
#[must_use]
pub fn endpoint_with_key(
    settings: &SummarySettings,
    need: KeyNeed,
    keys: &dyn ApiKeyStore,
) -> EndpointSetup {
    match need {
        KeyNeed::None => EndpointSetup::Config(settings.endpoint_config(None)),
        // A key saved for another address is never read or sent: it asks to be saved again.
        KeyNeed::NotBound => EndpointSetup::NoKey(ApiKeyError::Missing),
        KeyNeed::Bound => match keys.anthropic_key() {
            Ok(Some(saved)) if saved_for(&saved, settings) => {
                EndpointSetup::Config(settings.endpoint_config(Some(saved.into_key())))
            }
            // A key saved for another address than `settings` names (T10.10c): the record says
            // so whatever the settings and their mirror did while it was read.
            Ok(Some(_) | None) => EndpointSetup::NoKey(ApiKeyError::Missing),
            Err(e) => EndpointSetup::NoKey(e),
        },
    }
}

/// Whether `saved` may be sent under `settings`, which [`key_need`] found bound (T10.10c): a
/// record that names an address only to that address. A record from before T10.10c names
/// none and goes by the binding [`key_need`] read, as before: every save of this version
/// writes a record that names its address, so the bytes of an old record were not written by
/// a save interleaved with this read. It is upgraded to an addressed record at the next save.
///
/// A known limit (the coordinator, 2026-11-30): an old record and the mirror can already
/// disagree on disk, left by an older version's key-then-bind order (the key written, the
/// address never bound, or bound to settings changed in between). Such a record is still read
/// as saved for the mirror's address, as that version did, until the key is saved again.
fn saved_for(saved: &SavedKey, settings: &SummarySettings) -> bool {
    match saved.address() {
        Some(address) => key_address(anthropic_address(settings)).is_some_and(|a| a == address),
        None => true,
    }
}

/// Whether the page may say a key is saved for the Anthropic address of `settings`: what a
/// summary would decide ([`key_need`] then [`endpoint_with_key`]'s record check), with `bound`
/// being [`api_key_bound`] read for the same `settings`. Reads the key store only when bound,
/// so call it with no store lock held (one Credential Manager or Keystore read). The key read
/// is dropped (and wiped) here; only the answer leaves.
///
/// # Errors
/// The key store failing, as a summary's read would.
pub fn key_saved(
    settings: &SummarySettings,
    bound: bool,
    keys: &dyn ApiKeyStore,
) -> Result<bool, ApiKeyError> {
    if !bound {
        return Ok(false);
    }
    Ok(keys
        .anthropic_key()?
        .is_some_and(|saved| saved_for(&saved, settings)))
}

/// The endpoint's configuration under `settings`: OpenAI-compatible with no key; Anthropic with
/// the key from `keys`, read only when it was saved for this address ([`api_key_bound`]),
/// else [`EndpointSetup::NoKey`]. [`key_need`] then [`endpoint_with_key`].
///
/// # Errors
/// Store errors.
pub fn endpoint_setup(
    store: &Store,
    settings: &SummarySettings,
    keys: &dyn ApiKeyStore,
) -> Result<EndpointSetup, RuntimeError> {
    Ok(endpoint_with_key(
        settings,
        key_need(store, settings)?,
        keys,
    ))
}

/// No key anywhere (hosts without a credential store, and tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoApiKeys;

impl ApiKeyStore for NoApiKeys {
    fn anthropic_key(&self) -> Result<Option<SavedKey>, ApiKeyError> {
        Ok(None)
    }
}

/// Why `url` (non-empty) cannot be an endpoint: the service's own rule for `provider`
/// ([`summary_allowlist`]) and no query or fragment. Never names the URL.
fn check_url(provider: EndpointProvider, url: &str) -> Result<(), String> {
    if url.len() > MAX_URL {
        return Err(format!("it is longer than {MAX_URL} characters"));
    }
    let parsed = earshot_net::validate_url(url).map_err(|e| e.to_string())?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("it must not contain a query (?) or a fragment (#)".into());
    }
    // The clients append their own path (`LlmConfig::request_url`): Anthropic
    // `<url>/v1/messages` onto the API root, OpenAI-compatible `<url>/chat/completions`
    // onto the server's API base (usually ending in `/v1`). An address that already holds
    // the appended part would double it.
    let path = parsed.path().trim_end_matches('/');
    match provider {
        EndpointProvider::Anthropic if !path.is_empty() => {
            return Err(format!(
                "use the address without a path, for example {ANTHROPIC_DEFAULT_URL}"
            ));
        }
        EndpointProvider::OpenAiCompatible if path.ends_with("/chat/completions") => {
            return Err(
                "use the address without /chat/completions, for example http://127.0.0.1:8080/v1"
                    .into(),
            );
        }
        _ => {}
    }
    // Model and key take no part in the address rule.
    let probe = SummarySettings {
        provider,
        url: url.to_owned(),
        model: "probe".to_owned(),
        ..SummarySettings::default()
    };
    summary_allowlist(&probe.endpoint_config(None))
        .map(|_| ())
        .map_err(|e| match e {
            RuntimeError::EndpointDenied(earshot_net::DenyReason::InsecureScheme) => {
                "plain http is only allowed to this computer or the local network; use https"
                    .to_owned()
            }
            RuntimeError::EndpointDenied(d) => d.to_string(),
            RuntimeError::Endpoint(u) | RuntimeError::Llm(earshot_llm::LlmError::Endpoint(u)) => {
                u.to_string()
            }
            other => other.to_string(),
        })?;
    // T14.31: the Anthropic key goes over plain http only to this computer (the rule the
    // client applies again before sending, `earshot_llm::anthropic`).
    if provider == EndpointProvider::Anthropic
        && parsed.scheme() == "http"
        && !earshot_net::is_loopback_url(&parsed)
    {
        return Err(KEY_OVER_PLAIN_HTTP.into());
    }
    Ok(())
}

/// Why an Anthropic address over plain http to another computer is refused (T14.31).
pub const KEY_OVER_PLAIN_HTTP: &str =
    "an API key is sent over plain http only to this computer; use https";

/// Whether `url`, parsed as the address check and the clients parse it, is plain `http` to this
/// machine only (`earshot_net::is_loopback_url`). A scheme written without its slashes
/// (`http:127.0.0.1/v1`) or with backslashes is still http to that host, so the rule never reads
/// the raw text. The phone refuses its own server at such an address (T10.9b); the shared rule
/// does not use this.
#[must_use]
pub fn plain_http_to_loopback(url: &str) -> bool {
    earshot_net::validate_url(url)
        .is_ok_and(|u| u.scheme() == "http" && earshot_net::is_loopback_url(&u))
}

/// The host and port of `url` as a key is bound to them (`api.anthropic.com:443`,
/// `[::1]:8080`), `None` when it is not a usable address.
#[must_use]
pub fn key_address(url: &str) -> Option<String> {
    let url = earshot_net::validate_url(url).ok()?;
    Some(format!(
        "{}:{}",
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default()?
    ))
}

/// The address an Anthropic key is used with under `settings`: the endpoint when the provider
/// is Anthropic and one is set, else [`ANTHROPIC_DEFAULT_URL`] (the address the page offers).
fn anthropic_address(settings: &SummarySettings) -> &str {
    if settings.provider == EndpointProvider::Anthropic && !settings.url.is_empty() {
        &settings.url
    } else {
        ANTHROPIC_DEFAULT_URL
    }
}

/// The address (`host:port`) a key saved under `settings` is saved for: the one its record
/// names ([`KeyRecord::new`]) and [`bind_address`] mirrors.
///
/// # Errors
/// [`RuntimeError::Internal`] when the address cannot be read (stored settings were checked,
/// so it can).
pub fn anthropic_key_address(settings: &SummarySettings) -> Result<String, RuntimeError> {
    key_address(anthropic_address(settings)).ok_or(RuntimeError::Internal(KEY_ADDRESS_UNUSABLE))
}

/// Mirrors the Anthropic address of `settings` as the saved key's ([`anthropic_key_address`]
/// then [`bind_address`]; tests and callers that saved the key under these settings).
///
/// # Errors
/// Store errors.
pub fn bind_api_key(store: &mut Store, settings: &SummarySettings) -> Result<(), RuntimeError> {
    bind_address(store, &anthropic_key_address(settings)?)
}

/// Mirrors in `settings/anthropic-key-address` the address the key just saved names in its
/// own record (module docs). Call it after the record is stored, with the address the record
/// was made with, so a failed write here never binds an older key to a new address. The mirror
/// is what the page reads ([`api_key_bound`]) and decides whether the key is read at all
/// ([`key_need`]); whether a key read is sent is decided by the record's own address
/// ([`endpoint_with_key`], T10.10c).
///
/// # Errors
/// Store errors.
pub fn bind_address(store: &mut Store, address: &str) -> Result<(), RuntimeError> {
    crate::local::set(
        store,
        &DeviceRecord::AnthropicKeyAddress.key(),
        address.as_bytes(),
    )?;
    Ok(())
}

/// Forgets the address of a removed API key.
///
/// # Errors
/// Store errors.
pub fn unbind_api_key(store: &mut Store) -> Result<(), RuntimeError> {
    crate::local::set(store, &DeviceRecord::AnthropicKeyAddress.key(), b"")?;
    Ok(())
}

/// Whether a saved API key may be used with the Anthropic address of `settings`: it was saved
/// for that host and port. A key with no recorded address (saved before T14.31) counts as saved
/// for [`ANTHROPIC_DEFAULT_URL`] only; any other address asks for it again.
///
/// # Errors
/// Store errors.
pub fn api_key_bound(store: &Store, settings: &SummarySettings) -> Result<bool, RuntimeError> {
    let Some(here) = key_address(anthropic_address(settings)) else {
        return Ok(false);
    };
    let stored = match read_setting(store, ANTHROPIC_KEY_ADDRESS_KEY, Ok::<_, String>)? {
        Setting::Known(s) if !s.is_empty() => Some(s),
        Setting::Known(_) | Setting::Absent | Setting::Unknown(_) => None,
    };
    Ok(match stored {
        Some(bound) => bound == here,
        None => key_address(ANTHROPIC_DEFAULT_URL).is_some_and(|d| d == here),
    })
}

/// The settings `settings` would be stored as: URL and model trimmed, everything checked
/// (module docs). An endpoint that is filled in is checked whatever the writer, so nothing
/// unusable is ever stored; "your own endpoint" needs both fields.
///
/// # Errors
/// [`SummarySettingsError`] (never [`SummarySettingsError::Store`]).
pub fn validate(settings: &SummarySettings) -> Result<SummarySettings, SummarySettingsError> {
    let url = settings.url.trim().to_owned();
    let model = settings.model.trim().to_owned();
    if model.chars().count() > MAX_MODEL_NAME || model.chars().any(char::is_control) {
        return Err(SummarySettingsError::BadModel);
    }
    let claude_model = settings.claude_model.trim().to_owned();
    earshot_llm::claude_code::check_model(&claude_model)
        .map_err(SummarySettingsError::BadClaudeModel)?;
    let codex_model = settings.codex_model.trim().to_owned();
    earshot_llm::codex::check_model(&codex_model).map_err(SummarySettingsError::BadCodexModel)?;
    if !url.is_empty() {
        check_url(settings.provider, &url).map_err(SummarySettingsError::BadUrl)?;
    }
    if settings.writer == SummaryWriter::OwnEndpoint {
        if url.is_empty() {
            return Err(SummarySettingsError::MissingUrl);
        }
        if model.is_empty() {
            return Err(SummarySettingsError::MissingModel);
        }
    }
    Ok(SummarySettings {
        url,
        model,
        claude_model,
        codex_model,
        ..settings.clone()
    })
}

/// The stored settings (absent values are the defaults) and every stored value this build
/// does not know or refuses (the default is used; a refused URL is reported by its reason,
/// never by its text).
///
/// # Errors
/// Store errors.
pub fn summary_settings(
    store: &Store,
) -> Result<(SummarySettings, Vec<UnknownSetting>), RuntimeError> {
    let mut unknown = Vec::new();
    let mut out = SummarySettings::default();
    let writer = read_setting(store, SUMMARY_WRITER_KEY, |t| {
        SummaryWriter::parse(&t).ok_or(t)
    })?
    .known(&mut unknown);
    if let Some(p) = read_setting(store, SUMMARY_PROVIDER_KEY, |t| {
        EndpointProvider::parse(&t).ok_or(t)
    })?
    .known(&mut unknown)
    {
        out.provider = p;
    }
    if let Some(m) = read_setting(store, SUMMARY_ENDPOINT_MODEL_KEY, |t| {
        if t.chars().count() <= MAX_MODEL_NAME && !t.chars().any(char::is_control) {
            Ok(t)
        } else {
            Err("a model name this version refuses".into())
        }
    })?
    .known(&mut unknown)
    {
        out.model = m;
    }
    if let Some(m) = read_setting(store, SUMMARY_CLAUDE_CODE_MODEL_KEY, |t| {
        match earshot_llm::claude_code::check_model(&t) {
            Ok(()) => Ok(t),
            Err(why) => Err(format!(
                "a Claude Code model name this version refuses: {why}"
            )),
        }
    })?
    .known(&mut unknown)
    {
        out.claude_model = m;
    }
    // An empty effort is the CLI's default, as nothing stored is.
    if let Some(e) = read_setting(store, SUMMARY_CLAUDE_CODE_EFFORT_KEY, |t| {
        if t.is_empty() {
            Ok(None)
        } else {
            Effort::parse(&t).map(Some).ok_or(t)
        }
    })?
    .known(&mut unknown)
    .flatten()
    {
        out.claude_effort = Some(e);
    }
    if let Some(m) =
        read_setting(
            store,
            SUMMARY_CODEX_MODEL_KEY,
            |t| match earshot_llm::codex::check_model(&t) {
                Ok(()) => Ok(t),
                Err(why) => Err(format!("a Codex model name this version refuses: {why}")),
            },
        )?
        .known(&mut unknown)
    {
        out.codex_model = m;
    }
    let provider = out.provider;
    if let Some(u) = read_setting(store, SUMMARY_ENDPOINT_KEY, |t| {
        if t.is_empty() {
            return Ok(None);
        }
        match check_url(provider, &t) {
            Ok(()) => Ok(Some(t)),
            Err(why) => Err(format!("an address this version refuses: {why}")),
        }
    })?
    .known(&mut unknown)
    .flatten()
    {
        out.url = u;
    }
    out.writer = match writer {
        Some(SummaryWriter::OwnEndpoint) if !out.has_endpoint() => {
            unknown.push(UnknownSetting {
                key: SUMMARY_WRITER_KEY,
                stored: "your own endpoint, without a usable address and model".into(),
            });
            SummaryWriter::default()
        }
        Some(w) => w,
        None => SummaryWriter::default(),
    };
    match live_summaries_setting(store)? {
        StoredSwitch::Set(on) => out.live = on,
        StoredSwitch::Absent => {}
        StoredSwitch::Unknown(t) => unknown.push(UnknownSetting {
            key: LIVE_SUMMARIES_KEY,
            stored: t,
        }),
    }
    Ok((out, unknown))
}

/// The stored values of every Summaries setting but the writer (which is the order's mirror,
/// [`crate::summary_order`]) and the provider (which only the online service picked writes,
/// T14.72), as [`set_summary_settings`] writes them.
pub(crate) fn stored_values(s: &SummarySettings) -> Vec<(DeviceRecord, String)> {
    vec![
        (DeviceRecord::SummaryEndpoint, s.url.clone()),
        (DeviceRecord::SummaryEndpointModel, s.model.clone()),
        (DeviceRecord::SummaryClaudeCodeModel, s.claude_model.clone()),
        (DeviceRecord::SummaryCodexModel, s.codex_model.clone()),
        (
            DeviceRecord::SummaryClaudeCodeEffort,
            s.claude_effort.map_or("", Effort::as_str).to_owned(),
        ),
        (
            DeviceRecord::LiveSummaries,
            if s.live { "on" } else { "off" }.to_owned(),
        ),
    ]
}

/// Checks and stores every setting (replacing earlier ones) in one transaction; returns
/// what was stored. Since T14.72 (docs/summary-order.md 12.7a) it never changes the order: the
/// order as read is stored again with the settings
/// (`crate::summary_order::set_settings_with_order`), the settings are checked with the order's
/// mirror as the writer (so a stale writer in `settings` never refuses an unrelated save), and
/// the writer returned is that mirror. The provider is never written here: settings whose
/// provider differs from the stored one are refused.
///
/// # Errors
/// [`SummarySettingsError`]: nothing is stored on a refusal.
pub fn set_summary_settings(
    store: &mut Store,
    settings: &SummarySettings,
) -> Result<SummarySettings, SummarySettingsError> {
    use crate::summary_order::{SummaryOrderError, set_settings_with_order};
    set_settings_with_order(store, settings).map_err(|e| match e {
        SummaryOrderError::Settings(e) => e,
        SummaryOrderError::Store(e) => SummarySettingsError::Store(e),
        SummaryOrderError::StaleProvider => SummarySettingsError::StaleProvider,
        SummaryOrderError::NotThePick | SummaryOrderError::TwoOnline => {
            SummarySettingsError::NotTheService
        }
        SummaryOrderError::TooManySteps
        | SummaryOrderError::Twice
        | SummaryOrderError::ThisDevice => SummarySettingsError::Store(RuntimeError::Internal(
            "the order of summary writers could not be kept",
        )),
    })
}
