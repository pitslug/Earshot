//! The Obsidian vault on Android (T10.5ba): the export's [`VaultFs`](earshot_store::VaultFs)
//! over the Storage Access Framework ([`SafVaultFs`] over [`Documents`]).
//!
//! On Android the vault is a folder the person grants with the system folder picker (a tree
//! URI); its files are documents of a provider, reached through `DocumentsContract`. The
//! provider's calls ([`Documents`]) are plain Rust here, so every rule below is tested on the
//! host, through the real export too, against a fake provider that behaves like Android's
//! `FileSystemProvider` (taken names land at `note.md (1)` on a create and `note (1).md` on a
//! rename, names ignore case and are trimmed past 255 bytes) and can refuse, change names,
//! fail and race.
//!
//! # The export invariants SAF cannot keep, and what is done instead
//!
//! `DocumentsContract` has no exclusive create, no no-replace rename, no atomic replace and no
//! folder sync: a create or rename whose name is taken lands at another name (or fails, by
//! provider), and nothing is atomic beyond one call. Each [`VaultFs`](earshot_store::VaultFs)
//! guarantee the export rests on (the invariant map on that trait) is kept here as follows:
//!
//! - **Exclusive create** (`write_new`, `probe`: `AlreadyExists` only when nothing was
//!   created): the folder is looked at first and a taken name answers `AlreadyExists` with
//!   nothing created. A create that still lands at another name (the name was taken in
//!   between, or the provider changed it) deletes the document it made, then answers
//!   `AlreadyExists` when the name is now taken (or the folder cannot be listed to tell) and
//!   `InvalidInput` when it is not (the provider does not accept the name). If that delete
//!   fails the answer is an error other than `AlreadyExists`, so the export never retries past
//!   a file it made; so is a create the provider answers with [`left_behind`] (its follow-up
//!   and the removal both failed). A failed write deletes the document. A create the provider refuses
//!   created nothing (the [`Documents`] contract).
//! - **No-replace rename** (`rename_noreplace`): the target is looked at first (taken:
//!   `AlreadyExists`, nothing moved). Two windows are named and accepted, as the trait accepts
//!   the window between the re-check and the replace:
//!   - between that look and the provider's rename, a file that takes the exact target name
//!     after the provider picked it is replaced (`FileSystemProvider.renameDocument` is
//!     `buildUniqueFile` then `File.renameTo`, which is rename(2));
//!   - a file that takes the name before the provider picks it makes the rename land at
//!     `<target> (1)`: the temp is put back under its own name, or deleted if it cannot be
//!     (it is the export's own), and the answer is `AlreadyExists`. Until then, and for good
//!     if both the put-back and the delete fail or the app is killed in between, a second
//!     visible copy of the note sits at `<target> (1)`; nothing sweeps it.
//!
//!   Source and target must share a folder (the export's always do); otherwise the answer is
//!   `Unsupported`.
//! - **Atomic replace** (`replace`): the old note is renamed aside to
//!   `.<note>.<pid>-<n>.earshot-old`, the temp is renamed to the note's name, and the aside
//!   copy is deleted. A reader sees the old note, the new one or (between the two renames)
//!   none, never a mix: no note is written in place. If the name is taken in that gap, the
//!   new content goes back to its temp name, the old note is renamed back (landing beside
//!   the newcomer, still visible) and the answer is `AlreadyExists`; if it cannot be renamed
//!   back it keeps its aside name. A crash leaves the old note under its aside name, which is
//!   not a temp name, so the temp sweep never removes it; instead the export's
//!   `recover_note` (under the meeting's lease, on the note's own path, before it looks at
//!   it) puts it back: with no note there the newest of this meeting's aside copies is
//!   renamed back, and beside this meeting's note its aside copies are leftovers and are
//!   deleted. Only copies holding this meeting's note are touched, and nothing beside another
//!   meeting's note. Every other operation, `stat` and `read` included, changes nothing.
//!
//!   Recovery happens only when this device exports that meeting again, at its recorded path
//!   (or at the render's path with no record). A note whose record was lost and that sits at
//!   `<stem> (n).md` is never recovered: the accepted limit of a lost record.
//! - **Folder clock** (`probe`, `list`): the provider's own `COLUMN_LAST_MODIFIED` of a file
//!   created now, against the same column of the listed temps. A provider that gives no time
//!   (null, or 0) has no clock: `probe` fails, so `validate_vault` refuses the vault.
//! - **Durability** (`write_new`, `sync_dir`): a written file's descriptor is synced before
//!   it is closed; a rename is committed by the provider (there is no folder to sync), so
//!   `sync_dir` only checks that the folder exists.
//! - **Names**: a name refers to the document with exactly that name, else to the one
//!   document with it in another letter case (Android's shared storage ignores case, so a note
//!   the person renamed from `Standup.md` to `standup.md` is still the note), and a name counts
//!   as taken in any letter case. A name two documents share is something (`stat` succeeds, so
//!   the export's free-name search moves on to `(2)`) that cannot be read or timed.
//!
//! Errors carry fixed words only, never a document name or URI (a note's name is a meeting's
//! title): every provider error's text is replaced, keeping its kind.
//!
//! # On the phone (T10.5bb)
//!
//! [`TreeDocuments`] is the real [`Documents`]: every rule of the contract (a create whose row
//! cannot be read back is deleted, a rename answers with the new id and name or is put back,
//! null or 0 times are no time, a missing document deletes fine) is plain Rust over [`Calls`],
//! the raw calls, and tested on the host. On Android, `android::tree_documents` gives the
//! [`Calls`] over JNI: one static function of the Kotlin `SafDocuments` object each
//! ([`bridge`]), Java exceptions mapped to kinds by class ([`EXCEPTION_KINDS`]), never by
//! message. Rust needs the application context first, from `SafDocuments.nativeInit`, which
//! the vault plugin's `load` calls (T10.5bc); nothing calls it before then.
//!
//! Every call is a blocking binder call into the provider: an export never runs on Android's
//! main thread. Each call attaches its thread to the Java VM for its own duration; a caller
//! that runs a whole export holds one `android::Attachment` for it instead.

#![deny(unsafe_code)]

pub mod bridge;
mod documents;
mod provider;
mod saf;

// All `unsafe` of the crate: the exported JNI symbol of the native init.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod android;

pub use documents::{Doc, Documents, is_left_behind, left_behind};
pub use provider::{Calls, EXCEPTION_KINDS, TreeDocuments, exception_kind};
pub use saf::{ASIDE_SUFFIX, SafVaultFs};

#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod provider_tests;
// The runtime's source-scan reader, the same file compiled here (T10.8k): this crate cannot
// depend on the runtime.
#[cfg(test)]
#[path = "../../earshot-runtime/src/source_scan.rs"]
mod source_scan;
#[cfg(test)]
mod tests;
