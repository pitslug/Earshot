//! The file operations the export writer needs from a vault ([`VaultFs`], T10.5a), and
//! their implementation over the local file system ([`StdVaultFs`]).
//!
//! The export (`crate::export`) reaches the vault only through this trait, so a backend
//! that is not a plain file system (Android's Storage Access Framework, T10.5) can stand in
//! for it. Paths are the export's own: the vault path the caller passed, joined with
//! vault-relative components; a backend that has no file system paths treats the vault path
//! as an opaque root and the rest as names below it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::time::SystemTime;

/// Size, modification time and kind of a vault entry ([`VaultFs::stat`]).
#[derive(Debug)]
pub struct VaultStat {
    /// Length in bytes.
    pub len: u64,
    /// Modification time, or the error reading it gave (kept whole, so a caller that needs
    /// the time fails with the platform's own error).
    pub modified: io::Result<SystemTime>,
    /// Whether the entry is a folder.
    pub is_dir: bool,
}

/// One entry of a folder listing ([`VaultFs::list`]).
#[derive(Debug, Clone)]
pub struct VaultEntry {
    /// The entry's name in its folder.
    pub name: OsString,
    /// Its modification time as the listing reports it (symbolic links not followed);
    /// `None` when it cannot be read.
    pub modified: Option<SystemTime>,
}

/// The vault operations the export uses, and nothing else.
///
/// # Which operation carries which export invariant
///
/// The export's rules (module docs of `crate::export`, and the export bullets of
/// AGENTS.md section 11) rest on these operations. A backend that cannot give an
/// operation's guarantee says so, and the export rule built on it does not hold there:
///
/// - **Never a second note, never replacing a file that is not this meeting's note**
///   (create and recreate): [`VaultFs::rename_noreplace`]. The existence check and the move
///   must be one atomic step that fails with [`io::ErrorKind::AlreadyExists`] when anything
///   is at the target, so a note Obsidian or a sync client creates at that moment is never
///   overwritten, and a create that meets this meeting's own note stops (`ConcurrentEdit`)
///   instead of writing a second note.
/// - **An update replaces the note only after the stamp and bytes re-check**: the re-check
///   is [`VaultFs::stat`] (length and modification time) plus [`VaultFs::read`] (the bytes),
///   both in the export; the replace is [`VaultFs::replace`], which must swap the whole file
///   in one step (a reader sees the old note or the new one, never a mix). Between the
///   re-check and the replace nothing is guarded: this window is accepted on every backend.
///   The stamp check relies on `stat` changing when the file is edited; the bytes check
///   catches a same-length edit inside the time stamp's resolution.
/// - **An export reads exactly one existing file, the target's `earshot_id`**:
///   [`VaultFs::read_head`] (the first 64 KiB of one file). The vault is never searched, so
///   [`VaultFs::list`] is used for temp sweeping only, and asks for temp-named entries only
///   (a backend never has to report the time of anything else).
/// - **Free names (`<stem> (n).md`), "moved or deleted" and "is something at the recorded
///   path"**: [`VaultFs::stat`] (an entry exists when `stat` succeeds). A race with a file
///   appearing afterwards is caught by `rename_noreplace`, not by `stat`.
/// - **Two exports never truncate or delete each other's temp; a taken temp or probe name is
///   skipped, never removed**: [`VaultFs::write_new`] and [`VaultFs::probe`] create
///   exclusively and answer [`io::ErrorKind::AlreadyExists`] only when the name was taken
///   and nothing was created. A backend that breaks this (creates, then answers
///   `AlreadyExists`) never makes the export remove a file it did not create, but it leaks:
///   each note write leaves up to `TEMP_ATTEMPTS` (16) temps and then fails with that error,
///   and a broken `probe` leaves up to 16 probes per folder clock read. The leaked files are
///   named like temps, so a later export sweeps them once they are stale.
/// - **Only a file this export created is removed** (its own temp on every early return, a
///   stale temp by the sweep): [`VaultFs::remove`], called only on names the export created
///   or judged stale. A failed `write_new` leaves nothing behind (the backend removes what it
///   created).
/// - **A temp is durable before it becomes the note**: [`VaultFs::write_new`] makes the
///   written bytes durable before it returns; **a rename is durable**:
///   [`VaultFs::sync_dir`] after every rename into place.
/// - **Staleness of leftover temps is judged by the folder's own clock, never the local
///   clock; no clock, no cleaning**: [`VaultFs::probe`] (the modification time the folder's
///   storage gives a file it creates now) against [`VaultEntry::modified`] from
///   [`VaultFs::list`], both by the same storage. Probes are named like temps, so a probe
///   left by a crash is swept too.
/// - **The vault exists, is a folder and is writable** (`validate_vault`): [`VaultFs::stat`]
///   (`is_dir`) and [`VaultFs::probe`].
/// - **The note's folder exists before its temp is written**: [`VaultFs::create_dir_all`].
/// - **A note left half replaced by a crash is put back before the export looks at it**
///   (a backend whose `replace` is not one step, such as Android's documents):
///   [`VaultFs::recover_note`], called once per export under the meeting's lease, on the one
///   path the export is about to treat as this meeting's note (the recorded path, or the
///   render's path when there is no record), before anything stats or reads it. The lease
///   covers only this meeting, so the backend restores or deletes only copies that hold this
///   meeting's note (the export's `ours` test, which reads their head through
///   [`VaultFs::read_head`]: besides the target, these copies are the only files an export
///   reads), and touches nothing beside a note that is not this meeting's. Every other
///   operation, `stat` and `read` included, changes nothing. A backend whose `replace` is
///   atomic has nothing to recover.
///
/// The store-side rules (the export lease, the claim, the record written before a create's
/// rename, the meeting check in the record's transaction, `ExportDb::with_store`) are not
/// vault operations and hold on every backend.
pub trait VaultFs {
    /// Size, modification time and kind of `path` (following links). An error means
    /// nothing usable is there.
    ///
    /// # Errors
    /// The platform's error (not found included).
    fn stat(&self, path: &Path) -> io::Result<VaultStat>;

    /// The whole content of the file at `path`.
    ///
    /// # Errors
    /// I/O errors.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// At most the first `max` bytes of the file at `path`.
    ///
    /// # Errors
    /// I/O errors.
    fn read_head(&self, path: &Path, max: u64) -> io::Result<Vec<u8>>;

    /// The entries of the folder `dir` whose name `keep` accepts, each with its
    /// modification time; entries that cannot be read are left out. `keep` is asked before
    /// any time is read, so only the entries the caller wants are looked at (the export asks
    /// for temp-named entries only).
    ///
    /// # Errors
    /// The folder cannot be listed.
    fn list(&self, dir: &Path, keep: &dyn Fn(&OsStr) -> bool) -> io::Result<Vec<VaultEntry>>;

    /// Creates the folder `dir` and any missing parents.
    ///
    /// # Errors
    /// I/O errors.
    fn create_dir_all(&self, dir: &Path) -> io::Result<()>;

    /// Creates the file `path` exclusively, writes `content` and makes it durable.
    ///
    /// # Errors
    /// [`io::ErrorKind::AlreadyExists`] only when something already has the name (nothing
    /// was created or changed); any other error after the file was created removes it first.
    fn write_new(&self, path: &Path, content: &[u8]) -> io::Result<()>;

    /// Creates the empty file `path` exclusively, reads the modification time the storage
    /// gave it, and removes it again: the folder's own clock.
    ///
    /// # Errors
    /// [`io::ErrorKind::AlreadyExists`] only when something already has the name (nothing
    /// was created); otherwise the create error or the time's read error (the probe is
    /// removed either way once created).
    fn probe(&self, path: &Path) -> io::Result<SystemTime>;

    /// Moves `from` to `to` in one atomic step that never replaces anything at `to`.
    ///
    /// # Errors
    /// [`io::ErrorKind::AlreadyExists`] when `to` exists; other I/O errors.
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Moves `from` over the existing file `to` in one step (the export calls it only after
    /// its stamp and bytes re-check).
    ///
    /// # Errors
    /// I/O errors.
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Removes the file `path`.
    ///
    /// # Errors
    /// I/O errors.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Makes a rename inside `dir` durable where the storage needs it.
    ///
    /// # Errors
    /// I/O errors.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;

    /// Puts back the note at `path` if a [`VaultFs::replace`] of it was stopped part way
    /// (only a backend whose replace takes more than one step can leave one), and removes what
    /// such a replace left beside a live note. `ours(p)` says whether the file at `p` holds
    /// this meeting's note: only copies it accepts are restored or deleted, and nothing is
    /// touched beside a note at `path` that it refuses (another meeting's export owns that
    /// note and may be replacing it). The export calls it under the meeting's lease, before it
    /// looks at `path`; nothing else does. A missing folder is nothing to recover.
    ///
    /// # Errors
    /// The folder cannot be read.
    fn recover_note(&self, path: &Path, ours: &dyn Fn(&Path) -> bool) -> io::Result<()>;
}

/// [`VaultFs`] over the local file system: `std::fs`, with
/// [`crate::fsutil::rename_noreplace`] (Windows `MoveFileExW` with long-path handling,
/// elsewhere `link` + `unlink`) and [`crate::fsutil::sync_dir`].
#[derive(Debug, Clone, Copy, Default)]
pub struct StdVaultFs;

impl VaultFs for StdVaultFs {
    fn stat(&self, path: &Path) -> io::Result<VaultStat> {
        let m = std::fs::metadata(path)?;
        Ok(VaultStat {
            len: m.len(),
            modified: m.modified(),
            is_dir: m.is_dir(),
        })
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn read_head(&self, path: &Path, max: u64) -> io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        std::fs::File::open(path)?.take(max).read_to_end(&mut buf)?;
        Ok(buf)
    }

    fn list(&self, dir: &Path, keep: &dyn Fn(&OsStr) -> bool) -> io::Result<Vec<VaultEntry>> {
        Ok(std::fs::read_dir(dir)?
            .filter_map(Result::ok)
            .filter(|e| keep(&e.file_name()))
            .map(|e| VaultEntry {
                name: e.file_name(),
                modified: e.metadata().and_then(|m| m.modified()).ok(),
            })
            .collect())
    }

    fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)
    }

    fn write_new(&self, path: &Path, content: &[u8]) -> io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        // From here the file is ours: removed if it cannot be completed.
        if let Err(e) = f.write_all(content).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(())
    }

    fn probe(&self, path: &Path) -> io::Result<SystemTime> {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        // Ours from here: removed whatever happens next.
        drop(f);
        let t = std::fs::metadata(path).and_then(|m| m.modified());
        let _ = std::fs::remove_file(path);
        t
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        crate::fsutil::rename_noreplace(from, to)
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        crate::fsutil::sync_dir(dir)
    }

    fn recover_note(&self, _path: &Path, _ours: &dyn Fn(&Path) -> bool) -> io::Result<()> {
        // `replace` is one rename: no crash leaves a note half replaced.
        Ok(())
    }
}

/// An in-memory [`VaultFs`] for tests: a map of folders and files with a step clock, and a
/// count of each operation called.
#[cfg(test)]
pub(crate) mod memory {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use super::{VaultEntry, VaultFs, VaultStat};

    /// A folder or a file.
    #[derive(Debug, Clone)]
    pub(crate) enum Node {
        Dir,
        File {
            bytes: Vec<u8>,
            modified: SystemTime,
        },
    }

    /// The in-memory vault.
    #[derive(Debug, Default)]
    pub(crate) struct MemVaultFs {
        nodes: RefCell<BTreeMap<PathBuf, Node>>,
        /// Seconds after the epoch base of the next stamp (moves on with every change).
        tick: Cell<u64>,
        calls: RefCell<BTreeMap<&'static str, usize>>,
        /// The operations that looked at one path, in order (`stat`, `read`, `read_head`,
        /// `recover_note`).
        looks: RefCell<Vec<(&'static str, PathBuf)>>,
    }

    /// The fake clock's origin.
    const BASE: Duration = Duration::from_secs(1_792_000_000);

    fn not_found(p: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} not found", p.display()),
        )
    }

    fn exists_err(p: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists", p.display()),
        )
    }

    impl MemVaultFs {
        /// A fake holding the folder `root` and its parents.
        pub(crate) fn with_dir(root: &Path) -> Self {
            let fs = MemVaultFs::default();
            fs.create_dir_all(root).unwrap();
            fs.calls.borrow_mut().clear();
            fs
        }

        /// The fake's time now (the time the next change is stamped with).
        pub(crate) fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH + BASE + Duration::from_secs(self.tick.get())
        }

        fn stamp(&self) -> SystemTime {
            let t = self.now();
            self.tick.set(self.tick.get() + 1);
            t
        }

        fn count(&self, op: &'static str) {
            *self.calls.borrow_mut().entry(op).or_insert(0) += 1;
        }

        fn look(&self, op: &'static str, path: &Path) {
            self.count(op);
            self.looks.borrow_mut().push((op, path.to_owned()));
        }

        /// The operations that looked at `path`, in order.
        pub(crate) fn looks_at(&self, path: &Path) -> Vec<&'static str> {
            self.looks
                .borrow()
                .iter()
                .filter(|(_, p)| p == path)
                .map(|(op, _)| *op)
                .collect()
        }

        /// Forgets every count (set-up done by a test before this is not counted).
        pub(crate) fn reset_calls(&self) {
            self.calls.borrow_mut().clear();
            self.looks.borrow_mut().clear();
        }

        /// Deletes `path` without counting a call (a test's own change, not the export's).
        pub(crate) fn delete(&self, path: &Path) {
            self.nodes.borrow_mut().remove(path);
        }

        /// How often `op` was called.
        pub(crate) fn calls(&self, op: &str) -> usize {
            self.calls.borrow().get(op).copied().unwrap_or(0)
        }

        /// Puts a file at `path` (its folder must exist) with the time `modified`.
        pub(crate) fn put(&self, path: &Path, bytes: &[u8], modified: SystemTime) {
            self.nodes.borrow_mut().insert(
                path.to_owned(),
                Node::File {
                    bytes: bytes.to_vec(),
                    modified,
                },
            );
        }

        /// The bytes of the file at `path`.
        pub(crate) fn file(&self, path: &Path) -> Option<Vec<u8>> {
            match self.nodes.borrow().get(path) {
                Some(Node::File { bytes, .. }) => Some(bytes.clone()),
                _ => None,
            }
        }

        /// Every file path, sorted.
        pub(crate) fn files(&self) -> Vec<PathBuf> {
            self.nodes
                .borrow()
                .iter()
                .filter(|(_, n)| matches!(n, Node::File { .. }))
                .map(|(p, _)| p.clone())
                .collect()
        }

        fn parent_is_dir(&self, path: &Path) -> io::Result<()> {
            let parent = path.parent().ok_or_else(|| not_found(path))?;
            match self.nodes.borrow().get(parent) {
                Some(Node::Dir) => Ok(()),
                _ => Err(not_found(parent)),
            }
        }

        fn create_file(&self, path: &Path, content: &[u8]) -> io::Result<SystemTime> {
            self.parent_is_dir(path)?;
            if self.nodes.borrow().contains_key(path) {
                return Err(exists_err(path));
            }
            let modified = self.stamp();
            self.put(path, content, modified);
            Ok(modified)
        }
    }

    impl VaultFs for MemVaultFs {
        fn stat(&self, path: &Path) -> io::Result<VaultStat> {
            self.look("stat", path);
            match self.nodes.borrow().get(path) {
                Some(Node::Dir) => Ok(VaultStat {
                    len: 0,
                    modified: Ok(SystemTime::UNIX_EPOCH + BASE),
                    is_dir: true,
                }),
                Some(Node::File { bytes, modified }) => Ok(VaultStat {
                    len: bytes.len() as u64,
                    modified: Ok(*modified),
                    is_dir: false,
                }),
                None => Err(not_found(path)),
            }
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.look("read", path);
            self.file(path).ok_or_else(|| not_found(path))
        }

        fn read_head(&self, path: &Path, max: u64) -> io::Result<Vec<u8>> {
            self.look("read_head", path);
            let mut b = self.file(path).ok_or_else(|| not_found(path))?;
            b.truncate(usize::try_from(max).unwrap_or(usize::MAX));
            Ok(b)
        }

        fn list(
            &self,
            dir: &Path,
            keep: &dyn Fn(&std::ffi::OsStr) -> bool,
        ) -> io::Result<Vec<VaultEntry>> {
            self.count("list");
            let nodes = self.nodes.borrow();
            if !matches!(nodes.get(dir), Some(Node::Dir)) {
                return Err(not_found(dir));
            }
            Ok(nodes
                .iter()
                .filter(|(p, _)| p.parent() == Some(dir))
                .filter(|(p, _)| keep(p.file_name().unwrap_or_default()))
                .map(|(p, n)| VaultEntry {
                    name: p.file_name().unwrap_or_default().to_owned(),
                    modified: match n {
                        Node::File { modified, .. } => Some(*modified),
                        Node::Dir => Some(SystemTime::UNIX_EPOCH + BASE),
                    },
                })
                .collect())
        }

        fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
            self.count("create_dir_all");
            let mut nodes = self.nodes.borrow_mut();
            for a in dir.ancestors() {
                if a.as_os_str().is_empty() {
                    continue;
                }
                match nodes.get(a) {
                    Some(Node::Dir) => {}
                    Some(Node::File { .. }) => return Err(exists_err(a)),
                    None => {
                        nodes.insert(a.to_owned(), Node::Dir);
                    }
                }
            }
            Ok(())
        }

        fn write_new(&self, path: &Path, content: &[u8]) -> io::Result<()> {
            self.count("write_new");
            self.create_file(path, content).map(|_| ())
        }

        fn probe(&self, path: &Path) -> io::Result<SystemTime> {
            self.count("probe");
            let t = self.create_file(path, &[])?;
            self.nodes.borrow_mut().remove(path);
            Ok(t)
        }

        fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.count("rename_noreplace");
            self.parent_is_dir(to)?;
            let mut nodes = self.nodes.borrow_mut();
            if nodes.contains_key(to) {
                return Err(exists_err(to));
            }
            let n = nodes.remove(from).ok_or_else(|| not_found(from))?;
            nodes.insert(to.to_owned(), n);
            Ok(())
        }

        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.count("replace");
            self.parent_is_dir(to)?;
            let mut nodes = self.nodes.borrow_mut();
            let n = nodes.remove(from).ok_or_else(|| not_found(from))?;
            nodes.insert(to.to_owned(), n);
            Ok(())
        }

        fn remove(&self, path: &Path) -> io::Result<()> {
            self.count("remove");
            let mut nodes = self.nodes.borrow_mut();
            match nodes.get(path) {
                Some(Node::File { .. }) => {
                    nodes.remove(path);
                    Ok(())
                }
                _ => Err(not_found(path)),
            }
        }

        fn sync_dir(&self, dir: &Path) -> io::Result<()> {
            self.count("sync_dir");
            match self.nodes.borrow().get(dir) {
                Some(Node::Dir) => Ok(()),
                _ => Err(not_found(dir)),
            }
        }

        fn recover_note(&self, path: &Path, _ours: &dyn Fn(&Path) -> bool) -> io::Result<()> {
            // Its `replace` is one step: nothing to recover.
            self.look("recover_note", path);
            Ok(())
        }
    }
}
