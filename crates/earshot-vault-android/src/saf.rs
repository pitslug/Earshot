//! [`SafVaultFs`]: the export's vault operations over [`Documents`].

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use earshot_store::{VaultEntry, VaultFs, VaultStat};

use crate::documents::{Doc, Documents, is_left_behind, left_behind};

/// The suffix of the name an old note is renamed aside to during [`VaultFs::replace`]
/// (`.<note>.<pid>-<n>.earshot-old`): not the export's temp suffix, so the temp sweep never
/// removes it.
pub const ASIDE_SUFFIX: &str = ".earshot-old";

/// The export's temp suffix (`.<name>.<pid>-<n>.earshot-tmp`): a temp is never a note to
/// recover.
const TEMP_SUFFIX: &str = ".earshot-tmp";

/// How many aside names are tried before giving up.
const NAME_ATTEMPTS: usize = 16;

/// The `<n>` of aside names, unique in this process.
static NEXT_NAME: AtomicU64 = AtomicU64::new(0);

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
const PROVIDER: &str = "the document provider refused the call";

fn error(kind: io::ErrorKind, words: &'static str) -> io::Error {
    io::Error::new(kind, words)
}

fn exists() -> io::Error {
    error(io::ErrorKind::AlreadyExists, TAKEN)
}

fn not_found() -> io::Error {
    error(io::ErrorKind::NotFound, NO_DOCUMENT)
}

/// A provider's error with its text replaced by fixed words (its kind kept, and whether it
/// may have left something behind).
fn fixed(e: io::Error) -> io::Error {
    if is_left_behind(&e) {
        return left_behind();
    }
    error(e.kind(), PROVIDER)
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

/// Whether `name` is an aside copy of the note `note`: exactly
/// `.<note>.<digits>-<digits>.earshot-old`, as [`VaultFs::replace`] names one (so the aside
/// of `A.md.B.md` is never taken for one of `A.md`).
fn is_aside_of(name: &str, note: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix('.')
        .and_then(|n| n.strip_prefix(note))
        .and_then(|n| n.strip_prefix('.'))
        .and_then(|n| n.strip_suffix(ASIDE_SUFFIX))
    else {
        return false;
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    stamp
        .split_once('-')
        .is_some_and(|(pid, n)| digits(pid) && digits(n))
}

/// What a name in a folder refers to.
enum Found {
    None,
    One(Doc),
    /// Two or more documents have the name (exactly, or with no exact one, ignoring case).
    Many,
}

/// The document `name` refers to among `kids`: the one with exactly that name, else the one
/// with it in another letter case (storage that ignores case finds it by either spelling).
fn lookup(kids: &[Doc], name: &str) -> Found {
    let one_of =
        |mut it: std::iter::Peekable<std::vec::IntoIter<&Doc>>| match (it.next(), it.peek()) {
            (None, _) => Found::None,
            (Some(d), None) => Found::One(d.clone()),
            (Some(_), Some(_)) => Found::Many,
        };
    let exact: Vec<&Doc> = kids.iter().filter(|d| d.name == name).collect();
    if !exact.is_empty() {
        return one_of(exact.into_iter().peekable());
    }
    let folded: Vec<&Doc> = kids.iter().filter(|d| same_name(&d.name, name)).collect();
    one_of(folded.into_iter().peekable())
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

    // The provider's calls with their errors' text replaced (`fixed`).

    fn p_root(&self) -> io::Result<Doc> {
        self.docs.root().map_err(fixed)
    }

    fn p_children(&self, dir: &str) -> io::Result<Vec<Doc>> {
        self.docs.children(dir).map_err(fixed)
    }

    fn p_create(&self, dir: &str, name: &str, folder: bool) -> io::Result<Doc> {
        self.docs.create(dir, name, folder).map_err(fixed)
    }

    fn p_rename(&self, doc: &str, name: &str) -> io::Result<Doc> {
        self.docs.rename(doc, name).map_err(fixed)
    }

    fn p_delete(&self, dir: &str, doc: &str) -> io::Result<()> {
        self.docs.delete(dir, doc).map_err(fixed)
    }

    fn p_read(&self, doc: &str, max: Option<u64>) -> io::Result<Vec<u8>> {
        self.docs.read(doc, max).map_err(fixed)
    }

    fn p_write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        self.docs.write(doc, content).map_err(fixed)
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

    /// The one document `name` refers to in `dir` ([`lookup`]).
    fn child(&self, dir: &Doc, name: &str) -> io::Result<Doc> {
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        match lookup(&self.p_children(&dir.id)?, name) {
            Found::One(d) => Ok(d),
            Found::None => Err(not_found()),
            Found::Many => Err(io::Error::other(SHARED_NAME)),
        }
    }

    /// The document at `names` below the root.
    fn walk(&self, names: &[&str]) -> io::Result<Doc> {
        let mut doc = self.p_root()?;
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
            .p_children(&dir.id)?
            .iter()
            .any(|d| same_name(&d.name, name)))
    }

    /// Why a create or rename to `name` in `dir` did not land there: the name is taken
    /// (`AlreadyExists`; also when the folder cannot be listed to tell) or the provider
    /// changed it (`InvalidInput`).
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
        let doc = match self.p_create(&dir.id, name, folder) {
            Ok(d) => d,
            // Something may have been made: never `AlreadyExists`.
            Err(e) if is_left_behind(&e) => return Err(e),
            // An error means nothing was created (`Documents` contract); a provider that
            // refuses a taken name says so with an error.
            Err(e) => return Err(if self.taken(dir, name)? { exists() } else { e }),
        };
        if doc.name == name {
            return Ok(doc);
        }
        // Made at another name: ours, so removed before answering.
        if self.p_delete(&dir.id, &doc.id).is_err() {
            return Err(io::Error::other(NOT_REMOVED));
        }
        Err(self.not_landed(dir, name))
    }

    /// Renames the export's own `doc` back to `name` after a rename that did not land; if it
    /// cannot go back exactly it is deleted (it is the export's own temp, never a note). If
    /// that delete fails too, the copy stays at the name it landed at (crate docs).
    fn put_back(&self, dir: &Doc, doc: &Doc, name: &str) {
        match self.p_rename(&doc.id, name) {
            Ok(d) if d.name == name => {}
            Ok(d) => {
                let _ = self.p_delete(&dir.id, &d.id);
            }
            Err(_) => {
                let _ = self.p_delete(&dir.id, &doc.id);
            }
        }
    }

    /// Renames the old note `aside` back to `name` after a replace that did not complete. It
    /// is kept whatever name it lands at (beside a newcomer it gets `name (1)`), and stays
    /// at its aside name if the rename fails: a note is never deleted here.
    fn restore(&self, aside: &Doc, name: &str) {
        let _ = self.p_rename(&aside.id, name);
    }

    /// A free name `.<base>.<pid>-<n><suffix>` in `dir`.
    fn free_name(&self, dir: &Doc, base: &str, suffix: &str) -> io::Result<String> {
        for _ in 0..NAME_ATTEMPTS {
            let n = NEXT_NAME.fetch_add(1, Ordering::Relaxed);
            let name = format!(".{base}.{}-{n}{suffix}", std::process::id());
            if !self.taken(dir, &name)? {
                return Ok(name);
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

/// The stat of a document.
fn stat_of(doc: &Doc) -> VaultStat {
    VaultStat {
        len: doc.size.unwrap_or(0),
        modified: time_of(doc.modified_ms)
            .ok_or_else(|| error(io::ErrorKind::Unsupported, NO_TIME)),
        is_dir: doc.is_dir,
    }
}

impl<D: Documents> VaultFs for SafVaultFs<D> {
    /// Changes nothing. A name two documents share is something (so the export's free-name
    /// search moves on) with no usable time, and cannot be read.
    fn stat(&self, path: &Path) -> io::Result<VaultStat> {
        let names = self.names(path)?;
        let Some((name, parents)) = names.split_last() else {
            return Ok(stat_of(&self.p_root()?));
        };
        let dir = self.walk(parents)?;
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        match lookup(&self.p_children(&dir.id)?, name) {
            Found::One(d) => Ok(stat_of(&d)),
            Found::None => Err(not_found()),
            Found::Many => Ok(VaultStat {
                len: 0,
                modified: Err(io::Error::other(SHARED_NAME)),
                is_dir: false,
            }),
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.p_read(&self.file(path)?.id, None)
    }

    fn read_head(&self, path: &Path, max: u64) -> io::Result<Vec<u8>> {
        self.p_read(&self.file(path)?.id, Some(max))
    }

    fn list(&self, dir: &Path, keep: &dyn Fn(&OsStr) -> bool) -> io::Result<Vec<VaultEntry>> {
        let dir = self.doc(dir)?;
        if !dir.is_dir {
            return Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER));
        }
        Ok(self
            .p_children(&dir.id)?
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
        let mut doc = self.p_root()?;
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
        if let Err(e) = self.p_write(&doc.id, content) {
            let _ = self.p_delete(&dir.id, &doc.id);
            return Err(e);
        }
        Ok(())
    }

    fn probe(&self, path: &Path) -> io::Result<SystemTime> {
        let (dir, name) = self.parent_and_name(path)?;
        let doc = self.create_new(&dir, name, false)?;
        // Removed whatever happens next (a probe left behind is named like a temp: swept).
        let _ = self.p_delete(&dir.id, &doc.id);
        time_of(doc.modified_ms).ok_or_else(|| error(io::ErrorKind::Unsupported, NO_TIME))
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (dir, from_name, to_name) = self.one_folder(from, to)?;
        let doc = self.child(&dir, from_name)?;
        if self.taken(&dir, to_name)? {
            return Err(exists());
        }
        // The accepted window (crate docs): a file that takes `to_name` after the provider
        // picked the name may be replaced by this rename.
        match self.p_rename(&doc.id, to_name) {
            Ok(d) if d.name == to_name => Ok(()),
            Ok(d) => {
                self.put_back(&dir, &d, from_name);
                Err(self.not_landed(&dir, to_name))
            }
            // Something may have moved: never `AlreadyExists`.
            Err(e) if is_left_behind(&e) => Err(e),
            // An error means nothing moved (`Documents` contract).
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
        let aside_name = self.free_name(&dir, to_name, ASIDE_SUFFIX)?;
        let aside = match self.p_rename(&old.id, &aside_name)? {
            d if d.name == aside_name => d,
            d => {
                self.restore(&d, to_name);
                return Err(io::Error::other(ASIDE_FAILED));
            }
        };
        match self.p_rename(&new.id, to_name) {
            Ok(d) if d.name == to_name => {
                // A copy a failed delete leaves keeps its aside name: hidden, never swept by
                // the temp sweep, deleted by the next export's `recover_note`.
                let _ = self.p_delete(&dir.id, &aside.id);
                Ok(())
            }
            Ok(d) => {
                self.put_back(&dir, &d, from_name);
                self.restore(&aside, to_name);
                Err(self.not_landed(&dir, to_name))
            }
            // The new note may sit at the name: the old one stays aside (hidden), where the
            // next export's `recover_note` deletes it beside this meeting's note or puts it
            // back when the name is free. Never `AlreadyExists`.
            Err(e) if is_left_behind(&e) => Err(e),
            Err(e) => {
                let taken = self.taken(&dir, to_name).unwrap_or(false);
                self.restore(&aside, to_name);
                Err(if taken { exists() } else { e })
            }
        }
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let (dir, name) = self.parent_and_name(path)?;
        let doc = self.child(&dir, name)?;
        if doc.is_dir {
            return Err(io::Error::other(IS_A_FOLDER));
        }
        self.p_delete(&dir.id, &doc.id)
    }

    /// The old note of a replace that did not finish sits at its aside name
    /// (`.<note>.<pid>-<n>.earshot-old`): after a crash between or after the two renames,
    /// and also, with no crash, after a second rename that failed and a restore that failed
    /// too (`replace` then answers with an error and the old note stays aside). Called by the
    /// export under this meeting's lease on the note's own path. The lease covers this
    /// meeting only, so only aside copies `ours` accepts (they hold this meeting's note) are
    /// touched:
    ///
    /// - a note at the name that is not this meeting's (another meeting's note, or a name two
    ///   documents share): nothing is touched, as that meeting's export may be replacing it;
    /// - this meeting's note at the name: each of its aside copies is a leftover of a replace
    ///   whose new note is in place, and is deleted;
    /// - no note at the name: the newest of its aside copies is renamed back. The others are
    ///   deleted only when that copy has a time and it is strictly later than each other's;
    ///   with a time missing or tied, every copy is kept (a later export finds the note in
    ///   place and deletes them then). If the rename lands elsewhere, every copy is kept.
    ///
    /// If something else took the name after a crash between the renames, the old copy stays
    /// aside, untouched; the export writes this meeting's note afresh at a free name. Nothing
    /// is created (no probe, no clock); a delete that fails leaves the copy for the next
    /// export.
    fn recover_note(&self, path: &Path, ours: &dyn Fn(&Path) -> bool) -> io::Result<()> {
        let (dir, name) = match self.parent_and_name(path) {
            Ok(found) => found,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        // A temp or an aside copy is never a note to recover.
        if name.ends_with(ASIDE_SUFFIX) || name.ends_with(TEMP_SUFFIX) {
            return Ok(());
        }
        let kids = self.p_children(&dir.id)?;
        let note_here = match lookup(&kids, name) {
            Found::None => false,
            Found::One(_) if ours(path) => true,
            // Another meeting's note, or a shared name: not this lease's to touch.
            Found::One(_) | Found::Many => return Ok(()),
        };
        let asides: Vec<&Doc> = kids
            .iter()
            .filter(|d| is_aside_of(&d.name, name) && ours(&path.with_file_name(&d.name)))
            .collect();
        if note_here {
            for a in asides {
                let _ = self.p_delete(&dir.id, &a.id);
            }
            return Ok(());
        }
        let Some(pick) = asides
            .iter()
            .max_by(|a, b| {
                time_of(a.modified_ms)
                    .cmp(&time_of(b.modified_ms))
                    .then_with(|| a.name.cmp(&b.name))
            })
            .copied()
        else {
            return Ok(());
        };
        let pick_time = time_of(pick.modified_ms);
        let clearly_newest = pick_time.is_some()
            && asides
                .iter()
                .filter(|d| d.id != pick.id)
                .all(|d| time_of(d.modified_ms) < pick_time);
        match self.p_rename(&pick.id, name) {
            Ok(d) if d.name == name => {}
            // Kept wherever it landed, and every other copy kept with it.
            _ => return Ok(()),
        }
        if clearly_newest {
            for a in asides.iter().filter(|d| d.id != pick.id) {
                let _ = self.p_delete(&dir.id, &a.id);
            }
        }
        Ok(())
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        // A rename is committed by the provider; there is no folder to sync.
        match self.doc(dir)? {
            d if d.is_dir => Ok(()),
            _ => Err(error(io::ErrorKind::NotFound, NOT_A_FOLDER)),
        }
    }
}
