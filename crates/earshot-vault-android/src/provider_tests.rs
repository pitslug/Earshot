//! [`TreeDocuments`] over scripted raw calls: the rules the Android implementation keeps.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;

use crate::bridge;
use crate::documents::{Doc, Documents};
use crate::provider::{Calls, EXCEPTION_KINDS, TreeDocuments, exception_kind, one_row, rows};

/// A name standing for a meeting's title: never in an error's text.
const TITLE: &str = "Secret plans.md";

#[derive(Debug, Clone)]
struct Row {
    parent: String,
    /// Left out of its folder's listing (a lagging listing).
    unlisted: bool,
    name: String,
    mime: String,
    size: Option<String>,
    modified: Option<String>,
}

/// Raw calls over an in-memory folder, with switches for the failures under test.
#[derive(Debug, Default)]
struct Script {
    docs: RefCell<BTreeMap<String, Row>>,
    next: RefCell<u32>,
    /// Queries of these ids fail (`Other`).
    query_fails: RefCell<Vec<String>>,
    /// Every query of a document created or renamed from now on fails.
    fail_new_queries: bool,
    /// With `fail_new_queries`: only this many new documents' queries fail (`None`: all).
    new_query_failures: Option<u32>,
    new_queries_failed: RefCell<u32>,
    /// The rename with this count (1-based) lands at this name instead of the one asked for.
    rename_lands: Option<(u32, String)>,
    renames_done: RefCell<u32>,
    /// A created document is left out of its folder's listing.
    new_docs_unlisted: bool,
    /// `create` / `rename` answer `None` (moving nothing).
    answer_none: bool,
    /// `delete` answers this (`None`: the real result).
    delete_answer: Option<io::Result<bool>>,
    /// A rename gives the document a new id.
    rename_changes_id: bool,
    /// How many more renames succeed (`None`: all); past it a rename fails (`Other`).
    renames_left: RefCell<Option<u32>>,
    /// A missing document raises `IllegalArgumentException` (`InvalidInput`), as
    /// `ExternalStorageProvider`'s tree checks do, instead of `NotFound` (and a query of one
    /// fails instead of giving no row).
    missing_invalid: bool,
    /// Listing a folder fails (`Other`).
    children_fail: bool,
    /// What `read` was asked for.
    read_max: RefCell<Vec<i32>>,
    /// What `read` gives back.
    content: Vec<u8>,
    calls: RefCell<Vec<String>>,
}

impl Script {
    fn with_root() -> Self {
        let s = Script::default();
        s.put_in("", "root", "vault", bridge::MIME_DIR);
        s
    }

    /// A document in the root folder.
    fn put(&self, id: &str, name: &str, mime: &str) {
        self.put_in("root", id, name, mime);
    }

    fn put_in(&self, dir: &str, id: &str, name: &str, mime: &str) {
        self.docs.borrow_mut().insert(
            id.to_owned(),
            Row {
                parent: dir.to_owned(),
                unlisted: false,
                name: name.to_owned(),
                mime: mime.to_owned(),
                size: Some("12".to_owned()),
                modified: Some("1700000000000".to_owned()),
            },
        );
    }

    fn new_id(&self) -> String {
        let mut n = self.next.borrow_mut();
        *n += 1;
        format!("doc{n}")
    }

    fn cells(id: &str, row: &Row) -> Vec<Option<String>> {
        vec![
            Some(id.to_owned()),
            Some(row.name.clone()),
            Some(row.mime.clone()),
            row.size.clone(),
            row.modified.clone(),
        ]
    }

    /// The names held, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .docs
            .borrow()
            .values()
            .map(|r| r.name.clone())
            .collect();
        names.sort();
        names
    }

    fn log(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }

    /// Marks a new document's queries as failing, as the switches say.
    fn new_doc(&self, id: &str) {
        if !self.fail_new_queries {
            return;
        }
        let mut failed = self.new_queries_failed.borrow_mut();
        if self.new_query_failures.is_none_or(|limit| *failed < limit) {
            *failed += 1;
            self.query_fails.borrow_mut().push(id.to_owned());
        }
    }

    /// The error a call on a missing document raises.
    fn missing(&self) -> io::Error {
        if self.missing_invalid {
            io::Error::new(io::ErrorKind::InvalidInput, "illegal argument")
        } else {
            io::Error::new(io::ErrorKind::NotFound, "missing")
        }
    }
}

impl Calls for Script {
    fn tree_document_id(&self) -> io::Result<String> {
        self.log("tree".into());
        Ok("root".into())
    }

    fn query(&self, doc: &str) -> io::Result<Vec<Option<String>>> {
        self.log(format!("query {doc}"));
        if self.query_fails.borrow().iter().any(|d| d == doc) {
            return Err(io::Error::other("query failed"));
        }
        match self.docs.borrow().get(doc) {
            Some(r) => Ok(Script::cells(doc, r)),
            None if self.missing_invalid => Err(self.missing()),
            None => Ok(Vec::new()),
        }
    }

    fn children(&self, dir: &str) -> io::Result<Vec<Option<String>>> {
        self.log("children".into());
        if self.children_fail {
            return Err(io::Error::other("listing failed"));
        }
        Ok(self
            .docs
            .borrow()
            .iter()
            .filter(|(_, r)| r.parent == dir && !r.unlisted)
            .flat_map(|(id, r)| Script::cells(id, r))
            .collect())
    }

    fn create(&self, dir: &str, mime: &str, name: &str) -> io::Result<Option<String>> {
        self.log(format!("create {mime}"));
        if self.answer_none {
            return Ok(None);
        }
        let id = self.new_id();
        self.put_in(dir, &id, name, mime);
        if self.new_docs_unlisted
            && let Some(r) = self.docs.borrow_mut().get_mut(&id)
        {
            r.unlisted = true;
        }
        self.new_doc(&id);
        Ok(Some(id))
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Option<String>> {
        self.log(format!("rename {doc} {name}"));
        if self.answer_none {
            return Ok(None);
        }
        if let Some(left) = self.renames_left.borrow_mut().as_mut() {
            if *left == 0 {
                return Err(io::Error::other("rename failed"));
            }
            *left -= 1;
        }
        let mut row = self
            .docs
            .borrow_mut()
            .remove(doc)
            .ok_or_else(|| self.missing())?;
        let n = {
            let mut done = self.renames_done.borrow_mut();
            *done += 1;
            *done
        };
        row.name = match &self.rename_lands {
            Some((at, landed)) if *at == n => landed.clone(),
            _ => name.to_owned(),
        };
        let id = if self.rename_changes_id {
            self.new_id()
        } else {
            doc.to_owned()
        };
        self.docs.borrow_mut().insert(id.clone(), row);
        self.new_doc(&id);
        Ok(Some(id))
    }

    fn delete(&self, doc: &str) -> io::Result<bool> {
        self.log(format!("delete {doc}"));
        if let Some(answer) = &self.delete_answer {
            return match answer {
                Ok(b) => Ok(*b),
                Err(e) => Err(io::Error::new(e.kind(), "scripted")),
            };
        }
        match self.docs.borrow_mut().remove(doc) {
            Some(_) => Ok(true),
            None => Err(self.missing()),
        }
    }

    fn read(&self, _doc: &str, max: i32) -> io::Result<Vec<u8>> {
        self.read_max.borrow_mut().push(max);
        Ok(self.content.clone())
    }

    fn write(&self, doc: &str, content: &[u8]) -> io::Result<()> {
        self.log(format!("write {doc} {}", content.len()));
        Ok(())
    }
}

fn cell(s: &str) -> Option<String> {
    Some(s.to_owned())
}

fn assert_fixed(e: &io::Error) {
    let text = e.to_string();
    assert!(!text.contains("Secret"), "{text}");
    assert!(
        !text.contains("doc1") && !text.contains("V:"),
        "no id in {text}"
    );
}

#[test]
fn provider_rows_read_every_column() {
    let docs = rows(vec![
        cell("a"),
        cell(TITLE),
        cell("text/markdown"),
        cell("42"),
        cell("1700000000000"),
        cell("b"),
        cell("Meetings"),
        cell(bridge::MIME_DIR),
        None,
        None,
    ])
    .unwrap();
    assert_eq!(
        docs,
        [
            Doc {
                id: "a".into(),
                name: TITLE.into(),
                is_dir: false,
                size: Some(42),
                modified_ms: Some(1_700_000_000_000),
            },
            Doc {
                id: "b".into(),
                name: "Meetings".into(),
                is_dir: true,
                size: None,
                modified_ms: None,
            },
        ]
    );
}

#[test]
fn provider_rows_read_null_or_zero_times_as_no_time() {
    for (modified, want) in [
        (None, None),
        (cell("0"), None),
        (cell("not a time"), None),
        (cell("-5"), Some(-5)),
        (cell("1"), Some(1)),
    ] {
        let d = one_row(vec![
            cell("a"),
            cell("n"),
            None,
            cell("x"),
            modified.clone(),
        ])
        .unwrap();
        assert_eq!(d.modified_ms, want, "{modified:?}");
        assert_eq!(d.size, None, "a size that is not a number is unknown");
        assert!(!d.is_dir, "no MIME type is a file");
    }
}

#[test]
fn provider_rows_refuse_a_wrong_shape_or_a_row_without_id_or_name() {
    let e = rows(vec![cell("a"), cell("n"), None, None]).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    for cells in [
        vec![None, cell("n"), None, None, None],
        vec![cell("a"), None, None, None, None],
    ] {
        let e = rows(cells).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }
    assert!(rows(Vec::new()).unwrap().is_empty());
}

#[test]
fn provider_one_row_needs_exactly_one() {
    assert_eq!(
        one_row(Vec::new()).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let two = vec![
        cell("a"),
        cell("n"),
        None,
        None,
        None,
        cell("b"),
        cell("m"),
        None,
        None,
        None,
    ];
    assert_eq!(one_row(two).unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[test]
fn provider_root_is_the_tree_documents_row() {
    let docs = TreeDocuments::new(Script::with_root());
    let root = docs.root().unwrap();
    assert_eq!((root.id.as_str(), root.is_dir), ("root", true));
    assert_eq!(*docs.calls().calls.borrow(), ["tree", "query root"]);
}

#[test]
fn provider_create_answers_the_providers_row_with_the_right_mime() {
    let docs = TreeDocuments::new(Script::with_root());
    let made = docs.create("root", TITLE, false).unwrap();
    assert_eq!(made.name, TITLE);
    assert!(!made.is_dir);
    let folder = docs.create("root", "Meetings", true).unwrap();
    assert!(folder.is_dir);
    let calls = docs.calls().calls.borrow();
    assert!(calls.contains(&format!("create {}", bridge::MIME_FILE)));
    assert!(calls.contains(&format!("create {}", bridge::MIME_DIR)));
}

#[test]
fn provider_create_deletes_what_it_made_when_the_row_cannot_be_read() {
    let docs = TreeDocuments::new(Script {
        fail_new_queries: true,
        children_fail: true,
        ..Script::with_root()
    });
    let e = docs.create("root", TITLE, false).unwrap_err();
    assert_fixed(&e);
    assert_eq!(e.kind(), io::ErrorKind::Other);
    assert_eq!(e.to_string(), crate::provider::MADE_UNREAD);
    assert!(!crate::is_left_behind(&e));
    assert_eq!(docs.calls().names(), ["vault"], "nothing was created");
    assert!(
        docs.calls()
            .calls
            .borrow()
            .contains(&"delete doc1".to_owned())
    );
}

#[test]
fn provider_create_or_rename_answered_with_null_made_or_moved_nothing() {
    let script = Script {
        answer_none: true,
        ..Script::with_root()
    };
    script.put("n", TITLE, "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.create("root", "x.md", false).unwrap_err();
    assert_fixed(&e);
    let e = docs.rename("n", "y.md").unwrap_err();
    assert_fixed(&e);
    assert_eq!(docs.calls().names(), [TITLE, "vault"]);
}

#[test]
fn provider_rename_reports_the_new_id_and_name() {
    let script = Script {
        rename_changes_id: true,
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let after = docs.rename("n", TITLE).unwrap();
    assert_eq!((after.id.as_str(), after.name.as_str()), ("doc1", TITLE));
}

#[test]
fn provider_rename_is_put_back_when_the_new_row_cannot_be_read() {
    let script = Script {
        fail_new_queries: true,
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_fixed(&e);
    assert_eq!(e.kind(), io::ErrorKind::Other);
    assert_eq!(e.to_string(), crate::provider::RENAMED_UNREAD);
    assert!(!crate::is_left_behind(&e));
    assert_eq!(docs.calls().names(), ["a.md", "vault"], "nothing moved");
}

#[test]
fn provider_rename_is_put_back_under_the_new_id_when_the_rename_changed_it() {
    let script = Script {
        fail_new_queries: true,
        rename_changes_id: true,
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_eq!(e.to_string(), crate::provider::RENAMED_UNREAD);
    assert_eq!(docs.calls().names(), ["a.md", "vault"], "nothing moved");
    assert!(
        docs.calls()
            .calls
            .borrow()
            .contains(&"rename doc1 a.md".to_owned())
    );
}

#[test]
fn provider_rename_put_back_whose_row_reads_its_old_name_moved_nothing() {
    let script = Script {
        fail_new_queries: true,
        new_query_failures: Some(1),
        rename_changes_id: true,
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_eq!(e.to_string(), crate::provider::RENAMED_UNREAD);
    assert!(!crate::is_left_behind(&e));
    assert!(
        docs.calls()
            .calls
            .borrow()
            .contains(&"query doc2".to_owned())
    );
    assert_eq!(docs.calls().names(), ["a.md", "vault"]);
}

#[test]
fn provider_rename_put_back_that_lands_at_another_name_is_left_behind() {
    let script = Script {
        fail_new_queries: true,
        new_query_failures: Some(1),
        rename_changes_id: true,
        rename_lands: Some((2, "a (1).md".to_owned())),
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_fixed(&e);
    assert!(crate::is_left_behind(&e));
    assert_ne!(e.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(docs.calls().names(), ["a (1).md", "vault"]);
}

#[test]
fn provider_rename_put_back_whose_row_cannot_be_read_keeps_its_answer() {
    // Every new row fails to read, the put-back's included: the put-back's answer stands.
    let script = Script {
        fail_new_queries: true,
        rename_lands: Some((2, "a (1).md".to_owned())),
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_eq!(e.to_string(), crate::provider::RENAMED_UNREAD);
}

#[test]
fn provider_create_whose_lagging_listing_alone_says_deleted_is_left_behind() {
    // The listing never showed the new document, so its absence there after a refused delete
    // proves nothing.
    let docs = TreeDocuments::new(Script {
        fail_new_queries: true,
        new_docs_unlisted: true,
        delete_answer: Some(Ok(false)),
        ..Script::with_root()
    });
    let e = docs.create("root", TITLE, false).unwrap_err();
    assert_fixed(&e);
    assert!(crate::is_left_behind(&e));
    assert_eq!(docs.calls().names(), [TITLE, "vault"], "it is still there");
    // The same lagging listing with a delete the provider confirms: nothing was created.
    let docs = TreeDocuments::new(Script {
        fail_new_queries: true,
        new_docs_unlisted: true,
        ..Script::with_root()
    });
    let e = docs.create("root", TITLE, false).unwrap_err();
    assert_eq!(e.to_string(), crate::provider::MADE_UNREAD);
    assert_eq!(docs.calls().names(), ["vault"]);
}

#[test]
fn provider_listings_are_per_folder() {
    let script = Script::with_root();
    script.put_in("root", "sub", "Meetings", bridge::MIME_DIR);
    script.put_in("sub", "n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    assert_eq!(docs.children("root").unwrap().len(), 1);
    assert_eq!(docs.children("sub").unwrap()[0].name, "a.md");
    // A document deleted under the wrong folder is not confirmed gone by that folder.
    let docs = TreeDocuments::new(Script {
        delete_answer: Some(Ok(false)),
        ..Script::with_root()
    });
    docs.calls()
        .put_in("root", "sub", "Meetings", bridge::MIME_DIR);
    docs.calls().put_in("sub", "n", "a.md", "text/markdown");
    assert!(docs.delete("sub", "n").is_err());
    assert!(
        docs.delete("root", "n").is_ok(),
        "the root's listing never held it"
    );
}

#[test]
fn provider_rename_whose_put_back_fails_is_left_behind() {
    let script = Script {
        fail_new_queries: true,
        renames_left: RefCell::new(Some(1)),
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_fixed(&e);
    assert!(crate::is_left_behind(&e));
    assert_ne!(e.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(docs.calls().names(), [TITLE, "vault"], "it moved");
}

#[test]
fn provider_create_whose_row_is_only_in_the_listing_keeps_it() {
    let docs = TreeDocuments::new(Script {
        fail_new_queries: true,
        ..Script::with_root()
    });
    let made = docs.create("root", TITLE, false).unwrap();
    assert_eq!((made.id.as_str(), made.name.as_str()), ("doc1", TITLE));
    assert!(
        !docs
            .calls()
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("delete"))
    );
}

#[test]
fn provider_create_whose_row_and_delete_both_fail_is_left_behind() {
    let docs = TreeDocuments::new(Script {
        fail_new_queries: true,
        children_fail: true,
        delete_answer: Some(Err(io::Error::new(io::ErrorKind::PermissionDenied, "x"))),
        ..Script::with_root()
    });
    let e = docs.create("root", TITLE, false).unwrap_err();
    assert_fixed(&e);
    assert!(crate::is_left_behind(&e));
    assert_ne!(e.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(docs.calls().names(), [TITLE, "vault"], "something was left");
}

#[test]
fn provider_a_missing_document_raising_illegal_argument_is_still_absent() {
    // ExternalStorageProvider through a tree URI: IllegalArgumentException, not NotFound.
    let script = Script {
        missing_invalid: true,
        ..Script::with_root()
    };
    script.put("n", "a.md", "text/markdown");
    let docs = TreeDocuments::new(script);
    // Deleting it twice: the second finds it gone in the listing.
    docs.delete("root", "n").unwrap();
    docs.delete("root", "n").unwrap();
    // A rename of it moves nothing and is no AlreadyExists.
    let e = docs.rename("n", TITLE).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(docs.calls().names(), ["vault"]);
    // The vault writer over it: a file removed is gone, by the listing.
    use earshot_store::VaultFs;
    let fs = crate::SafVaultFs::new("V:/vault", docs);
    let note = std::path::Path::new("V:/vault").join("b.md");
    fs.write_new(&note, b"x").unwrap();
    fs.remove(&note).unwrap();
    assert_eq!(fs.stat(&note).unwrap_err().kind(), io::ErrorKind::NotFound);
}

#[test]
fn provider_rename_of_an_unreadable_document_moves_nothing() {
    let script = Script::with_root();
    script.put("n", "a.md", "text/markdown");
    script.query_fails.borrow_mut().push("n".into());
    let docs = TreeDocuments::new(script);
    assert!(docs.rename("n", TITLE).is_err());
    assert_eq!(docs.calls().names(), ["a.md", "vault"]);
    assert!(
        !docs
            .calls()
            .calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("rename")),
        "no rename asked"
    );
}

#[test]
fn provider_delete_of_a_missing_document_succeeds() {
    let docs = TreeDocuments::new(Script::with_root());
    docs.delete("root", "never").unwrap();
    // Any answer but "deleted" succeeds only when the listing no longer holds the document.
    for (answer, present, ok) in [
        (Ok(true), true, true),
        (Ok(false), true, false),
        (Ok(false), false, true),
        (
            Err(io::Error::new(io::ErrorKind::NotFound, "x")),
            true,
            false,
        ),
        (
            Err(io::Error::new(io::ErrorKind::NotFound, "x")),
            false,
            true,
        ),
        (
            Err(io::Error::new(io::ErrorKind::InvalidInput, "x")),
            false,
            true,
        ),
        (
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "x")),
            true,
            false,
        ),
    ] {
        let script = Script {
            delete_answer: Some(answer),
            ..Script::with_root()
        };
        if present {
            script.put("n", "a.md", "text/markdown");
        }
        let docs = TreeDocuments::new(script);
        assert_eq!(docs.delete("root", "n").is_ok(), ok, "present {present}");
    }
    // A listing that fails proves nothing.
    let docs = TreeDocuments::new(Script {
        delete_answer: Some(Err(io::Error::new(io::ErrorKind::NotFound, "x"))),
        children_fail: true,
        ..Script::with_root()
    });
    assert!(docs.delete("root", "n").is_err());
}

#[test]
fn provider_read_asks_for_at_most_max_and_keeps_at_most_max() {
    let docs = TreeDocuments::new(Script {
        content: b"0123456789".to_vec(),
        ..Script::with_root()
    });
    assert_eq!(docs.read("n", None).unwrap().len(), 10);
    assert_eq!(docs.read("n", Some(4)).unwrap(), b"0123");
    assert_eq!(docs.read("n", Some(u64::MAX)).unwrap().len(), 10);
    assert_eq!(docs.read("n", Some(0)).unwrap(), b"");
    assert_eq!(*docs.calls().read_max.borrow(), [i32::MAX, 4, i32::MAX, 0]);
}

#[test]
fn provider_write_passes_the_content_through() {
    let docs = TreeDocuments::new(Script::with_root());
    docs.write("n", b"abc").unwrap();
    assert_eq!(*docs.calls().calls.borrow(), ["write n 3"]);
}

#[test]
fn provider_exception_kinds_check_subclasses_first() {
    let at = |class: &str| {
        EXCEPTION_KINDS
            .iter()
            .position(|(c, _)| *c == class)
            .unwrap()
    };
    assert!(at("java/io/FileNotFoundException") < at("java/io/IOException"));
    // A FileNotFoundException is also an IOException: the first match decides.
    let not_found =
        exception_kind(|c| c == "java/io/FileNotFoundException" || c == "java/io/IOException");
    assert_eq!(not_found, io::ErrorKind::NotFound);
    assert_eq!(
        exception_kind(|c| c == "java/lang/SecurityException"),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        exception_kind(|c| c == "java/lang/IllegalArgumentException"),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        exception_kind(|c| c == "java/lang/UnsupportedOperationException"),
        io::ErrorKind::Unsupported
    );
    assert_eq!(exception_kind(|_| false), io::ErrorKind::Other);
    // Every class is asked in order, stopping at the first match.
    let mut asked = Vec::new();
    let _ = exception_kind(|c| {
        asked.push(c.to_owned());
        c == "java/lang/SecurityException"
    });
    assert_eq!(
        asked,
        [
            "java/io/FileNotFoundException",
            "java/lang/SecurityException"
        ]
    );
}

#[test]
fn provider_the_vault_writer_writes_renames_and_removes_over_scripted_calls() {
    // SafVaultFs over the provider rules (the real export runs over the fake provider in
    // export_tests.rs).
    use earshot_store::VaultFs;
    let fs = crate::SafVaultFs::new("V:/vault", TreeDocuments::new(Script::with_root()));
    let temp = std::path::Path::new("V:/vault").join(".n.md.1-0.earshot-tmp");
    let note = std::path::Path::new("V:/vault").join(TITLE);
    fs.write_new(&temp, b"one").unwrap();
    fs.rename_noreplace(&temp, &note).unwrap();
    assert!(fs.stat(&note).unwrap().modified.is_ok());
    fs.remove(&note).unwrap();
    assert_eq!(fs.documents().calls().names(), ["vault"]);
}

#[test]
fn provider_debug_leaves_out_the_calls() {
    let script = Script::with_root();
    script.put("n", TITLE, "text/markdown");
    let text = format!("{:?}", TreeDocuments::new(script));
    assert_eq!(text, "TreeDocuments { .. }");
}
