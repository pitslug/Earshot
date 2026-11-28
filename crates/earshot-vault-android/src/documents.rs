//! The Storage Access Framework calls the vault writer needs ([`Documents`]), as plain Rust
//! with no JNI, so everything built on them runs and is tested on the host.
//!
//! Each method is one call of Android's `DocumentsContract` / `ContentResolver` on the
//! documents of one tree (the vault folder the person chose with the system folder picker).
//! The Android implementation (over JNI) keeps the tree URI; these calls name documents by
//! their document id.
//!
//! What the calls do not promise is what [`crate::SafVaultFs`] handles: a create or rename
//! whose name is taken lands at another name (`FileSystemProvider`'s `buildUniqueFile`:
//! `note.md (1)` for a created file, `note (1).md` for a rename) or fails, a provider may
//! change a name it does not accept (too long, a character it refuses), a rename may give the
//! document a new id, a rename may replace a file that took the name after the provider
//! picked it (`File.renameTo`), and nothing is atomic beyond one call.
//!
//! # What an implementation must give
//!
//! - **An `Err` from [`Documents::create`] or [`Documents::rename`] means nothing was created
//!   or moved.** A call that made the document but cannot return its row (the follow-up query
//!   for the name failed) deletes the document it made before answering, and a rename whose
//!   new row cannot be read is put back, because [`crate::SafVaultFs`] cannot undo what it
//!   never heard of. The Android implementation ([`crate::TreeDocuments`]) does both; only
//!   when that delete or put-back fails too does an `Err` leave something made or moved.
//! - **Error text is fixed words**, never a document name, id or URI: a note's name is a
//!   meeting's title. [`crate::SafVaultFs`] also replaces every provider error's text with its
//!   own words (keeping the kind), so a provider that breaks this leaks nothing through it.
//! - Kinds where they are known: `NotFound` for a missing document, `PermissionDenied` for a
//!   grant that is gone.

use std::io;

/// A document as the provider lists it (`DocumentsContract.Document` columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    /// `COLUMN_DOCUMENT_ID`.
    pub id: String,
    /// `COLUMN_DISPLAY_NAME`: the name in its folder.
    pub name: String,
    /// Whether `COLUMN_MIME_TYPE` is `MIME_TYPE_DIR`.
    pub is_dir: bool,
    /// `COLUMN_SIZE` in bytes; `None` when the provider does not say.
    pub size: Option<u64>,
    /// `COLUMN_LAST_MODIFIED` in Unix milliseconds by the provider's clock; `None` when the
    /// provider does not say.
    pub modified_ms: Option<i64>,
}

/// The document calls on one tree.
pub trait Documents {
    /// The tree's root document (`getTreeDocumentId`, then its row): the vault folder.
    ///
    /// # Errors
    /// The tree cannot be read (the grant is gone, the folder was deleted).
    fn root(&self) -> io::Result<Doc>;

    /// The documents in the folder `dir` (`buildChildDocumentsUriUsingTree`, one query).
    ///
    /// # Errors
    /// The folder cannot be listed.
    fn children(&self, dir: &str) -> io::Result<Vec<Doc>>;

    /// Creates a folder (`folder`) or an empty file named `name` in `dir`
    /// (`createDocument`, files as `application/octet-stream` so no extension is added) and
    /// returns its row: the name it got may differ from `name`.
    ///
    /// # Errors
    /// The provider refused (a provider may refuse a taken name instead of renaming); nothing
    /// was created.
    fn create(&self, dir: &str, name: &str, folder: bool) -> io::Result<Doc>;

    /// Renames `doc` within its folder (`renameDocument`) and returns its new row: the name
    /// it got may differ from `name`, and its id may change.
    ///
    /// # Errors
    /// The provider refused (a provider may refuse a taken name instead of renaming); nothing
    /// was moved.
    fn rename(&self, doc: &str, name: &str) -> io::Result<Doc>;

    /// Deletes `doc` (`deleteDocument`). A document that is already gone counts as deleted.
    ///
    /// # Errors
    /// The provider refused.
    fn delete(&self, doc: &str) -> io::Result<()>;

    /// The content of the file `doc` (`openInputStream`), at most `max` bytes when given.
    ///
    /// # Errors
    /// I/O errors.
    fn read(&self, doc: &str, max: Option<u64>) -> io::Result<Vec<u8>>;

    /// Writes `content` into the empty file `doc` (`openFileDescriptor` mode `"w"`) and syncs
    /// the descriptor before closing it.
    ///
    /// # Errors
    /// I/O errors, a sync failure included.
    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()>;
}
