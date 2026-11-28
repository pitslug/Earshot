//! A fake document provider for the host tests: Android's `FileSystemProvider` on shared
//! storage by default (a taken name, compared ignoring case, lands at `name (n)` before the
//! extension; a rename gives the document a new id), with switches for the other behaviours a
//! provider may have and a hook that makes a file appear at a chosen moment.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;

use crate::documents::{Doc, Documents};

/// The root document's id.
pub(crate) const ROOT: &str = "root";

/// What the provider does with a taken name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Clash {
    /// Lands at `name (n)` (`FileSystemProvider`).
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

/// A file that appears just before the `at`-th create or rename call (counted from 1).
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
    /// What a taken name does.
    pub(crate) clash: Cell<Clash>,
    /// Names compared ignoring case (shared storage).
    pub(crate) ignore_case: Cell<bool>,
    /// A character the provider does not accept in names, replaced with `_`.
    pub(crate) refused_char: Cell<Option<char>>,
    /// Whether the provider gives modification times.
    pub(crate) times: Cell<bool>,
    /// Whether writes fail.
    pub(crate) fail_write: Cell<bool>,
    /// Whether deletes fail.
    pub(crate) fail_delete: Cell<bool>,
}

fn not_found() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no such document")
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
            clash: Cell::new(Clash::Rename),
            ignore_case: Cell::new(true),
            refused_char: Cell::new(None),
            times: Cell::new(true),
            fail_write: Cell::new(false),
            fail_delete: Cell::new(false),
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

    /// Makes a file `name` with `bytes` appear in `dir` just before the `at`-th create or
    /// rename call from now (1: the next one).
    pub(crate) fn race(&self, at: usize, dir: &str, name: &str, bytes: &[u8]) {
        self.races.borrow_mut().push(Race {
            at: self.changes.get() + at,
            dir: dir.to_owned(),
            name: name.to_owned(),
            folder: false,
            bytes: bytes.to_vec(),
        });
    }

    /// Makes a folder `name` appear in `dir` just before the `at`-th create or rename call.
    pub(crate) fn race_dir(&self, at: usize, dir: &str, name: &str) {
        self.races.borrow_mut().push(Race {
            at: self.changes.get() + at,
            dir: dir.to_owned(),
            name: name.to_owned(),
            folder: true,
            bytes: Vec::new(),
        });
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

    fn same(&self, a: &str, b: &str) -> bool {
        if self.ignore_case.get() {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    }

    fn taken(&self, dir: &str, name: &str, except: Option<&str>) -> bool {
        self.entries.borrow().iter().any(|(id, e)| {
            e.parent.as_deref() == Some(dir)
                && Some(id.as_str()) != except
                && self.same(&e.name, name)
        })
    }

    /// The name the provider gives `wanted` in `dir`: its own spelling, then `name (n)`.
    fn landing(
        &self,
        dir: &str,
        wanted: &str,
        folder: bool,
        except: Option<&str>,
    ) -> io::Result<String> {
        let name = match self.refused_char.get() {
            Some(c) => wanted.replace(c, "_"),
            None => wanted.to_owned(),
        };
        if !self.taken(dir, &name, except) {
            return Ok(name);
        }
        if self.clash.get() == Clash::Refuse {
            return Err(io::Error::other("name taken"));
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if !folder => (&name[..i], &name[i..]),
            _ => (name.as_str(), ""),
        };
        (1..100)
            .map(|n| format!("{stem} ({n}){ext}"))
            .find(|n| !self.taken(dir, n, except))
            .ok_or_else(|| io::Error::other("no unique name"))
    }

    /// Counts a create or rename and lets any racer due now appear first.
    fn change(&self) {
        self.changes.set(self.changes.get() + 1);
        let now = self.changes.get();
        let due: Vec<Race> = {
            let mut races = self.races.borrow_mut();
            let (due, later) = races.drain(..).partition(|r| r.at == now);
            *races = later;
            due
        };
        for r in due {
            let t = self.tick();
            self.insert(&r.dir, &r.name, r.folder, &r.bytes, t);
        }
    }

    fn row(&self, id: &str) -> io::Result<Doc> {
        let entries = self.entries.borrow();
        let e = entries.get(id).ok_or_else(not_found)?;
        Ok(Doc {
            id: id.to_owned(),
            name: e.name.clone(),
            is_dir: e.dir,
            size: (!e.dir).then_some(e.bytes.len() as u64),
            modified_ms: self.times.get().then_some(e.modified_ms),
        })
    }
}

impl Documents for FakeDocs {
    fn root(&self) -> io::Result<Doc> {
        self.count("root");
        self.row(ROOT)
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Doc>> {
        self.count("children");
        let ids: Vec<String> = {
            let entries = self.entries.borrow();
            match entries.get(dir) {
                Some(e) if e.dir => {}
                _ => return Err(not_found()),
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
        self.change();
        match self.entries.borrow().get(dir) {
            Some(e) if e.dir => {}
            _ => return Err(not_found()),
        }
        let landed = self.landing(dir, name, folder, None)?;
        let t = self.tick();
        let id = self.insert(dir, &landed, folder, &[], t);
        self.row(&id)
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Doc> {
        self.count("rename");
        self.change();
        let (dir, folder) = {
            let entries = self.entries.borrow();
            let e = entries.get(doc).ok_or_else(not_found)?;
            (e.parent.clone().ok_or_else(not_found)?, e.dir)
        };
        let landed = self.landing(&dir, name, folder, Some(doc))?;
        // A new id, as `FileSystemProvider` derives ids from paths.
        let mut entry = self
            .entries
            .borrow_mut()
            .remove(doc)
            .ok_or_else(not_found)?;
        entry.name = landed;
        let id = format!("doc{}", self.next_id.get());
        self.next_id.set(self.next_id.get() + 1);
        let children: Vec<String> = self
            .entries
            .borrow()
            .iter()
            .filter(|(_, e)| e.parent.as_deref() == Some(doc))
            .map(|(i, _)| i.clone())
            .collect();
        let mut entries = self.entries.borrow_mut();
        for c in children {
            if let Some(e) = entries.get_mut(&c) {
                e.parent = Some(id.clone());
            }
        }
        entries.insert(id.clone(), entry);
        drop(entries);
        self.row(&id)
    }

    fn delete(&self, doc: &str) -> io::Result<()> {
        self.count("delete");
        if self.fail_delete.get() {
            return Err(io::Error::other("delete refused"));
        }
        if doc == ROOT {
            return Err(io::Error::other("the root cannot be deleted"));
        }
        let mut entries = self.entries.borrow_mut();
        if entries.values().any(|e| e.parent.as_deref() == Some(doc)) {
            return Err(io::Error::other("folder not empty"));
        }
        entries.remove(doc).map(drop).ok_or_else(not_found)
    }

    fn read(&self, doc: &str, max: Option<u64>) -> io::Result<Vec<u8>> {
        self.count("read");
        let entries = self.entries.borrow();
        let e = entries.get(doc).ok_or_else(not_found)?;
        if e.dir {
            return Err(io::Error::other("a folder"));
        }
        let mut b = e.bytes.clone();
        if let Some(m) = max {
            b.truncate(usize::try_from(m).unwrap_or(usize::MAX));
        }
        Ok(b)
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        self.count("write");
        if self.fail_write.get() {
            return Err(io::Error::other("write refused"));
        }
        let t = self.tick();
        let mut entries = self.entries.borrow_mut();
        let e = entries.get_mut(doc).ok_or_else(not_found)?;
        if e.dir {
            return Err(io::Error::other("a folder"));
        }
        e.bytes = content.to_vec();
        e.modified_ms = t;
        Ok(())
    }
}
