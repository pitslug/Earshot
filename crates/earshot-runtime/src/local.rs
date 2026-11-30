//! The device-local records (`local_state`) the runtime writes: the one registry of their
//! keys (T6.26).
//!
//! Every runtime write of a device-local value goes through [`set`] with a [`LocalKey`],
//! and a `LocalKey` is built only here: [`MeetingRecord::key`] for a record that belongs to
//! one meeting, [`DeviceRecord::key`] for one that belongs to the device. Deleting a meeting
//! erases every key that any [`MeetingRecord`] names for it ([`meeting_of`]), so a new kind
//! of meeting record is swept by construction once it is listed here, and
//! `local_state_is_written_only_through_the_registry` fails for a writer that bypasses it.
//!
//! Settings are read through [`read_setting`] (or [`setting_of`] for bytes already read): a
//! value this build does not know is reported as an [`UnknownSetting`] and the caller's default
//! is used (T12.52).

use earshot_core::identity::EntityId;
use earshot_store::{Store, StoreError};

use crate::RuntimeError;

/// A stored value this build does not know; the default is used instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSetting {
    /// Its `local_state` key.
    pub key: &'static str,
    /// What is stored.
    pub stored: String,
}

impl std::fmt::Display for UnknownSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the stored setting {} ({:?}) is not known to this version; the default is used",
            self.key, self.stored
        )
    }
}

/// Declares [`MeetingRecord`] with its key prefix and the position of the meeting id among
/// the key's `/`-separated components after the prefix; `ALL` lists every variant.
macro_rules! meeting_records {
    ($( $(#[$doc:meta])* $name:ident => $prefix:literal, meeting at $pos:literal; )*) => {
        /// A kind of device-local record keyed by a meeting.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum MeetingRecord {
            $( $(#[$doc])* $name, )*
        }

        impl MeetingRecord {
            /// Every kind (generated with the enum, so it cannot miss one).
            pub(crate) const ALL: &[MeetingRecord] = &[$(MeetingRecord::$name),*];

            /// The key prefix, ending in `/`.
            pub(crate) const fn prefix(self) -> &'static str {
                match self {
                    $(MeetingRecord::$name => $prefix,)*
                }
            }

            /// Index of the meeting id among the components after the prefix.
            const fn meeting_at(self) -> usize {
                match self {
                    $(MeetingRecord::$name => $pos,)*
                }
            }
        }
    };
}

meeting_records! {
    /// `live-stretches/<meeting>/<track>`: a live session's raw speech-stretch pieces.
    LiveStretches => "live-stretches/", meeting at 0;
    /// `live-speakers/<meeting>/<track>`: live speaker windows (embeddings, biometric).
    LiveSpeakers => "live-speakers/", meeting at 0;
    /// `echo-locks/<meeting>`: the canceller's lock stretches.
    EchoLocks => "echo-locks/", meeting at 0;
    /// `echo-report/<pass>/<meeting>`: what echo cleaning removed in a pass.
    EchoReport => "echo-report/", meeting at 1;
    /// `pass-backend/<pass>/<meeting>/<track>`: which backend ran a transcript pass.
    PassBackend => "pass-backend/", meeting at 1;
    /// `export-fingerprint/<device>/<meeting>`: the last exported note's fingerprint.
    ExportFingerprint => "export-fingerprint/", meeting at 1;
    /// `speaker-identities/<meeting>`: the final pass's speaker centroids with the names it
    /// gave (biometric, T6.25; format in `earshot_store::identities`).
    SpeakerIdentities => "speaker-identities/", meeting at 0;
    /// `live-summaries/<meeting>`: partial summaries made during the meeting (content,
    /// T8.3j; [`crate::live_summaries`]).
    LiveSummaries => "live-summaries/", meeting at 0;
    /// `summary-handovers/<meeting>`: when and how many characters a summary handed to Claude
    /// Code (T7.4ga) or Codex (T7.4gc) (PLAN.md 3.9; no text; [`crate::claude_code`]).
    SummaryHandovers => "summary-handovers/", meeting at 0;
    /// `audio-retention/<meeting>`: when the meeting's audio retention time started (T7.4k;
    /// format in `earshot_store::encode_retention_clock`, [`crate::retention`]).
    AudioRetention => "audio-retention/", meeting at 0;
    /// `summary-kept-local/<meeting>`: the meeting's summary stays on this computer (T12.13;
    /// presence is the answer, [`crate::keep_local`]). Never written since T11.1a, which made
    /// it the synced field `Meeting::summary_kept_local`: read only for meetings from before
    /// store migration 5, and removable once no store predates it.
    KeptLocal => "summary-kept-local/", meeting at 0;
    /// `word-choices/<meeting>`: the user's choices on suggested words (content, T12.15ec;
    /// [`crate::word_choices`]).
    WordChoices => "word-choices/", meeting at 0;
    /// `recovered-recording/<meeting>`: how much of an interrupted recording start-up recovery
    /// saved, until the app has said so once (T9.18; no content, [`crate::recover`]).
    RecoveredRecording => "recovered-recording/", meeting at 0;
    /// `summary-edits/<meeting>`: which of the meeting's summary rows hold text the user
    /// edited (T12.43; row ids only, [`crate::summary_edits`]).
    SummaryEdits => "summary-edits/", meeting at 0;
    /// `voiceprint-me/<meeting>`: the in-room "Me" row the final pass named by the user's
    /// voiceprint (T12.44; no biometric data, [`crate::identities::voiceprint_me_key`]).
    VoiceprintMe => "voiceprint-me/", meeting at 0;
    /// `summary-run/<meeting>`: the meeting's last run of the order of summary writers (T12.63a;
    /// fixed words, step and request ids only, [`crate::summary_order::run`]).
    SummaryRun => "summary-run/", meeting at 0;
    /// `unknown-lines/<meeting>`: the final transcript lines diarisation left without a
    /// speaker (T12.65; row ids only, [`crate::unknown_lines`]).
    UnknownLines => "unknown-lines/", meeting at 0;
    /// `summary-seen/<meeting>`: the summary row this device last showed in the meeting's detail
    /// (T12.76; a row id only, [`crate::summary_seen`]).
    SummarySeen => "summary-seen/", meeting at 0;
    /// `summary-names/<meeting>`: per summary row, the speakers' earlier names it used (T12.82;
    /// content: names, erased with the meeting, [`crate::summary_names`]).
    SummaryNames => "summary-names/", meeting at 0;
    /// `summary-ask-pending/<meeting>`: the meeting's cleanup will ask a computer for its summary
    /// and has not yet (T10.9a; a version only, [`crate::offload::ask_pending`]).
    SummaryAskPending => "summary-ask-pending/", meeting at 0;
}

impl MeetingRecord {
    /// The key of this record for `meeting`: the prefix, then `before`, the meeting id and
    /// `after`, separated by `/`.
    ///
    /// # Panics
    /// If `before` does not have the record's number of leading components, or a component
    /// is empty or contains `/` (a bug in the caller).
    pub(crate) fn key(self, before: &[&str], meeting: EntityId, after: &[&str]) -> LocalKey {
        assert_eq!(before.len(), self.meeting_at(), "{self:?} key layout");
        assert!(
            before
                .iter()
                .chain(after)
                .all(|c| !c.is_empty() && !c.contains('/')),
            "{self:?} key component"
        );
        let mut key = self.prefix().to_owned();
        for c in before {
            key.push_str(c);
            key.push('/');
        }
        key.push_str(&meeting.to_string());
        for c in after {
            key.push('/');
            key.push_str(c);
        }
        debug_assert_eq!(self.meeting_of(&key), Some(meeting));
        LocalKey(key)
    }

    /// The meeting `key` names if it is a key of this record.
    pub(crate) fn meeting_of(self, key: &str) -> Option<EntityId> {
        key.strip_prefix(self.prefix())?
            .split('/')
            .nth(self.meeting_at())?
            .parse()
            .ok()
    }
}

/// The meeting a device-local key belongs to, if it is a key of any [`MeetingRecord`].
#[must_use]
pub(crate) fn meeting_of(key: &str) -> Option<EntityId> {
    MeetingRecord::ALL.iter().find_map(|r| r.meeting_of(key))
}

/// A device-local record that belongs to the device, not to a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceRecord {
    #[cfg(feature = "engines")]
    /// `model-check`: the first-run model check's answer.
    ModelCheck,
    /// `settings/speaker-timing`: when live speaker work runs (T6.13d4).
    SpeakerTiming,
    /// `settings/live-summaries`: whether chunks are summarised during the meeting (T8.3j).
    LiveSummaries,
    /// `settings/transcription-model`: the chosen transcription model (T7.4e).
    #[cfg(feature = "engines")]
    TranscriptionModel,
    /// `settings/transcription-part`: where transcription runs (T7.4e).
    #[cfg(feature = "engines")]
    TranscriptionPart,
    /// `settings/summary-model`: the chosen local summary model (T7.4e).
    #[cfg(feature = "engines")]
    SummaryModel,
    /// `settings/summary-part`: where summaries run (T7.4e).
    #[cfg(feature = "engines")]
    SummaryPart,
    /// `settings/meeting-languages`: the meeting languages (T7.4e).
    #[cfg(feature = "engines")]
    MeetingLanguages,
    /// `settings/summary-writer`: who writes the summary (T7.4g).
    SummaryWriter,
    /// `settings/summary-provider`: the summary endpoint's provider (T7.4g).
    SummaryProvider,
    /// `settings/summary-endpoint`: the summary endpoint URL (T7.4g).
    SummaryEndpoint,
    /// `settings/summary-endpoint-model`: the summary endpoint's model name (T7.4g).
    SummaryEndpointModel,
    /// `settings/summary-claude-code-model`: the model Claude Code is asked for (T7.4ga).
    SummaryClaudeCodeModel,
    /// `settings/summary-codex-model`: the model Codex is asked for (T7.4gc).
    SummaryCodexModel,
    /// `settings/summary-claude-code-effort`: the effort Claude Code is asked for (T12.18).
    SummaryClaudeCodeEffort,
    /// `settings/anthropic-key-address`: the host and port the saved Anthropic API key was
    /// saved for (T14.31; never the key).
    AnthropicKeyAddress,
    /// `settings/audio-retention`: how long recordings are kept (T7.4k).
    AudioRetention,
    /// `settings/obsidian-vault`: the Obsidian vault folder (T7.4h).
    ObsidianVault,
    /// `settings/obsidian-folder`: the subfolder inside the vault (T7.4h).
    ObsidianFolder,
    /// `settings/phone-vault`: the phone's vault folder, a tree URI and its name (T10.5bc;
    /// [`crate::phone_vault`]).
    PhoneVault,
    /// `settings/microphone`: the chosen microphone's endpoint id or `default` (T7.4i).
    Microphone,
    /// `settings/microphone-name`: the chosen microphone's name (T7.4i).
    MicrophoneName,
    /// `settings/output`: the chosen output's endpoint id or `default` (T7.4i).
    Output,
    /// `settings/output-name`: the chosen output's name (T7.4i).
    OutputName,
    /// `settings/capture-mode`: the capture mode a new meeting starts with (T7.4i).
    CaptureMode,
    /// `settings/mic-signal`: whether a meeting records the mic with Windows' own processing
    /// (`default`) or without it (`raw`, T12.36).
    MicSignal,
    /// `audio-check`: the audio check's results per microphone + output pair (T7.4j).
    AudioCheck,
    /// `benchmark`: the latest benchmark result (T7.4c; timings, settings and backends, no
    /// content; [`crate::benchmark`]).
    #[cfg(feature = "engines")]
    Benchmark,
    /// `settings/summary-style`: the user's summary style (T7.4b).
    SummaryStyle,
    /// `first-run`: whether the first-run wizard is done, and its "never" answers (T9.1d;
    /// [`crate::first_run`]).
    FirstRun,
    /// `settings/call-start-offer`: whether Earshot offers to start recording when a call starts
    /// (T12.86).
    CallStartOffer,
    /// `settings/call-end-stop`: whether a call's recording stops by itself when the question
    /// "the call seems to have ended" stays unanswered (T14.52; [`crate::call_end`]).
    CallEndStop,
    /// `settings/cuda-summaries`: whether summaries run on CUDA (T8.4af).
    #[cfg(feature = "engines")]
    CudaSummaries,
    /// `settings/cuda-transcription`: whether transcription runs on CUDA (T8.4af).
    #[cfg(feature = "engines")]
    CudaTranscription,
    /// `settings/provisional-words`: whether a meeting shows provisional words (T9.1mb).
    #[cfg(feature = "engines")]
    Previews,
    /// `settings/update-check`: whether Earshot checks for updates by itself: when it starts
    /// (T9.1b) and on its schedule (T12.22).
    #[cfg(feature = "engines")]
    UpdateCheck,
    /// `settings/update-schedule`: how often automatic update checks run (T12.22).
    #[cfg(feature = "engines")]
    UpdateSchedule,
    /// `update-last-check`: when the last update check finished (T12.22).
    #[cfg(feature = "engines")]
    UpdateLastCheck,
    /// `update-notified`: the last version an update notification was shown for (T12.22).
    #[cfg(feature = "engines")]
    UpdateNotified,
    /// `settings/vocabulary`: the user's own words for summaries (T12.15a).
    Vocabulary,
    /// `settings/summary-template`: the summary template (T12.17).
    SummaryTemplate,
    /// `npu-compiled`: the latest NPU load of each kind that did not use the compiled model, path
    /// free (T12.12e; [`crate::npu_compiled::RefusalRecord`]).
    #[cfg(feature = "engines")]
    NpuCompiled,
    /// `npu-note-shown`: the "no NPU version, runs on the processor" note last shown at a
    /// meeting or job start (T12.45; [`crate::host::npu_note_once`]).
    #[cfg(feature = "engines")]
    NpuNoteShown,
    /// `settings/sync-server`: the sync server's address (T11.3).
    SyncServer,
    /// `settings/sync`: whether sync runs (T11.3).
    SyncOn,
    /// `settings/sync-voiceprints`: whether voiceprints sync (T11.3).
    SyncVoiceprints,
    /// `settings/sync-dictionary`: whether Dictionary words sync (T11.3e).
    SyncDictionary,
    /// `sync-cursor`: the relay sequence number pulled up to (T11.3).
    SyncCursor,
    /// `sync-status`: the last sync tick's outcome; times, a problem word, counts (T11.3).
    SyncStatus,
    /// `settings/device-name`: this device's name as its other devices show it (T11.3c).
    DeviceName,
    /// `settings/sync-offer-summaries`: whether this device writes summaries for the others
    /// (T11.3c).
    OfferSummaries,
    /// `settings/summary-offload-device`: the device asked to write this one's summaries
    /// (T11.3da; [`crate::offload`]).
    SummaryOffloadDevice,
    /// `offload-times`: this device's clock readings for open summary offload requests (T11.3da;
    /// [`crate::offload`]).
    OffloadTimes,
    /// `settings/summary-order`: the order of summary writers (T12.63a;
    /// [`crate::summary_order`]).
    SummaryOrder,
    /// `settings/online-service`: the one online service picked (T14.72;
    /// [`crate::summary_order::online_service`]).
    OnlineService,
    /// `summary-seen-start`: every meeting's summary from before T12.76 was marked seen
    /// ([`crate::summary_seen::mark_existing_once`]).
    SummarySeenStart,
    /// `ignore-copied`: this device's legacy ignores (device-local `speaker-identities`
    /// entries) were copied onto the synced speaker rows (T12.93; [`crate::ignore_copy`]).
    IgnoreCopied,
    /// `replaced-text-swept`: the one-off sweep of replaced transcript text ran to the end
    /// (T14.47; [`crate::replaced_text`]).
    ReplacedTextSwept,
    /// `removal-repair`: the one-off removal repair ran (T14.49e, docs/sync-spec.md 7A.2;
    /// [`crate::sync::removal_repair`]).
    RemovalRepair,
    /// `damaged-items`: what the last damage scan found and what was showing when the banner
    /// was last dismissed (T14.65, docs/sync-spec.md 17.2; [`crate::damaged`]).
    DamagedItems,
    /// `damage-repair`: a Repair from sync in progress (T14.65, docs/sync-spec.md 17.4;
    /// [`crate::sync::repair`]).
    DamageRepair,
    /// `identity-sweep`: the one-off sweep of speaker identity entries whose rows are gone ran
    /// (T14.49c, docs/sync-spec.md 7A.2 P5). Written only by earshot-store inside `Store::open`
    /// (`earshot_store::identities::SWEEP_KEY`, pinned to this key by a test). The runtime
    /// never reads or writes it, so the variant exists only where the registry's tests run.
    #[cfg(test)]
    IdentitySweep,
}

impl DeviceRecord {
    /// Every kind.
    #[cfg(test)]
    pub(crate) const ALL: &[DeviceRecord] = &[
        DeviceRecord::ModelCheck,
        DeviceRecord::SpeakerTiming,
        DeviceRecord::LiveSummaries,
        DeviceRecord::TranscriptionModel,
        DeviceRecord::TranscriptionPart,
        DeviceRecord::SummaryModel,
        DeviceRecord::SummaryPart,
        DeviceRecord::MeetingLanguages,
        DeviceRecord::SummaryWriter,
        DeviceRecord::SummaryProvider,
        DeviceRecord::SummaryEndpoint,
        DeviceRecord::SummaryEndpointModel,
        DeviceRecord::SummaryClaudeCodeModel,
        DeviceRecord::SummaryCodexModel,
        DeviceRecord::SummaryClaudeCodeEffort,
        DeviceRecord::AnthropicKeyAddress,
        DeviceRecord::AudioRetention,
        DeviceRecord::ObsidianVault,
        DeviceRecord::ObsidianFolder,
        DeviceRecord::PhoneVault,
        DeviceRecord::Microphone,
        DeviceRecord::MicrophoneName,
        DeviceRecord::Output,
        DeviceRecord::OutputName,
        DeviceRecord::CaptureMode,
        DeviceRecord::MicSignal,
        DeviceRecord::AudioCheck,
        DeviceRecord::Benchmark,
        DeviceRecord::SummaryStyle,
        DeviceRecord::SummaryTemplate,
        DeviceRecord::FirstRun,
        DeviceRecord::CallStartOffer,
        DeviceRecord::CallEndStop,
        DeviceRecord::CudaSummaries,
        DeviceRecord::CudaTranscription,
        DeviceRecord::Previews,
        DeviceRecord::UpdateCheck,
        DeviceRecord::UpdateSchedule,
        DeviceRecord::UpdateLastCheck,
        DeviceRecord::UpdateNotified,
        DeviceRecord::Vocabulary,
        DeviceRecord::NpuCompiled,
        DeviceRecord::NpuNoteShown,
        DeviceRecord::SyncServer,
        DeviceRecord::SyncOn,
        DeviceRecord::SyncVoiceprints,
        DeviceRecord::SyncDictionary,
        DeviceRecord::SyncCursor,
        DeviceRecord::SyncStatus,
        DeviceRecord::DeviceName,
        DeviceRecord::OfferSummaries,
        DeviceRecord::SummaryOffloadDevice,
        DeviceRecord::OffloadTimes,
        DeviceRecord::SummaryOrder,
        DeviceRecord::OnlineService,
        DeviceRecord::SummarySeenStart,
        DeviceRecord::IgnoreCopied,
        DeviceRecord::ReplacedTextSwept,
        DeviceRecord::RemovalRepair,
        DeviceRecord::DamagedItems,
        DeviceRecord::DamageRepair,
        DeviceRecord::IdentitySweep,
    ];

    /// Its key.
    pub(crate) fn key(self) -> LocalKey {
        LocalKey(
            match self {
                #[cfg(feature = "engines")]
                DeviceRecord::ModelCheck => "model-check",
                DeviceRecord::SpeakerTiming => crate::speaker_timing::SPEAKER_TIMING_KEY,
                DeviceRecord::LiveSummaries => crate::live_summaries::LIVE_SUMMARIES_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::TranscriptionModel => crate::model_settings::TRANSCRIPTION_MODEL_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::TranscriptionPart => crate::model_settings::TRANSCRIPTION_PART_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::SummaryModel => crate::model_settings::SUMMARY_MODEL_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::SummaryPart => crate::model_settings::SUMMARY_PART_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::MeetingLanguages => crate::model_settings::MEETING_LANGUAGES_KEY,
                DeviceRecord::SummaryWriter => crate::summary_settings::SUMMARY_WRITER_KEY,
                DeviceRecord::SummaryProvider => crate::summary_settings::SUMMARY_PROVIDER_KEY,
                DeviceRecord::SummaryEndpoint => crate::summary_settings::SUMMARY_ENDPOINT_KEY,
                DeviceRecord::SummaryEndpointModel => {
                    crate::summary_settings::SUMMARY_ENDPOINT_MODEL_KEY
                }
                DeviceRecord::SummaryClaudeCodeModel => {
                    crate::summary_settings::SUMMARY_CLAUDE_CODE_MODEL_KEY
                }
                DeviceRecord::SummaryCodexModel => crate::summary_settings::SUMMARY_CODEX_MODEL_KEY,
                DeviceRecord::SummaryClaudeCodeEffort => {
                    crate::summary_settings::SUMMARY_CLAUDE_CODE_EFFORT_KEY
                }
                DeviceRecord::AnthropicKeyAddress => {
                    crate::summary_settings::ANTHROPIC_KEY_ADDRESS_KEY
                }
                DeviceRecord::AudioRetention => crate::retention::AUDIO_RETENTION_KEY,
                DeviceRecord::ObsidianVault => crate::export_settings::VAULT_KEY,
                DeviceRecord::ObsidianFolder => crate::export_settings::FOLDER_KEY,
                DeviceRecord::PhoneVault => crate::phone_vault::PHONE_VAULT_KEY,
                DeviceRecord::Microphone => crate::audio_settings::MICROPHONE_KEY,
                DeviceRecord::MicrophoneName => crate::audio_settings::MICROPHONE_NAME_KEY,
                DeviceRecord::Output => crate::audio_settings::OUTPUT_KEY,
                DeviceRecord::OutputName => crate::audio_settings::OUTPUT_NAME_KEY,
                DeviceRecord::CaptureMode => crate::audio_settings::CAPTURE_MODE_KEY,
                DeviceRecord::MicSignal => crate::audio_settings::MIC_SIGNAL_KEY,
                DeviceRecord::AudioCheck => crate::audio_check::AUDIO_CHECK_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::Benchmark => crate::benchmark::BENCHMARK_KEY,
                DeviceRecord::SummaryStyle => crate::summary_style::SUMMARY_STYLE_KEY,
                DeviceRecord::SummaryTemplate => crate::summary_style::SUMMARY_TEMPLATE_KEY,
                DeviceRecord::FirstRun => crate::first_run::FIRST_RUN_KEY,
                DeviceRecord::CallStartOffer => crate::call_start::OFFER_KEY,
                DeviceRecord::CallEndStop => crate::call_end::STOP_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::CudaSummaries => crate::cuda_switch::CUDA_SUMMARIES_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::CudaTranscription => crate::cuda_switch::CUDA_TRANSCRIPTION_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::Previews => crate::preview_settings::PREVIEWS_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::UpdateCheck => crate::update::AUTO_CHECK_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::UpdateSchedule => crate::update::SCHEDULE_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::UpdateLastCheck => crate::update::LAST_CHECK_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::UpdateNotified => crate::update::NOTIFIED_KEY,
                DeviceRecord::Vocabulary => crate::vocabulary::VOCABULARY_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::NpuCompiled => crate::npu_compiled::REFUSALS_KEY,
                #[cfg(feature = "engines")]
                DeviceRecord::NpuNoteShown => crate::host::NPU_NOTE_SHOWN_KEY,
                DeviceRecord::SyncServer => crate::sync::SYNC_SERVER_KEY,
                DeviceRecord::SyncOn => crate::sync::SYNC_ON_KEY,
                DeviceRecord::SyncVoiceprints => crate::sync::SYNC_VOICEPRINTS_KEY,
                DeviceRecord::SyncDictionary => crate::sync::SYNC_DICTIONARY_KEY,
                DeviceRecord::SyncCursor => crate::sync::SYNC_CURSOR_KEY,
                DeviceRecord::SyncStatus => crate::sync::SYNC_STATUS_KEY,
                DeviceRecord::DeviceName => crate::sync::DEVICE_NAME_KEY,
                DeviceRecord::OfferSummaries => crate::sync::OFFER_SUMMARIES_KEY,
                DeviceRecord::SummaryOffloadDevice => crate::offload::OFFLOAD_DEVICE_KEY,
                DeviceRecord::OffloadTimes => crate::offload::OFFLOAD_TIMES_KEY,
                DeviceRecord::SummaryOrder => crate::summary_order::SUMMARY_ORDER_KEY,
                DeviceRecord::OnlineService => crate::summary_order::ONLINE_SERVICE_KEY,
                DeviceRecord::SummarySeenStart => crate::summary_seen::SEEN_START_KEY,
                DeviceRecord::IgnoreCopied => crate::ignore_copy::COPIED_KEY,
                DeviceRecord::ReplacedTextSwept => crate::replaced_text::SWEPT_KEY,
                DeviceRecord::RemovalRepair => crate::sync::REMOVAL_REPAIR_KEY,
                DeviceRecord::DamagedItems => crate::damaged::DAMAGED_ITEMS_KEY,
                DeviceRecord::DamageRepair => crate::sync::DAMAGE_REPAIR_KEY,
                #[cfg(test)]
                DeviceRecord::IdentitySweep => "identity-sweep",
            }
            .to_owned(),
        )
    }
}

/// A device-local key built by the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalKey(String);

impl LocalKey {
    /// The key text.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Writes a device-local value under a registry key (the runtime's only writer).
///
/// # Errors
/// Store errors.
pub(crate) fn set(store: &mut Store, key: &LocalKey, value: &[u8]) -> Result<(), StoreError> {
    store.set_local_value(key.as_str(), value)
}

/// [`set`] inside a store transaction (the final pass writes its records with its rows).
///
/// # Errors
/// Store errors.
pub(crate) fn set_tx(
    tx: &mut earshot_store::StoreTx<'_>,
    key: &LocalKey,
    value: &[u8],
) -> Result<(), StoreError> {
    tx.set_local_value(key.as_str(), value)
}

/// [`set_tx`] inside a guarded transaction (T14.57, docs/sync-spec.md 16.3).
///
/// # Errors
/// As `set_tx`.
pub(crate) fn set_guarded(
    g: &mut earshot_store::GuardedTx<'_, '_>,
    key: &LocalKey,
    value: &[u8],
) -> Result<(), StoreError> {
    g.set_local_value(key.as_str(), value)
}

/// A device-local setting as read ([`read_setting`], [`setting_of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setting<T> {
    /// Nothing stored: the caller's default.
    Absent,
    /// A stored value this build reads.
    Known(T),
    /// A stored value this build does not know or refuses: reported, and the caller's default
    /// is used.
    Unknown(UnknownSetting),
}

impl<T> Setting<T> {
    /// The value read, if any; an unknown one is added to `unknown`.
    pub(crate) fn known(self, unknown: &mut Vec<UnknownSetting>) -> Option<T> {
        match self {
            Self::Absent => None,
            Self::Known(v) => Some(v),
            Self::Unknown(u) => {
                unknown.push(u);
                None
            }
        }
    }

    /// The value read, else `default()`, and what was not known.
    pub(crate) fn or_default_with(
        self,
        default: impl FnOnce() -> T,
    ) -> (T, Option<UnknownSetting>) {
        match self {
            Self::Absent => (default(), None),
            Self::Known(v) => (v, None),
            Self::Unknown(u) => (default(), Some(u)),
        }
    }
}

/// The setting `key` from its stored bytes (`None`: nothing stored): `parse` reads them, and
/// what it refuses is reported with the text it returns (the stored text, or a reason when the
/// text must not be shown).
pub(crate) fn setting_of<T>(
    key: &'static str,
    bytes: Option<&[u8]>,
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Setting<T> {
    match bytes.map(parse) {
        None => Setting::Absent,
        Some(Ok(v)) => Setting::Known(v),
        Some(Err(stored)) => Setting::Unknown(UnknownSetting { key, stored }),
    }
}

/// Reads the device-local setting `key` as text (bytes that are not UTF-8 read with
/// replacement characters) and parses it with `parse`, as [`setting_of`] does.
///
/// # Errors
/// Store errors.
pub(crate) fn read_setting<T>(
    store: &Store,
    key: &'static str,
    parse: impl FnOnce(String) -> Result<T, String>,
) -> Result<Setting<T>, RuntimeError> {
    Ok(setting_of(key, store.local_value(key)?.as_deref(), |b| {
        parse(String::from_utf8_lossy(b).into_owned())
    }))
}

/// A device-local JSON record with no version header (the pass backend, the model check, the
/// echo state) as read: a value this build cannot parse is [`StoredRecord::Unreadable`], so
/// the caller reports it and uses its default, never failing the job that reads it (T12.56).
/// The stored bytes are unchanged.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredRecord<T> {
    /// Nothing stored.
    Absent,
    /// A stored value this build reads.
    Read(T),
    /// A stored value this build cannot parse.
    Unreadable,
}

impl<T> StoredRecord<T> {
    /// The value read; `None` when nothing is stored or it cannot be read.
    #[must_use]
    pub fn value(self) -> Option<T> {
        match self {
            Self::Read(v) => Some(v),
            Self::Absent | Self::Unreadable => None,
        }
    }

    /// Something is stored, whether or not this build can read it.
    #[must_use]
    pub fn exists(&self) -> bool {
        !matches!(self, Self::Absent)
    }

    /// A value is stored that this build cannot read.
    #[must_use]
    pub fn is_unreadable(&self) -> bool {
        matches!(self, Self::Unreadable)
    }
}

/// The JSON record stored under `key`, as [`StoredRecord`].
///
/// # Errors
/// Store errors.
pub(crate) fn json_record<T: serde::de::DeserializeOwned>(
    store: &Store,
    key: &LocalKey,
) -> Result<StoredRecord<T>, RuntimeError> {
    Ok(match store.local_value(key.as_str())? {
        None => StoredRecord::Absent,
        Some(v) => serde_json::from_slice(&v).map_or(StoredRecord::Unreadable, StoredRecord::Read),
    })
}

/// An on/off setting's stored word: `on` or `off`, anything else `None`.
pub(crate) fn on_off(text: &str) -> Option<bool> {
    match text {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn local_setting_reader_reports_what_it_does_not_know() {
        let parse = |t: String| on_off(&t).ok_or(t);
        let of =
            |b: Option<&[u8]>| setting_of("k", b, |b| parse(String::from_utf8_lossy(b).into()));
        assert_eq!(of(None), Setting::Absent);
        assert_eq!(of(Some(b"on")), Setting::Known(true));
        assert_eq!(of(Some(b"off")), Setting::Known(false));
        let unknown = UnknownSetting {
            key: "k",
            stored: "later".into(),
        };
        assert_eq!(of(Some(b"later")), Setting::Unknown(unknown.clone()));
        let mut seen = Vec::new();
        assert_eq!(of(Some(b"later")).known(&mut seen), None);
        assert_eq!(of(Some(b"on")).known(&mut seen), Some(true));
        assert_eq!(of(None).known(&mut seen), None);
        assert_eq!(seen, vec![unknown.clone()]);
        assert_eq!(of(None).or_default_with(|| false), (false, None));
        assert_eq!(of(Some(b"on")).or_default_with(|| false), (true, None));
        assert_eq!(
            of(Some(b"later")).or_default_with(|| false),
            (false, Some(unknown))
        );
        for word in ["On", "ON", " on", "", "true"] {
            assert_eq!(on_off(word), None, "{word:?}");
        }
    }

    #[test]
    fn local_setting_reader_reads_the_store_as_text() {
        let dir = crate::testutil::TempDir::new("local-setting");
        let (svc, _) = crate::testutil::services(&dir);
        let mut db = svc.store();
        let key = crate::live_summaries::LIVE_SUMMARIES_KEY;
        let read = |db: &Store| read_setting(db, key, |t| on_off(&t).ok_or(t)).unwrap();
        assert_eq!(read(&db), Setting::Absent);
        set(&mut db, &DeviceRecord::LiveSummaries.key(), b"on").unwrap();
        assert_eq!(read(&db), Setting::Known(true));
        set(&mut db, &DeviceRecord::LiveSummaries.key(), b"o\xffn").unwrap();
        assert_eq!(
            read(&db),
            Setting::Unknown(UnknownSetting {
                key,
                stored: "o\u{fffd}n".into()
            })
        );
    }

    fn id(n: u8) -> EntityId {
        EntityId::from_bytes([0x01, 0x90, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, n])
    }

    #[test]
    fn local_keys_name_their_meeting_and_nothing_else() {
        let (m, other) = (id(1), id(2));
        for &r in MeetingRecord::ALL {
            let before: Vec<&str> = (0..r.meeting_at()).map(|_| "x").collect();
            let key = r.key(&before, m, &["mic"]);
            assert_eq!(meeting_of(key.as_str()), Some(m), "{key:?}");
            assert_ne!(meeting_of(key.as_str()), Some(other));
        }
        for &d in DeviceRecord::ALL {
            assert_eq!(meeting_of(d.key().as_str()), None, "{d:?}");
        }
        assert_eq!(meeting_of("device_id"), None);
        assert_eq!(meeting_of("live-stretches/not-an-id/mic"), None);
    }

    #[test]
    fn local_record_prefixes_do_not_overlap() {
        for &a in MeetingRecord::ALL {
            assert!(a.prefix().ends_with('/'));
            for &b in MeetingRecord::ALL {
                if a != b {
                    assert!(!b.prefix().starts_with(a.prefix()), "{a:?} / {b:?}");
                }
            }
            for &d in DeviceRecord::ALL {
                assert!(!d.key().as_str().starts_with(a.prefix()), "{a:?} / {d:?}");
            }
        }
    }

    /// Files of the modules `file` declares out of line (`mod name;`), each with whether the
    /// declaration is under `#[cfg(test)]`. `#[path]` is relative to `file`'s folder;
    /// otherwise children of `lib.rs`, `main.rs` and `mod.rs` sit beside it and children of
    /// `foo.rs` in `foo/`.
    fn child_modules(file: &std::path::Path, src: &str) -> Vec<(std::path::PathBuf, bool)> {
        let dir = file.parent().unwrap();
        let stem = file.file_stem().unwrap().to_string_lossy();
        let base = if matches!(stem.as_ref(), "lib" | "main" | "mod") {
            dir.to_owned()
        } else {
            dir.join(stem.as_ref())
        };
        let mut out = Vec::new();
        let (mut test, mut path) = (false, None::<String>);
        for line in src.lines() {
            let t = line.trim();
            if t == "#[cfg(test)]" {
                test = true;
                continue;
            }
            if let Some(p) = t
                .strip_prefix("#[path = \"")
                .and_then(|r| r.strip_suffix("\"]"))
            {
                path = Some(p.to_owned());
                continue;
            }
            if t.starts_with("#[") || t.starts_with("///") {
                continue;
            }
            let decl = without_visibility(t)
                .strip_prefix("mod ")
                .and_then(|r| r.strip_suffix(';'));
            if let Some(name) = decl {
                let f = match path.take() {
                    Some(p) => dir.join(p),
                    None if base.join(format!("{name}.rs")).exists() => {
                        base.join(format!("{name}.rs"))
                    }
                    None => base.join(name).join("mod.rs"),
                };
                out.push((f, test));
            }
            test = false;
            path = None;
        }
        out
    }

    /// `t` without a leading visibility (`pub`, `pub(crate)`, `pub(super)`, `pub(in path)`).
    fn without_visibility(t: &str) -> &str {
        if let Some(rest) = t.strip_prefix("pub(") {
            return rest.split_once(')').map_or(t, |(_, r)| r.trim_start());
        }
        t.strip_prefix("pub ").map_or(t, str::trim_start)
    }

    /// The source files of a crate reached from `src/lib.rs` and `src/main.rs` through module
    /// declarations: `(production, test-only)`, a file being test-only when its declaration,
    /// or one above it, is under `#[cfg(test)]`.
    fn declared_files(
        krate: &std::path::Path,
    ) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        let mut todo: Vec<(std::path::PathBuf, bool)> = ["lib.rs", "main.rs"]
            .iter()
            .map(|r| krate.join("src").join(r))
            .filter(|p| p.exists())
            .map(|p| (p, false))
            .collect();
        let (mut shipped, mut tests) = (Vec::new(), Vec::new());
        while let Some((f, test_only)) = todo.pop() {
            let Ok(src) = std::fs::read_to_string(&f) else {
                assert!(test_only, "{}: declared but not readable", f.display());
                continue;
            };
            for (child, test) in child_modules(&f, &src) {
                todo.push((child, test_only || test));
            }
            if test_only {
                tests.push(f);
            } else {
                shipped.push(f);
            }
        }
        (shipped, tests)
    }

    /// The production source files of a crate: from `src/lib.rs` and `src/main.rs` through
    /// every module declaration not under `#[cfg(test)]`, so a test-only file is left out by
    /// how it is declared, not by its name.
    pub(crate) fn production_files(krate: &std::path::Path) -> Vec<std::path::PathBuf> {
        declared_files(krate).0
    }

    /// Every `.rs` file under `krate`'s `src` that no module declaration reaches, shipped or
    /// test-only: a file the scans would silently skip.
    fn unreached_files(krate: &std::path::Path) -> Vec<std::path::PathBuf> {
        let (shipped, tests) = declared_files(krate);
        let canon = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
        let reached: std::collections::HashSet<std::path::PathBuf> =
            shipped.iter().chain(&tests).map(|p| canon(p)).collect();
        let mut all = Vec::new();
        all_rs_files(&krate.join("src"), &mut all);
        all.into_iter()
            .filter(|f| !reached.contains(&canon(f)))
            .collect()
    }

    /// Every scanned crate (shipped workspace crates with a `src`, and both apps) has no source
    /// file its module declarations do not reach, so `production_files` cannot skip a module
    /// unseen (T10.8i review).
    #[test]
    fn local_scan_reaches_every_source_file() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let skip = test_support_packages(&root);
        let mut crates: Vec<std::path::PathBuf> = workspace_members(&root)
            .iter()
            .filter(|m| m.as_str() != "xtask" && !skip.contains(m))
            .map(|m| root.join("crates").join(m))
            .filter(|d| d.join("src").exists())
            .collect();
        crates.extend(["apps/desktop/src-tauri", "apps/android/src-tauri"].map(|a| root.join(a)));
        let unreached: Vec<String> = crates
            .iter()
            .flat_map(|c| unreached_files(c))
            .map(|f| f.display().to_string())
            .collect();
        assert!(
            unreached.is_empty(),
            "source files no module declaration reaches:\n{}",
            unreached.join("\n")
        );
    }

    /// The control: in an invented crate, a file no declaration reaches is listed; shipped and
    /// test-only modules (and a test module's own child) are not.
    #[test]
    fn local_scan_lists_a_file_no_declaration_reaches() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "earshot-scan-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("t")).unwrap();
        let files = [
            ("lib.rs", "pub(super) mod a;\n#[cfg(test)]\nmod t;\n"),
            ("a.rs", ""),
            ("t/mod.rs", "mod inner;\n"),
            ("t/inner.rs", ""),
            ("orphan.rs", ""),
        ];
        for (name, text) in files {
            std::fs::write(src.join(name), text).unwrap();
        }
        let unreached = unreached_files(&dir);
        let shipped = production_files(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(unreached, [src.join("orphan.rs")]);
        assert_eq!(shipped.len(), 2, "{shipped:?}");
    }

    #[test]
    fn local_scan_strips_every_visibility_from_a_module_declaration() {
        let lib = std::path::Path::new("/k/src/lib.rs");
        let src = "pub(super) mod a;\npub(in crate::x) mod b;\npub mod c;\npub(crate) mod d;\n";
        let got: Vec<std::path::PathBuf> = child_modules(lib, src)
            .into_iter()
            .map(|(f, _)| f)
            .collect();
        let want: Vec<std::path::PathBuf> = ["a", "b", "c", "d"]
            .map(|m| std::path::PathBuf::from(format!("/k/src/{m}/mod.rs")))
            .to_vec();
        assert_eq!(got, want);
    }

    pub(crate) use crate::source_scan::{after_test_items, blank, without_test_items};

    /// The shipped code of a source file: comments and literals blanked, then the items under
    /// `#[cfg(test)]` dropped, lines and offsets kept. Every runtime source scan reads a file
    /// through this (and its files through [`production_files`]).
    pub(crate) fn shipped_code(text: &str) -> String {
        without_test_items(&blank(text))
    }

    /// Workspace members (folder names, which are the package names) from the root
    /// manifest.
    pub(crate) fn workspace_members(root: &std::path::Path) -> Vec<String> {
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let list = manifest
            .split_once("members = [")
            .and_then(|(_, r)| r.split_once(']'))
            .expect("workspace members list")
            .0;
        list.split(',')
            .map(|m| m.trim().trim_matches('"'))
            .filter(|m| !m.is_empty())
            .map(|m| m.rsplit('/').next().unwrap().to_owned())
            .collect()
    }

    /// `net_guard::TEST_SUPPORT_PACKAGES`, read from xtask's source (fails closed).
    pub(crate) fn test_support_packages(root: &std::path::Path) -> Vec<String> {
        let src = std::fs::read_to_string(root.join("xtask/src/net_guard.rs")).unwrap();
        let list = src
            .split_once("pub const TEST_SUPPORT_PACKAGES: &[&str] = &[")
            .and_then(|(_, r)| r.split_once("];"))
            .expect("TEST_SUPPORT_PACKAGES in xtask/src/net_guard.rs")
            .0;
        list.split(',')
            .map(|m| m.trim().trim_matches('"').to_owned())
            .filter(|m| !m.is_empty())
            .collect()
    }

    /// The lines of `src`'s shipped code that write `local_state` directly, numbered from 1.
    fn registry_bypass(src: &str) -> Vec<(usize, String)> {
        shipped_code(src)
            .lines()
            .zip(src.lines())
            .enumerate()
            .filter(|(_, (code, _))| code.contains(concat!("set_local", "_value(")))
            .map(|(n, (_, line))| (n + 1, line.to_owned()))
            .collect()
    }

    /// The registry scan sees a direct write placed after each kind of test-only item, and not
    /// one in a comment or a string.
    #[test]
    fn local_state_scan_finds_a_write_after_test_items() {
        let write = concat!("store.set_local", "_value(key, value);");
        for planted in after_test_items(write) {
            assert_eq!(registry_bypass(&planted).len(), 1, "{planted}");
        }
        let prose = format!("// {write}\nlet s = \"{write}\";\n");
        assert!(registry_bypass(&prose).is_empty(), "{prose}");
    }

    #[test]
    fn local_state_is_written_only_through_the_registry() {
        // Every shipped workspace crate except the store (which owns `local_state`) and
        // xtask; test-support crates are not shipped.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let skip = test_support_packages(&root);
        assert!(!skip.is_empty());
        let members = workspace_members(&root);
        assert!(members.iter().any(|m| m == "earshot-cli"), "{members:?}");
        let mut files = Vec::new();
        for krate in members
            .iter()
            .filter(|m| !matches!(m.as_str(), "xtask" | "earshot-store") && !skip.contains(m))
        {
            files.extend(production_files(&root.join("crates").join(krate)));
        }
        let mine = std::path::Path::new(file!()).file_name().unwrap();
        assert!(
            files.iter().any(|f| f.file_name() == Some(mine)),
            "the scan reaches this module"
        );
        assert!(
            !files.iter().any(|f| f.ends_with("delete_tests.rs")),
            "test-only files are left out"
        );
        let mut bypass = Vec::new();
        for f in &files {
            if f.file_name() == Some(mine) && f.starts_with(root.join("crates/earshot-runtime")) {
                continue;
            }
            let src = std::fs::read_to_string(f).unwrap();
            for (n, line) in registry_bypass(&src) {
                bypass.push(format!("{}:{n}: {}", f.display(), line.trim()));
            }
        }
        assert!(
            bypass.is_empty(),
            "write device-local values through local::set with a registry key, so meeting \
             deletion sweeps them:\n{}",
            bypass.join("\n")
        );
    }

    /// The accessors of a voiceprint's stored base (docs/voice-samples.md 3.2), written split
    /// so this file never names them.
    const BASE_ACCESSORS: [&str; 3] = [
        concat!("base", "_sum"),
        concat!("base", "_count"),
        concat!("base", "_speech_ms"),
    ];

    /// The places allowed to read a voiceprint's base: the fold, the store's rows and sync.
    const BASE_READERS: [&str; 4] = [
        "crates/earshot-core/src/voiceprint/",
        "crates/earshot-store/src/repo.rs",
        "crates/earshot-store/src/sync.rs",
        // The page apply moved here from sync.rs in T14.57: it re-stamps a kept print tombstone
        // and zeroes a pulled one, rebuilding the stored row as stored, never folding a voice.
        "crates/earshot-store/src/guarded.rs",
    ];

    /// Every `.rs` file under `dir` (sources, tests, examples), leaving out build output.
    fn all_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                let build_output = path.file_name().is_some_and(|n| n == "target")
                    || path.join("CACHEDIR.TAG").exists();
                if !build_output {
                    all_rs_files(&path, out);
                }
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(path);
            }
        }
    }

    /// The lines of `src` that name a base accessor.
    fn base_reads(src: &str) -> Vec<(usize, &str)> {
        src.lines()
            .enumerate()
            .filter(|(_, l)| BASE_ACCESSORS.iter().any(|a| l.contains(a)))
            .map(|(n, l)| (n + 1, l))
            .collect()
    }

    #[test]
    fn voiceprint_base_is_read_only_by_the_fold() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        all_rs_files(&root.join("crates"), &mut files);
        all_rs_files(&root.join("apps/desktop/src-tauri"), &mut files);
        let rel = |f: &std::path::Path| {
            f.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        };
        let names: Vec<String> = files.iter().map(|f| rel(f)).collect();
        for reached in [
            "crates/earshot-core/src/voiceprint/sample.rs",
            "crates/earshot-store/src/repo.rs",
            "crates/earshot-runtime/examples/vp_readout.rs",
            "crates/earshot-onnx/tests/voiceprint_calibration.rs",
            "apps/desktop/src-tauri/src/detail.rs",
        ] {
            assert!(
                names.iter().any(|n| n == reached),
                "the scan reaches {reached}"
            );
        }
        let mut found = Vec::new();
        for (f, name) in files.iter().zip(&names) {
            if BASE_READERS.iter().any(|r| name.starts_with(r)) {
                continue;
            }
            let src = std::fs::read_to_string(f).unwrap();
            for (n, line) in base_reads(&src) {
                found.push(format!("{name}:{n}: {}", line.trim()));
            }
        }
        assert!(
            found.is_empty(),
            "read a voiceprint through voiceprint::effective or live_prints, never its stored \
             base:\n{}",
            found.join("\n")
        );
    }

    /// The lines of `src` that fold a print over no samples (`effective(.., &[])`), which
    /// would read a print as its base alone while samples are stored (T12.77b2).
    /// Calls are matched across lines (rustfmt wraps long ones); each hit is reported at the
    /// line its call starts on.
    fn folds_over_nothing(src: &str) -> Vec<(usize, &str)> {
        let mut out: Vec<(usize, &str)> = Vec::new();
        for (i, _) in src.match_indices("effective(") {
            let args_start = i + "effective(".len();
            let mut depth = 1usize;
            let mut end = None;
            for (j, c) in src[args_start..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(args_start + j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else { continue };
            let args: String = src[args_start..end]
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            if args.trim_end_matches(',').ends_with(",&[]") {
                let n = src[..i].matches('\n').count();
                let line = src.lines().nth(n).unwrap_or("");
                if out.last().is_none_or(|(m, _)| *m != n + 1) {
                    out.push((n + 1, line));
                }
            }
        }
        out
    }

    /// The folds over no samples in `src`'s shipped code, numbered from 1.
    fn shipped_folds(src: &str) -> Vec<(usize, String)> {
        folds_over_nothing(&shipped_code(src))
            .into_iter()
            .map(|(n, _)| (n, src.lines().nth(n - 1).unwrap_or("").to_owned()))
            .collect()
    }

    /// The fold scan sees a fold over nothing placed after each kind of test-only item.
    #[test]
    fn voiceprint_effective_scan_finds_a_fold_after_test_items() {
        for planted in after_test_items("let e = voiceprint::effective(&v, &[]);") {
            assert_eq!(shipped_folds(&planted).len(), 1, "{planted}");
        }
    }

    #[test]
    fn voiceprint_effective_is_never_folded_over_no_samples_in_shipped_code() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let skip = test_support_packages(&root);
        let mut files = Vec::new();
        for krate in workspace_members(&root)
            .iter()
            .filter(|m| m.as_str() != "xtask" && !skip.contains(m))
        {
            let dir = root.join("crates").join(krate);
            if dir.join("src").exists() {
                files.extend(production_files(&dir));
            }
        }
        files.extend(production_files(&root.join("apps/desktop/src-tauri")));
        for reached in ["sample.rs", "post/mod.rs", "my_voice.rs", "detail.rs"] {
            assert!(
                files
                    .iter()
                    .any(|f| f.to_string_lossy().replace('\\', "/").ends_with(reached)),
                "the scan reaches {reached}"
            );
        }
        assert!(
            !files.iter().any(|f| f.ends_with("sample_tests.rs")),
            "test-only files are left out"
        );
        let mut found = Vec::new();
        for f in &files {
            let src = std::fs::read_to_string(f).unwrap();
            for (n, line) in shipped_folds(&src) {
                found.push(format!("{}:{n}: {}", f.display(), line.trim()));
            }
        }
        assert!(
            found.is_empty(),
            "fold a print with its stored samples (voiceprint::live_prints, live_prints_of), \
             never over none:\n{}",
            found.join("\n")
        );
    }

    #[test]
    fn voiceprint_effective_scan_finds_a_fold_over_nothing_and_passes_real_folds() {
        assert_eq!(
            folds_over_nothing("let a = 1;\nlet e = voiceprint::effective(&v, &[]).count();\n"),
            vec![(2, "let e = voiceprint::effective(&v, &[]).count();")]
        );
        assert!(folds_over_nothing("let e = effective(&v, &samples);\n").is_empty());
        assert!(
            folds_over_nothing("pub fn effective(print: &Voiceprint, samples: &[S]) -> E {\n")
                .is_empty()
        );
        assert!(folds_over_nothing("let e = fold(&v, &samples, &[]);\n").is_empty());
        // A call rustfmt wrapped over several lines, with a trailing comma.
        let wrapped = "let a = 1;\nlet e = voiceprint::effective(\n    &a_long_print_name,\n    &[],\n)\n.count();\n";
        assert_eq!(
            folds_over_nothing(wrapped),
            vec![(2, "let e = voiceprint::effective(")]
        );
        assert!(
            folds_over_nothing("let e = effective(\n    &v,\n    &samples_of(v.id()),\n);\n")
                .is_empty()
        );
    }

    #[test]
    fn voiceprint_base_scan_finds_a_read_and_passes_the_fold_names() {
        let read = format!(
            "let s = v.{}();\nlet e = effective(&v, &[]);\n",
            BASE_ACCESSORS[0]
        );
        assert_eq!(base_reads(&read), vec![(1, read.lines().next().unwrap())]);
        assert!(base_reads("let e = effective(&v, &[]).sum();\nv.meta().deleted\n").is_empty());
        for a in BASE_ACCESSORS {
            assert_eq!(base_reads(&format!("x.{a}()")).len(), 1, "{a}");
        }
    }

    #[test]
    fn local_scan_follows_module_declarations_and_leaves_test_modules_out() {
        let lib = std::path::Path::new("/k/src/lib.rs");
        let src = "#[cfg(test)]\n#[path = \"x_tests.rs\"]\nmod tests;\n/// Docs.\npub mod live;\n#[cfg(windows)]\nmod win;\n#[cfg(test)]\nmod testutil;\nuse a::b;\n";
        let got = child_modules(lib, src);
        let want: Vec<(std::path::PathBuf, bool)> = vec![
            ("/k/src/x_tests.rs".into(), true),
            ("/k/src/live/mod.rs".into(), false),
            ("/k/src/win/mod.rs".into(), false),
            ("/k/src/testutil/mod.rs".into(), true),
        ];
        assert_eq!(got, want);
        // Children of a non-mod file live in its own folder.
        let got = child_modules(std::path::Path::new("/k/src/post.rs"), "mod a;\n");
        assert_eq!(got, vec![("/k/src/post/a/mod.rs".into(), false)]);
    }

    #[test]
    fn local_shipped_code_keeps_a_field_after_a_test_only_field_named_union() {
        // `union` is a contextual keyword: a test-only field of that name is not a block item.
        let src = "struct S {\n    #[cfg(test)]\n    union: X,\n    shipped_field: u8,\n}\n";
        let code = shipped_code(src);
        assert!(code.contains("shipped_field"), "{code}");
        assert!(!code.contains("union"), "{code}");
    }

    #[test]
    fn local_shipped_code_drops_test_items_only() {
        let src = "fn a() {}\n#[cfg(test)]\nfn t() {\n    x();\n}\nfn b() {}\n#[cfg(test)]\nmod tests;\nfn c() {}\n";
        let code = shipped_code(src);
        assert_eq!(
            code.lines().count(),
            src.lines().count(),
            "lines kept in place"
        );
        let lines: Vec<&str> = code
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(lines, ["fn a() {}", "fn b() {}", "fn c() {}"]);
        // A test-only struct field, initialiser or last parameter takes nothing after it, and
        // a brace in a literal or comment counts for nothing.
        let src = "struct S {\n    #[cfg(test)]\n    x: u8,\n    y: u8,\n}\nfn f(a: u8, #[cfg(test)] h: H) {\n    let s = \"}\"; // }\n    g(a);\n}\n";
        let code = shipped_code(src);
        assert!(code.contains("y: u8,") && code.contains("g(a);"), "{code}");
        assert!(!code.contains("x: u8") && !code.contains("h: H"), "{code}");
        // Without blanking first, the item is found the same way and literals stay.
        let raw = without_test_items(src);
        assert!(
            raw.contains("let s = \"}\"; // }") && !raw.contains("h: H"),
            "{raw}"
        );
    }
}
