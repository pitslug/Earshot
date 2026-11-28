//! [`SafVaultFs`]: the export's vault operations over [`Documents`].

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use earshot_store::{VaultEntry, VaultFs, VaultStat};

use crate::documents::{Doc, Documents};

/// The suffix of the name an old note is renamed aside to during [`VaultFs::replace`]
/// (`.<note>.<pid>-<n>.earshot-old`): not the export's temp suffix, so it is never swept.
pub const ASIDE_SUFFIX: &str = ".earshot-old";

/// How many aside names [`VaultFs::replace`] tries before giving up.
const ASIDE_ATTEMPTS: usize = 16;

/// The `<n>` of aside names, unique in this process.
static NEXT_ASIDE: AtomicU64 = AtomicU64::new(0);

// Fixed words only: a document's name is a meeting's title.
const OUTSIDE: &str = "the path is not inside the vault";
const NOT_A_NAME: &str = "the path holds something other than plain names";
const NOT_A_FILE: &str = "the vault itself is not a file";
const NO_DOCUMENT: &str = "no such document in the vault";
const NOT_A_FOLDER: &str = "a folder in the path is a file";
const IS_A_FOLDER: &str = "the document is a folder";
const SHARED_NAME: &str = "two documents in the folder share the name";
const TAKEN: &str = "the name is taken";
const NAME_CHANGED: &str = "the document provider does not accept the name";
const NOT_REMOVED: &str = "a document made at another name could not be removed";
const OTHER_FOLDER: &str = "source and target are in different folders";
const NO_TIME: &str = "the document provider gives no modification time";
const ASIDE_FAILED: &str = "the old note could not be moved aside";

fn error(kind: io::ErrorKind, words: &'static str) -> io::Error {
    io::Error::new(kind, words)
}

fn exists() -> io::Error {
    error(io::ErrorKind::AlreadyExists, TAKEN)
}

fn not_found() -> io::Error {
    error(io::ErrorKind::NotFound, NO_DOCUMENT)
}

/// A provider time (Unix ms) as a [`SystemTime`]; 0 and below count as unknown (providers
/// that do not track a time often say 0 rather than null).
fn time_of(ms: Option<i64>) -> Option<SystemTime> {
    let ms = u64::try_from(ms?).ok().filter(|&m| m > 0)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

/// Whether `a` and `b` are one name on storage that ignores case.
fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// The export's [`VaultFs`] over the documents of one tree (crate docs: which guarantee is
/// kept how).
///
/// Paths are the export's own: `root` (any path the caller picks to stand for the tree) joined
/// with names; a path outside `root`, or with a component other than a plain name, is
/// `InvalidInput`.
#[derive(Debug)]
pub struct SafVaultFs<D> {
    root: PathBuf,
    docs: D,
}

impl<D: Documents> SafVaultFs<D> {
    /// The vault at the tree `docs`, named `root` in the export's paths.
    pub fn new(root: impl Into<PathBuf>, docs: D) -> Self {
        SafVaultFs {
            root: root.into(),
            docs,
        }
    }

    /// The path standing for the tree's root folder.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The provider's calls.
    #[must_use]
    pub fn documents(&self) -> &D {
        &self.docs
    }

    /// The names below the root that `path` holds.
    fn names<'p>(&self, path: &'p Path) -> io::Result<Vec<&'p str>> {
        let rest = path
            .strip_prefix(&self.root)
            .map_err(|_| error(io::ErrorKind::InvalidInput, OUTSIDE))?;
        rest.components()
            .map(|c| match c {
                Component::Normal(n) => n
                    .to_str()
                    .ok_or_else(|| error(io::ErrorKind::InvalidInput, NOT_A_NAME)),
                _ => Err(error(io::ErrorKind::InvalidInput, NOT_A_NAME)),
            })
            .collect()
    }

    /// The one document named exactly `name` in `dir`.
    fn child(&self, dir: &Doc, name: &str) -> io::Result<Doc> {
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        let mut found = self
            .docs
            .children(&dir.id)?
            .into_iter()
            .filter(|d| d.name == name);
        match (found.next(), found.next()) {
            (Some(d), None) => Ok(d),
            (None, _) => Err(not_found()),
            (Some(_), Some(_)) => Err(io::Error::other(SHARED_NAME)),
        }
    }

    /// The document at `names` below the root.
    fn walk(&self, names: &[&str]) -> io::Result<Doc> {
        let mut doc = self.docs.root()?;
        for name in names {
            doc = self.child(&doc, name)?;
        }
        Ok(doc)
    }

    /// The document at `path`.
    fn doc(&self, path: &Path) -> io::Result<Doc> {
        self.walk(&self.names(path)?)
    }

    /// The file at `path` (a folder is refused).
    fn file(&self, path: &Path) -> io::Result<Doc> {
        let doc = self.doc(path)?;
        if doc.is_dir {
            return Err(io::Error::other(IS_A_FOLDER));
        }
        Ok(doc)
    }

    /// The folder holding `path` and the last name of `path`.
    fn parent_and_name<'p>(&self, path: &'p Path) -> io::Result<(Doc, &'p str)> {
        let names = self.names(path)?;
        let (name, parents) = names
            .split_last()
            .ok_or_else(|| error(io::ErrorKind::InvalidInput, NOT_A_FILE))?;
        let dir = self.walk(parents)?;
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        Ok((dir, name))
    }

    /// Whether any document in `dir` has `name`, in any letter case.
    fn taken(&self, dir: &Doc, name: &str) -> io::Result<bool> {
        Ok(self
            .docs
            .children(&dir.id)?
            .iter()
            .any(|d| same_name(&d.name, name)))
    }

    /// Why a create or rename to `name` in `dir` did not land there: the name is taken
    /// (`AlreadyExists`) or the provider changed it (`InvalidInput`).
    fn not_landed(&self, dir: &Doc, name: &str) -> io::Error {
        if self.taken(dir, name).unwrap_or(true) {
            exists()
        } else {
            error(io::ErrorKind::InvalidInput, NAME_CHANGED)
        }
    }

    /// Creates `name` in `dir` exclusively: `AlreadyExists` only when nothing was created.
    fn create_new(&self, dir: &Doc, name: &str, folder: bool) -> io::Result<Doc> {
        if self.taken(dir, name)? {
            return Err(exists());
        }
        let doc = match self.docs.create(&dir.id, name, folder) {
            Ok(d) => d,
            // A provider that refuses a taken name instead of renaming created nothing.
            Err(e) => return Err(if self.taken(dir, name)? { exists() } else { e }),
        };
        if doc.name == name {
            return Ok(doc);
        }
        // Made at another name: ours, so removed before answering.
        if self.docs.delete(&doc.id).is_err() {
            return Err(io::Error::other(NOT_REMOVED));
        }
        Err(self.not_landed(dir, name))
    }

    /// Renames the export's own `doc` back to `name` after a rename that did not land; if it
    /// cannot go back exactly, it is deleted (it is the export's own temp, never a note).
    fn put_back(&self, doc: &Doc, name: &str) {
        match self.docs.rename(&doc.id, name) {
            Ok(d) if d.name == name => {}
            Ok(d) => {
                let _ = self.docs.delete(&d.id);
            }
            Err(_) => {
                let _ = self.docs.delete(&doc.id);
            }
        }
    }

    /// Renames the old note `aside` back to `name` after a replace that did not complete. It
    /// is kept whatever name it lands at (beside a newcomer it gets `name (1)`), and stays
    /// at its aside name if the rename fails: a note is never deleted here.
    fn restore(&self, aside: &Doc, name: &str) {
        let _ = self.docs.rename(&aside.id, name);
    }

    /// A free aside name for the note `name` in `dir`.
    fn aside_name(&self, dir: &Doc, name: &str) -> io::Result<String> {
        for _ in 0..ASIDE_ATTEMPTS {
            let n = NEXT_ASIDE.fetch_add(1, Ordering::Relaxed);
            let aside = format!(".{name}.{}-{n}{ASIDE_SUFFIX}", std::process::id());
            if !self.taken(dir, &aside)? {
                return Ok(aside);
            }
        }
        Err(io::Error::other(ASIDE_FAILED))
    }

    /// The folder of `from` and `to` (one folder) with their names.
    fn one_folder<'p>(&self, from: &'p Path, to: &'p Path) -> io::Result<(Doc, &'p str, &'p str)> {
        let (from_dir, from_name) = self.parent_and_name(from)?;
        let (to_dir, to_name) = self.parent_and_name(to)?;
        if from_dir.id != to_dir.id {
            return Err(error(io::ErrorKind::Unsupported, OTHER_FOLDER));
        }
        Ok((from_dir, from_name, to_name))
    }
}

impl<D: Documents> VaultFs for SafVaultFs<D> {
    fn stat(&self, path: &Path) -> io::Result<VaultStat> {
        let doc = self.doc(path)?;
        Ok(VaultStat {
            len: doc.size.unwrap_or(0),
            modified: time_of(doc.modified_ms)
                .ok_or_else(|| error(io::ErrorKind::Unsupported, NO_TIME)),
            is_dir: doc.is_dir,
        })
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.docs.read(&self.file(path)?.id, None)
    }

    fn read_head(&self, path: &Path, max: u64) -> io::Result<Vec<u8>> {
        self.docs.read(&self.file(path)?.id, Some(max))
    }

    fn list(&self, dir: &Path, keep: &dyn Fn(&OsStr) -> bool) -> io::Result<Vec<VaultEntry>> {
        let dir = self.doc(dir)?;
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        Ok(self
            .docs
            .children(&dir.id)?
            .into_iter()
            .filter(|d| keep(OsStr::new(&d.name)))
            .map(|d| VaultEntry {
                modified: time_of(d.modified_ms),
                name: d.name.into(),
            })
            .collect())
    }

    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        let names = self.names(dir)?;
        let mut doc = self.docs.root()?;
        for name in names {
            doc = match self.child(&doc, name) {
                Ok(d) if d.is_dir => d,
                Ok(_) => return Err(error(io::ErrorKind::AlreadyExists, NOT_A_FOLDER)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    match self.create_new(&doc, name, true) {
                        Ok(d) => d,
                        // Made by someone else meanwhile: theirs is used.
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            match self.child(&doc, name) {
                                Ok(d) if d.is_dir => d,
                                _ => return Err(e),
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            };
        }
        Ok(())
    }

    fn write_new(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        let (dir, name) = self.parent_and_name(path)?;
        let doc = self.create_new(&dir, name, false)?;
        if let Err(e) = self.docs.write(&doc.id, content) {
            let _ = self.docs.delete(&doc.id);
            return Err(e);
        }
        Ok(())
    }

    fn probe(&self, path: &Path) -> io::Result<SystemTime> {
        let (dir, name) = self.parent_and_name(path)?;
        let doc = self.create_new(&dir, name, false)?;
        // Removed whatever happens next (a probe left behind is named like a temp: swept).
        let _ = self.docs.delete(&doc.id);
        time_of(doc.modified_ms).ok_or_else(|| error(io::ErrorKind::Unsupported, NO_TIME))
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (dir, from_name, to_name) = self.one_folder(from, to)?;
        let doc = self.child(&dir, from_name)?;
        if self.taken(&dir, to_name)? {
            return Err(exists());
        }
        match self.docs.rename(&doc.id, to_name) {
            Ok(d) if d.name == to_name => Ok(()),
            Ok(d) => {
                self.put_back(&d, from_name);
                Err(self.not_landed(&dir, to_name))
            }
            // A provider that refuses a taken name instead of renaming moved nothing.
            Err(e) => Err(if self.taken(&dir, to_name)? {
                exists()
            } else {
                e
            }),
        }
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (dir, from_name, to_name) = self.one_folder(from, to)?;
        let new = self.child(&dir, from_name)?;
        let old = self.child(&dir, to_name)?;
        let aside_name = self.aside_name(&dir, to_name)?;
        let aside = match self.docs.rename(&old.id, &aside_name)? {
            d if d.name == aside_name => d,
            d => {
                self.restore(&d, to_name);
                return Err(io::Error::other(ASIDE_FAILED));
            }
        };
        match self.docs.rename(&new.id, to_name) {
            Ok(d) if d.name == to_name => {
                // A copy left by a failed delete keeps its aside name: hidden, never swept.
                let _ = self.docs.delete(&aside.id);
                Ok(())
            }
            Ok(d) => {
                self.put_back(&d, from_name);
                self.restore(&aside, to_name);
                Err(self.not_landed(&dir, to_name))
            }
            Err(e) => {
                let taken = self.taken(&dir, to_name).unwrap_or(false);
                self.restore(&aside, to_name);
                Err(if taken { exists() } else { e })
            }
        }
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.docs.delete(&self.file(path)?.id)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        // A rename is committed by the provider; there is no folder to sync.
        match self.doc(dir)? {
            d if d.is_dir => Ok(()),
            _ => Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER)),
        }
    }
}
