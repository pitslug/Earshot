//! Storage adapter: SQLite database, FLAC audio files, retention and export file writer.
//!
//! - [`Store`]: `earshot.db` (WAL, migrations) implementing the core repository traits.
//! - [`DataDir`]: the per-device layout of PLAN.md 3.6.
//! - [`FlacTrackWriter`]: streaming 16-bit mono FLAC per track, finalised by rename.
//! - [`Store::finalize_track_audio`]: the only way an `AudioFile` row is written for new
//!   audio, and only after its FLAC file is finalised (PLAN.md 3.6 crash safety).
//! - [`run_retention`] (summary-gated, [`due_audio`]), [`load_meeting_audio`]: retention and
//!   re-transcription inputs; both tolerate rows whose file is missing.
//! - [`Store::delete_meeting`]: deletes a meeting (files before rows, tombstones, export
//!   records, device-local records the caller names, a truncating checkpoint).
//! - [`export_note`], [`validate_vault`]: atomic Obsidian export of the whole rendered note
//!   to its recorded path (T14.63: no merge, the vault is never searched), reaching the
//!   vault only through a [`VaultFs`] ([`StdVaultFs`] for the local file system).
//! - [`encode_versioned`], [`split_version`]: the `version u32 LE | JSON` framing of the
//!   device-local records.

mod audio;
mod db;
mod delete;
mod export;
mod flac;
mod fsutil;
mod guarded;
pub mod identities;
mod layout;
mod replaced;
mod repo;
mod schema;
mod sync;
mod vault_fs;
mod versioned;

// The runtime's source-scan reader, the same file compiled here (T10.8k): the runtime depends
// on this crate, so it cannot be a dependency.
#[cfg(test)]
#[path = "../../earshot-runtime/src/source_scan.rs"]
mod source_scan;

pub use audio::{
    AudioProvenance, DAY_MS, DueAudio, HOUR_MS, MeetingAudio, ORPHAN_GRACE_MS,
    RETENTION_CLOCK_PREFIX, RETENTION_CLOCK_VERSION, RemovedAudio, RetentionClock, RetentionPolicy,
    RetentionReport, TrackFileRecovery, WithStore, decode_retention_clock, due_audio,
    encode_retention_clock, finalize_track_audio_outside_lock, load_meeting_audio,
    recover_track_file, remove_audio, remove_stale_part, retention_clock, retention_clock_key,
    run_retention, sweep_orphan_audio,
};
pub use db::{ReadOnlyStore, SCHEMA_VERSION, Store, StoreError, StoreTx};
pub use delete::{MeetingDeletion, PersonRemoval, UnlinkedRow, first_free_speaker_name};
pub use export::{
    ExportAction, ExportDb, ExportItem, ExportReport, VaultError, export_note, export_notes,
    validate_vault,
};
pub use flac::{
    FinishedFlac, FlacTrackWriter, PartRecovery, WriteFault, describe_flac, read_flac,
    read_flac_span, recover_part,
};
pub use fsutil::total_memory;
pub use guarded::{
    ChainEnd, Col, DAMAGE_SCAN_PAGE, DamageCounts, DamageScan, Deleted, EXTERNAL_SQL_OWNERS,
    GuardedRead, GuardedTx, Identity, MeetingLink, PersonLink, PrintLink, SQL_OWNERS, SampleLink,
    SpeakerLink, VoiceRows, Written, chain_end, damage_scan, identity_in, identity_of_links,
    identity_tx, sweep_identities,
};
pub use layout::DataDir;
pub use replaced::{Cleared, PushGuard};
pub use sync::{
    AfterApply, Applied, ApplyRules, HELD_REPLACED_KEY, Held, HoldReason, Incoming,
    MAX_CLOCK_AHEAD_MS, OutboxPage, RequestsMark, SyncKinds, SyncedRow, removal_repair_tx,
};
pub use vault_fs::{StdVaultFs, VaultEntry, VaultFs, VaultStat};
pub use versioned::{encode_versioned, split_version};
