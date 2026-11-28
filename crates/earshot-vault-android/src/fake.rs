//! A fake document provider for the host tests, after Android's `FileSystemProvider` on
//! shared storage (`buildUniqueFile`, `FileUtils.trimFilename`):
//!
//! - names are compared ignoring case;
//! - a taken name lands at another one, tried up to 32 times: a create of an
//!   `application/octet-stream` file at `note.md (1)` (the whole name is the stem), a rename
//!   or a folder at `note (1).md` / `Work (1)`; a rename to the document's own name counts it
//!   as taken;
//! - a name over 255 bytes is trimmed to 255 with an ellipsis in the middle;
//! - a rename gives the document a new id (ids are derived from paths);
//! - deleting a document that is already gone succeeds.
//!
//! Switches give the other behaviours a provider may have (refusing a taken name, changing a
//! name, no times, failing calls), and races make a file appear at a chosen moment: before
//! the provider picks the name (it then lands elsewhere) or after (`buildUniqueFile`, then
//! `File.renameTo`: a rename replaces the newcomer, a create fails). Every error the fake
//! gives holds the document's name, so tests can check that none reaches a result.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;

use crate::documents::{Doc, Documents};

/// The root document's id.
pub(crate) const ROOT: &str = "root";

/// How many unique names the provider tries (`buildUniqueFile`).
const UNIQUE_TRIES: usize = 32;

/// The longest name in bytes (`FileUtils.trimFilename`).
const MAX_NAME_BYTES: usize = 255;

/// What the provider does with a taken name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Clash {
    /// Lands at another name (`FileSystemProvider`).
    Rename,
    /// Refuses the call.
    Refuse,
}

#[derive(Debug, Clone)]
struct Entry {
    parent: Option<String>,
    name: String,
    dir: bool,
    bytes: Vec<u8>,
    modified_ms: i64,
}

/// A file or folder that appears during the `at`-th create or rename call (counted from 1).
#[derive(Debug, Clone)]
struct Race {
    at: usize,
    dir: String,
    name: String,
    folder: bool,
    bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct FakeDocs {
    entries: RefCell<BTreeMap<String, Entry>>,
    next_id: Cell<u64>,
    clock_ms: Cell<i64>,
    changes: Cell<usize>,
    races: RefCell<Vec<Race>>,
    calls: RefCell<BTreeMap<&'static str, usize>>,
    fail_at: Cell<Option<usize>>,
    elsewhere_at: Cell<Option<usize>>,
    children_left: Cell<Option<usize>>,
    /// What a taken name does.
    pub(crate) clash: Cell<Clash>,
    /// Races happen after the provider picked the name (else before).
    pub(crate) race_after_naming: Cell<bool>,
    /// A character the provider does not accept in names, replaced with `_`.
    pub(crate) refused_char: Cell<Option<char>>,
    /// Whether the provider gives modification times.
    pub(crate) times: Cell<bool>,
    /// Whether writes fail.
    pub(crate) fail_write: Cell<bool>,
    /// Whether deletes fail.
    pub(crate) fail_delete: Cell<bool>,
    /// A create makes its document, then answers `left_behind` (its follow-up failed and the
    /// document could not be removed).
    pub(crate) leave_on_create: Cell<bool>,
    /// The rename with this count (`calls("rename")`, this one included) moves its document,
    /// then answers `left_behind`.
    pub(crate) leave_on_rename: Cell<Option<usize>>,
}

/// An error that names a document, as a provider's exception text does.
fn leak(kind: io::ErrorKind, name: &str) -> io::Error {
    io::Error::new(kind, format!("provider: {name}"))
}

/// `name` cut to [`MAX_NAME_BYTES`] with an ellipsis in the middle.
fn trimmed(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_owned();
    }
    let ellipsis = "\u{2026}";
    let keep = MAX_NAME_BYTES - ellipsis.len();
    let mut head = keep / 2;
    while !name.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = name.len() - (keep - head);
    while !name.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}{ellipsis}{}", &name[..head], &name[tail..])
}

impl FakeDocs {
    pub(crate) fn new() -> Self {
        let mut entries = BTreeMap::new();
        entries.insert(
            ROOT.to_owned(),
            Entry {
                parent: None,
                name: "Vault".to_owned(),
                dir: true,
                bytes: Vec::new(),
                modified_ms: 1_792_000_000_000,
            },
        );
        FakeDocs {
            entries: RefCell::new(entries),
            next_id: Cell::new(1),
            clock_ms: Cell::new(1_792_000_000_000),
            changes: Cell::new(0),
            races: RefCell::new(Vec::new()),
            calls: RefCell::new(BTreeMap::new()),
            fail_at: Cell::new(None),
            elsewhere_at: Cell::new(None),
            children_left: Cell::new(None),
            clash: Cell::new(Clash::Rename),
            race_after_naming: Cell::new(false),
            refused_char: Cell::new(None),
            times: Cell::new(true),
            fail_write: Cell::new(false),
            fail_delete: Cell::new(false),
            leave_on_create: Cell::new(false),
            leave_on_rename: Cell::new(None),
        }
    }

    /// The provider's time now (the next change is stamped later).
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock_ms.get()
    }

    fn tick(&self) -> i64 {
        let t = self.clock_ms.get() + 1000;
        self.clock_ms.set(t);
        t
    }

    fn count(&self, op: &'static str) {
        *self.calls.borrow_mut().entry(op).or_insert(0) += 1;
    }

    /// How often `op` was called.
    pub(crate) fn calls(&self, op: &str) -> usize {
        self.calls.borrow().get(op).copied().unwrap_or(0)
    }

    /// Makes a file `name` with `bytes` appear in `dir` during the `at`-th create or rename
    /// call from now (1: the next one).
    pub(crate) fn race(&self, at: usize, dir: &str, name: &str, bytes: &[u8]) {
        self.push_race(at, dir, name, false, bytes);
    }

    /// Makes a folder `name` appear in `dir` during the `at`-th create or rename call.
    pub(crate) fn race_dir(&self, at: usize, dir: &str, name: &str) {
        self.push_race(at, dir, name, true, &[]);
    }

    fn push_race(&self, at: usize, dir: &str, name: &str, folder: bool, bytes: &[u8]) {
        self.races.borrow_mut().push(Race {
            at: self.changes.get() + at,
            dir: dir.to_owned(),
            name: name.to_owned(),
            folder,
            bytes: bytes.to_vec(),
        });
    }

    /// Makes the `at`-th create or rename call from now fail.
    pub(crate) fn fail_change(&self, at: usize) {
        self.fail_at.set(Some(self.changes.get() + at));
    }

    /// Makes the `at`-th create or rename call from now land at `<name> (9)` whatever is free.
    pub(crate) fn land_elsewhere(&self, at: usize) {
        self.elsewhere_at.set(Some(self.changes.get() + at));
    }

    /// Lets `n` more listings succeed, then fails every one.
    pub(crate) fn fail_children_after(&self, n: usize) {
        self.children_left.set(Some(n));
    }

    fn insert(
        &self,
        dir: &str,
        name: &str,
        folder: bool,
        bytes: &[u8],
        modified_ms: i64,
    ) -> String {
        let id = format!("doc{}", self.next_id.get());
        self.next_id.set(self.next_id.get() + 1);
        self.entries.borrow_mut().insert(
            id.clone(),
            Entry {
                parent: Some(dir.to_owned()),
                name: name.to_owned(),
                dir: folder,
                bytes: bytes.to_vec(),
                modified_ms,
            },
        );
        id
    }

    /// Puts a file into `dir` (a test's own set-up: no call counted).
    pub(crate) fn put_file(&self, dir: &str, name: &str, bytes: &[u8], modified_ms: i64) -> String {
        self.insert(dir, name, false, bytes, modified_ms)
    }

    /// Puts a folder into `dir` (no call counted).
    pub(crate) fn put_dir(&self, dir: &str, name: &str) -> String {
        let t = self.now_ms();
        self.insert(dir, name, true, &[], t)
    }

    /// Renames the document `from` in `dir` to `to` as a person would (no call counted).
    pub(crate) fn rename_raw(&self, dir: &str, from: &str, to: &str) {
        let mut entries = self.entries.borrow_mut();
        let e = entries
            .values_mut()
            .find(|e| e.parent.as_deref() == Some(dir) && e.name == from)
            .expect("the document to rename");
        e.name = to.to_owned();
    }

    /// The names in `dir`, sorted.
    pub(crate) fn names(&self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .entries
            .borrow()
            .values()
            .filter(|e| e.parent.as_deref() == Some(dir))
            .map(|e| e.name.clone())
            .collect();
        v.sort();
        v
    }

    /// The content of the file `name` in `dir`.
    pub(crate) fn content(&self, dir: &str, name: &str) -> Option<Vec<u8>> {
        self.entries
            .borrow()
            .values()
            .find(|e| e.parent.as_deref() == Some(dir) && e.name == name && !e.dir)
            .map(|e| e.bytes.clone())
    }

    /// The id of the folder `name` in `dir`.
    pub(crate) fn dir_id(&self, dir: &str, name: &str) -> Option<String> {
        self.entries
            .borrow()
            .iter()
            .find(|(_, e)| e.parent.as_deref() == Some(dir) && e.name == name && e.dir)
            .map(|(id, _)| id.clone())
    }

    fn taken(&self, dir: &str, name: &str) -> bool {
        self.entries.borrow().values().any(|e| {
            e.parent.as_deref() == Some(dir) && e.name.to_lowercase() == name.to_lowercase()
        })
    }

    /// The name the provider gives `wanted` in `dir`: its own spelling, then a unique name
    /// (a create of a file appends ` (n)` to the whole name, otherwise before the extension).
    fn landing(&self, dir: &str, wanted: &str, folder: bool, create: bool) -> io::Result<String> {
        let name = match self.refused_char.get() {
            Some(c) => wanted.replace(c, "_"),
            None => wanted.to_owned(),
        };
        let name = trimmed(&name);
        if !self.taken(dir, &name) {
            return Ok(name);
        }
        if self.clash.get() == Clash::Refuse {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if !folder && !create => (&name[..i], &name[i..]),
            _ => (name.as_str(), ""),
        };
        (1..=UNIQUE_TRIES)
            .map(|n| format!("{stem} ({n}){ext}"))
            .find(|n| !self.taken(dir, n))
            .ok_or_else(|| leak(io::ErrorKind::Other, &name))
    }

    /// Counts a create or rename and returns its number.
    fn next_change(&self) -> usize {
        self.changes.set(self.changes.get() + 1);
        self.changes.get()
    }

    /// Lets the racers of change `n` appear.
    fn run_races(&self, n: usize) {
        let due: Vec<Race> = {
            let mut races = self.races.borrow_mut();
            let (due, later) = races.drain(..).partition(|r| r.at == n);
            *races = later;
            due
        };
        for r in due {
            let t = self.tick();
            self.insert(&r.dir, &r.name, r.folder, &r.bytes, t);
        }
    }

    /// The landing of change `n`, with the forced failure and landing applied.
    fn land(
        &self,
        n: usize,
        dir: &str,
        name: &str,
        folder: bool,
        create: bool,
    ) -> io::Result<String> {
        if self.fail_at.get() == Some(n) {
            return Err(leak(io::ErrorKind::Other, name));
        }
        let landed = self.landing(dir, name, folder, create)?;
        Ok(if self.elsewhere_at.get() == Some(n) {
            format!("{landed} (9)")
        } else {
            landed
        })
    }

    fn row(&self, id: &str) -> io::Result<Doc> {
        let entries = self.entries.borrow();
        let e = entries
            .get(id)
            .ok_or_else(|| leak(io::ErrorKind::NotFound, id))?;
        Ok(Doc {
            id: id.to_owned(),
            name: e.name.clone(),
            is_dir: e.dir,
            size: (!e.dir).then_some(e.bytes.len() as u64),
            modified_ms: self.times.get().then_some(e.modified_ms),
        })
    }

    fn name_of(&self, id: &str) -> String {
        self.entries
            .borrow()
            .get(id)
            .map_or_else(|| id.to_owned(), |e| e.name.clone())
    }
}

impl Documents for FakeDocs {
    fn root(&self) -> io::Result<Doc> {
        self.count("root");
        self.row(ROOT)
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Doc>> {
        self.count("children");
        if let Some(left) = self.children_left.get() {
            if left == 0 {
                return Err(leak(io::ErrorKind::Other, &self.name_of(dir)));
            }
            self.children_left.set(Some(left - 1));
        }
        let ids: Vec<String> = {
            let entries = self.entries.borrow();
            match entries.get(dir) {
                Some(e) if e.dir => {}
                _ => return Err(leak(io::ErrorKind::NotFound, dir)),
            }
            entries
                .iter()
                .filter(|(_, e)| e.parent.as_deref() == Some(dir))
                .map(|(id, _)| id.clone())
                .collect()
        };
        ids.iter().map(|id| self.row(id)).collect()
    }

    fn create(&self, dir: &str, name: &str, folder: bool) -> io::Result<Doc> {
        self.count("create");
        let n = self.next_change();
        let after = self.race_after_naming.get();
        if !after {
            self.run_races(n);
        }
        match self.entries.borrow().get(dir) {
            Some(e) if e.dir => {}
            _ => return Err(leak(io::ErrorKind::NotFound, name)),
        }
        let landed = self.land(n, dir, name, folder, true)?;
        if after {
            self.run_races(n);
            // `createNewFile` / `mkdir` on a name taken since: refused.
            if self.taken(dir, &landed) {
                return Err(leak(io::ErrorKind::Other, &landed));
            }
        }
        let t = self.tick();
        let id = self.insert(dir, &landed, folder, &[], t);
        if self.leave_on_create.get() {
            return Err(crate::documents::left_behind());
        }
        self.row(&id)
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Doc> {
        self.count("rename");
        let n = self.next_change();
        let after = self.race_after_naming.get();
        if !after {
            self.run_races(n);
        }
        let (dir, folder) = {
            let entries = self.entries.borrow();
            let e = entries
                .get(doc)
                .ok_or_else(|| leak(io::ErrorKind::NotFound, name))?;
            (
                e.parent
                    .clone()
                    .ok_or_else(|| leak(io::ErrorKind::Other, name))?,
                e.dir,
            )
        };
        let landed = self.land(n, &dir, name, folder, false)?;
        if after {
            self.run_races(n);
            // `File.renameTo` (rename(2)) replaces a file that took the name since.
            self.entries.borrow_mut().retain(|id, e| {
                id == doc || e.parent.as_deref() != Some(dir.as_str()) || e.name != landed
            });
        }
        // A new id, as `FileSystemProvider` derives ids from paths.
        let mut entry = self
            .entries
            .borrow_mut()
            .remove(doc)
            .ok_or_else(|| leak(io::ErrorKind::NotFound, name))?;
        entry.name = landed;
        let id = format!("doc{}", self.next_id.get());
        self.next_id.set(self.next_id.get() + 1);
        let mut entries = self.entries.borrow_mut();
        for e in entries.values_mut() {
            if e.parent.as_deref() == Some(doc) {
                e.parent = Some(id.clone());
            }
        }
        entries.insert(id.clone(), entry);
        drop(entries);
        if self.leave_on_rename.get() == Some(self.calls("rename")) {
            return Err(crate::documents::left_behind());
        }
        self.row(&id)
    }

    fn delete(&self, dir: &str, doc: &str) -> io::Result<()> {
        self.count("delete");
        if let Some(e) = self.entries.borrow().get(doc) {
            assert_eq!(
                e.parent.as_deref(),
                Some(dir),
                "a delete names the folder that holds the document"
            );
        }
        let name = self.name_of(doc);
        if self.fail_delete.get() {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        if doc == ROOT {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        let mut entries = self.entries.borrow_mut();
        if entries.values().any(|e| e.parent.as_deref() == Some(doc)) {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        // Already gone: deleted all the same.
        entries.remove(doc);
        Ok(())
    }

    fn read(&self, doc: &str, max: Option<u64>) -> io::Result<Vec<u8>> {
        self.count("read");
        let entries = self.entries.borrow();
        let e = entries
            .get(doc)
            .ok_or_else(|| leak(io::ErrorKind::NotFound, doc))?;
        if e.dir {
            return Err(leak(io::ErrorKind::Other, &e.name));
        }
        let mut b = e.bytes.clone();
        if let Some(m) = max {
            b.truncate(usize::try_from(m).unwrap_or(usize::MAX));
        }
        Ok(b)
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        self.count("write");
        let name = self.name_of(doc);
        if self.fail_write.get() {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        let t = self.tick();
        let mut entries = self.entries.borrow_mut();
        let e = entries
            .get_mut(doc)
            .ok_or_else(|| leak(io::ErrorKind::NotFound, &name))?;
        if e.dir {
            return Err(leak(io::ErrorKind::Other, &name));
        }
        e.bytes = content.to_vec();
        e.modified_ms = t;
        Ok(())
    }
}
