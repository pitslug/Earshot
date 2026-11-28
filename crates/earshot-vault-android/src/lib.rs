//! The Obsidian vault on Android (T10.5b): the export's [`VaultFs`](earshot_store::VaultFs)
//! over the Storage Access Framework ([`SafVaultFs`] over [`Documents`]).
//!
//! On Android the vault is a folder the person grants with the system folder picker (a tree
//! URI); its files are documents of a provider, reached through `DocumentsContract`. The
//! provider's calls ([`Documents`]) are plain Rust here, so every rule below is tested on the
//! host against a fake provider that behaves like Android's `FileSystemProvider` (taken names
//! land at `name (1)`, case-insensitive names) and can refuse, change names and race.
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
//!   `AlreadyExists` when the name is now taken and `InvalidInput` when it is not (the
//!   provider does not accept the name). If that delete fails the answer is an error other
//!   than `AlreadyExists`, so the export never retries past a file it made. A failed write
//!   deletes the document.
//! - **No-replace rename** (`rename_noreplace`): the target is looked at first (taken:
//!   `AlreadyExists`, nothing moved). A rename never replaces anything on any provider (a
//!   taken name lands elsewhere or fails), so a file that appears at the target in between is
//!   never overwritten: the export's temp is put back under its own name (deleted if it
//!   cannot be, as it is the export's own) and the answer is `AlreadyExists`. A short window
//!   remains in which the temp is visible as `<target> (1)`. Source and target must share a
//!   folder (the export's always do); otherwise the answer is `Unsupported`.
//! - **Atomic replace** (`replace`): the old note is renamed aside to
//!   `.<note>.<pid>-<n>.earshot-old`, the temp is renamed to the note's name, and the aside
//!   copy is deleted. A reader sees the old note, the new one or (between the two renames)
//!   none, never a mix: no note is written in place. If the name is taken in that gap, the
//!   new content goes back to its temp name, the old note is renamed back (landing beside
//!   the newcomer, still visible) and the answer is `AlreadyExists`. The aside name is not a
//!   temp name, so a copy a crash leaves there is never swept as a stale temp (it is hidden
//!   by its leading dot; the next export writes the note again, as for a deleted note).
//! - **Folder clock** (`probe`, `list`): the provider's own `COLUMN_LAST_MODIFIED` of a file
//!   created now, against the same column of the listed temps. A provider that gives no time
//!   (null, or 0) has no clock: `probe` fails and the export cleans nothing.
//! - **Durability** (`write_new`, `sync_dir`): a written file's descriptor is synced before
//!   it is closed; a rename is committed by the provider (there is no folder to sync), so
//!   `sync_dir` only checks that the folder exists.
//! - **Names**: names are compared exactly, except that a name counts as taken when any
//!   document in the folder has it in another letter case (Android's shared storage ignores
//!   case), so a taken check errs towards `AlreadyExists`. Two documents with one name (some
//!   providers allow it) make a path ambiguous: it cannot be read or stat'ed, and it counts as
//!   taken. A folder named in another case than an existing one is not matched to it.
//!
//! Errors carry fixed words only, never a document name or URI (a note's name is a meeting's
//! title).

#![deny(unsafe_code)]

mod documents;
mod saf;

pub use documents::{Doc, Documents};
pub use saf::{ASIDE_SUFFIX, SafVaultFs};

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;
