//! [`TreeDocuments`]: the [`Documents`] of one tree over the provider's raw calls ([`Calls`],
//! one Kotlin `SafDocuments` function each, [`crate::bridge`]). Every rule the Android
//! implementation keeps lives here, as plain Rust tested on the host; the JNI side
//! (`android.rs`) only moves values and maps Java exceptions ([`exception_kind`]).
//!
//! The rules (the [`Documents`] contract):
//! - **A row** is [`bridge::COLUMNS`] strings: id and name are required; a size that is null or
//!   not a number is unknown; a last-modified time that is null, 0 or not a number is no time;
//!   a document is a folder exactly when its MIME type is [`bridge::MIME_DIR`].
//! - **Create** asks for the new document's row. If that query fails, the row is looked for
//!   in the folder's listing; if it is not there either, the document is deleted before the
//!   error (kind `Other`), so an `Err` means nothing was created. If that delete fails too, or
//!   succeeds only by a listing that already lacked the new document (a lagging listing proves
//!   nothing), the error is [`left_behind`]: an empty file or folder may stay. A file left at the name
//!   asked for is one of the export's temps or probes, which its stale-temp sweep removes; one
//!   the provider named otherwise, or a folder, stays.
//! - **Rename** reads the document's row first (its name), renames, then reads the row under
//!   the id the rename returned, so the answer carries the new id and name. If that last query
//!   fails, the document is renamed back to its old name, under that new id, and its row read
//!   again, before the error (kind `Other`), so an `Err` means nothing moved. If the rename
//!   back fails, or its row shows another name, the error is [`left_behind`]; if that row
//!   cannot be read either, the rename back's own answer stands.
//! - **A null answer** from create or rename is the provider refusing: nothing was made or
//!   moved.
//! - **Delete** succeeds when the provider says it deleted the document, or, after any other
//!   answer, when the folder's listing no longer holds it. Absence is never read from an
//!   error's kind: through a tree URI a missing document may raise `IllegalArgumentException`
//!   (`InvalidInput`) as well as `FileNotFoundException` (`NotFound`).
//! - **Read** asks for at most `max` bytes (all, up to `i32::MAX`, when none) and keeps at
//!   most `max` of what comes back.
//! - **Errors** are fixed words (kinds kept), never a name, id or URI.

use std::io;

use crate::bridge;
use crate::documents::{Doc, Documents, left_behind};

// Fixed words only: a document's name is a meeting's title.
const ROW_SHAPE: &str = "the document provider gave a row of the wrong shape";
const ROW_INCOMPLETE: &str = "the document provider gave a row without an id or a name";
const NO_ROW: &str = "no such document in the vault";
const MANY_ROWS: &str = "the document provider gave more than one row for a document";
const REFUSED: &str = "the document provider refused the call";
/// A create whose row could not be read back, and whose document was deleted (kind `Other`).
pub(crate) const MADE_UNREAD: &str = "the document provider made a document it could not read back";
/// A rename whose row could not be read back, and which was put back (kind `Other`).
pub(crate) const RENAMED_UNREAD: &str =
    "the document provider renamed a document it could not read back";
const TOO_LARGE: &str = "the content is too large for the document provider";

fn error(kind: io::ErrorKind, words: &'static str) -> io::Error {
    io::Error::new(kind, words)
}

fn refused() -> io::Error {
    io::Error::other(REFUSED)
}

/// The provider's raw calls on one tree: each is one function of the Kotlin `SafDocuments`
/// object ([`crate::bridge`]), with no rule of its own (the Android implementation is
/// `android::JniCalls`). Errors carry fixed words.
pub trait Calls {
    /// `treeDocumentId`: the tree's root document id.
    fn tree_document_id(&self) -> io::Result<String>;
    /// `query`: the cells of `doc`'s rows ([`bridge::COLUMNS`] per row).
    fn query(&self, doc: &str) -> io::Result<Vec<Option<String>>>;
    /// `children`: the cells of the rows of the folder `dir`.
    fn children(&self, dir: &str) -> io::Result<Vec<Option<String>>>;
    /// `create`: the new document's id, `None` when the provider made nothing.
    fn create(&self, dir: &str, mime: &str, name: &str) -> io::Result<Option<String>>;
    /// `rename`: the document's id after the rename, `None` when the provider moved nothing.
    fn rename(&self, doc: &str, name: &str) -> io::Result<Option<String>>;
    /// `delete`: whether the provider deleted it.
    fn delete(&self, doc: &str) -> io::Result<bool>;
    /// `read`: at most `max` bytes from the start of the file.
    fn read(&self, doc: &str, max: i32) -> io::Result<Vec<u8>>;
    /// `write`: `content` written into the empty file, synced and closed.
    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()>;
}

/// The documents of a row's cells ([`bridge::COLUMNS`] per row).
pub(crate) fn rows(cells: Vec<Option<String>>) -> io::Result<Vec<Doc>> {
    let width = bridge::COLUMNS.len();
    if !cells.len().is_multiple_of(width) {
        return Err(error(io::ErrorKind::InvalidData, ROW_SHAPE));
    }
    let mut cells = cells.into_iter();
    let mut docs = Vec::with_capacity(cells.len() / width);
    while let (Some(id), Some(name), Some(mime), Some(size), Some(modified)) = (
        cells.next(),
        cells.next(),
        cells.next(),
        cells.next(),
        cells.next(),
    ) {
        let (Some(id), Some(name)) = (id, name) else {
            return Err(error(io::ErrorKind::InvalidData, ROW_INCOMPLETE));
        };
        docs.push(Doc {
            id,
            name,
            is_dir: mime.as_deref() == Some(bridge::MIME_DIR),
            size: size.and_then(|s| s.parse().ok()),
            modified_ms: modified
                .and_then(|m| m.parse::<i64>().ok())
                .filter(|&m| m != 0),
        });
    }
    Ok(docs)
}

/// The one document a query of a single document gave.
pub(crate) fn one_row(cells: Vec<Option<String>>) -> io::Result<Doc> {
    let mut docs = rows(cells)?;
    match docs.len() {
        0 => Err(error(io::ErrorKind::NotFound, NO_ROW)),
        1 => Ok(docs.remove(0)),
        _ => Err(error(io::ErrorKind::InvalidData, MANY_ROWS)),
    }
}

/// The Java exception classes an error's kind is read from, checked in order: the first the
/// exception is an instance of gives the kind, anything else is `Other`. A subclass comes
/// before its superclass (`FileNotFoundException` before `IOException`).
pub const EXCEPTION_KINDS: [(&str, io::ErrorKind); 6] = [
    ("java/io/FileNotFoundException", io::ErrorKind::NotFound),
    (
        "java/lang/SecurityException",
        io::ErrorKind::PermissionDenied,
    ),
    (
        "java/lang/UnsupportedOperationException",
        io::ErrorKind::Unsupported,
    ),
    (
        "java/lang/IllegalArgumentException",
        io::ErrorKind::InvalidInput,
    ),
    ("java/lang/OutOfMemoryError", io::ErrorKind::OutOfMemory),
    ("java/io/IOException", io::ErrorKind::Other),
];

/// The kind of an error from a Java exception, by [`EXCEPTION_KINDS`]: `is_instance(class)`
/// says whether the exception is an instance of `class`.
pub fn exception_kind(mut is_instance: impl FnMut(&str) -> bool) -> io::ErrorKind {
    EXCEPTION_KINDS
        .iter()
        .find(|(class, _)| is_instance(class))
        .map_or(io::ErrorKind::Other, |&(_, kind)| kind)
}

/// The [`Documents`] of one tree over [`Calls`] (module docs: the rules).
pub struct TreeDocuments<C> {
    calls: C,
}

/// Leaves the calls out: on Android they hold the tree URI, which names the person's folder.
impl<C> std::fmt::Debug for TreeDocuments<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeDocuments").finish_non_exhaustive()
    }
}

impl<C: Calls> TreeDocuments<C> {
    /// The documents over `calls`.
    pub fn new(calls: C) -> Self {
        TreeDocuments { calls }
    }

    #[cfg(test)]
    pub(crate) fn calls(&self) -> &C {
        &self.calls
    }
}

/// How a delete succeeded.
enum Deleted {
    /// The provider said it deleted the document.
    ByProvider,
    /// The provider said something else, and the folder's listing no longer holds it.
    ByListing,
}

impl<C: Calls> TreeDocuments<C> {
    /// [`Documents::delete`], saying how it succeeded.
    fn delete_how(&self, dir: &str, doc: &str) -> io::Result<Deleted> {
        let e = match self.calls.delete(doc) {
            Ok(true) => return Ok(Deleted::ByProvider),
            Ok(false) => refused(),
            Err(e) => e,
        };
        // Already gone counts as deleted, when the folder's listing says so.
        match self.children(dir) {
            Ok(kids) if !kids.iter().any(|d| d.id == doc) => Ok(Deleted::ByListing),
            _ => Err(e),
        }
    }
}

impl<C: Calls> Documents for TreeDocuments<C> {
    fn root(&self) -> io::Result<Doc> {
        let id = self.calls.tree_document_id()?;
        one_row(self.calls.query(&id)?)
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Doc>> {
        rows(self.calls.children(dir)?)
    }

    fn create(&self, dir: &str, name: &str, folder: bool) -> io::Result<Doc> {
        let mime = if folder {
            bridge::MIME_DIR
        } else {
            bridge::MIME_FILE
        };
        let id = self.calls.create(dir, mime, name)?.ok_or_else(refused)?;
        if let Ok(doc) = self.calls.query(&id).and_then(one_row) {
            return Ok(doc);
        }
        // The folder's listing may still give the row.
        let listed_without = match self.children(dir) {
            Ok(kids) => match kids.into_iter().find(|d| d.id == id) {
                Some(doc) => return Ok(doc),
                None => true,
            },
            Err(_) => false,
        };
        // Not answered, so not kept: an `Err` means nothing was created. A listing that
        // already lacked the document it just made is lagging, so a delete it alone says
        // succeeded proves nothing.
        match self.delete_how(dir, &id) {
            Ok(Deleted::ByProvider) => Err(io::Error::other(MADE_UNREAD)),
            Ok(Deleted::ByListing) if !listed_without => Err(io::Error::other(MADE_UNREAD)),
            Ok(Deleted::ByListing) | Err(_) => Err(left_behind()),
        }
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Doc> {
        let before = one_row(self.calls.query(doc)?)?;
        let id = self.calls.rename(doc, name)?.ok_or_else(refused)?;
        if let Ok(after) = self.calls.query(&id).and_then(one_row) {
            return Ok(after);
        }
        // Not answered, so put back (the document now has the id the rename gave it): an
        // `Err` means nothing moved.
        match self.calls.rename(&id, &before.name) {
            // Back where it was only if it got its old name back; when even that row cannot
            // be read, the put-back's own answer stands.
            Ok(Some(back)) => match self.calls.query(&back).and_then(one_row) {
                Ok(d) if d.name != before.name => Err(left_behind()),
                Ok(_) | Err(_) => Err(io::Error::other(RENAMED_UNREAD)),
            },
            Ok(None) | Err(_) => Err(left_behind()),
        }
    }

    fn delete(&self, dir: &str, doc: &str) -> io::Result<()> {
        self.delete_how(dir, doc).map(|_| ())
    }

    fn read(&self, doc: &str, max: Option<u64>) -> io::Result<Vec<u8>> {
        let limit = max.map_or(i32::MAX, |m| i32::try_from(m).unwrap_or(i32::MAX));
        let mut content = self.calls.read(doc, limit)?;
        if let Some(m) = max.and_then(|m| usize::try_from(m).ok()) {
            content.truncate(m);
        }
        Ok(content)
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        if i32::try_from(content.len()).is_err() {
            return Err(error(io::ErrorKind::InvalidInput, TOO_LARGE));
        }
        self.calls.write(doc, content)
    }
}
