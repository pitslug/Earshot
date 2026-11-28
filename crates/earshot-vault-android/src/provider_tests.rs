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
    /// `create` / `rename` answer `None` (moving nothing).
    answer_none: bool,
    /// `delete` answers this (`None`: the real result).
    delete_answer: Option<io::Result<bool>>,
    /// A rename gives the document a new id.
    rename_changes_id: bool,
    /// What `read` was asked for.
    read_max: RefCell<Vec<i32>>,
    /// What `read` gives back.
    content: Vec<u8>,
    calls: RefCell<Vec<String>>,
}

impl Script {
    fn with_root() -> Self {
        let s = Script::default();
        s.put("root", "vault", bridge::MIME_DIR);
        s
    }

    fn put(&self, id: &str, name: &str, mime: &str) {
        self.docs.borrow_mut().insert(
            id.to_owned(),
            Row {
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
        Ok(self
            .docs
            .borrow()
            .get(doc)
            .map(|r| Script::cells(doc, r))
            .unwrap_or_default())
    }

    fn children(&self, _dir: &str) -> io::Result<Vec<Option<String>>> {
        Ok(self
            .docs
            .borrow()
            .iter()
            .filter(|(id, _)| *id != "root")
            .flat_map(|(id, r)| Script::cells(id, r))
            .collect())
    }

    fn create(&self, _dir: &str, mime: &str, name: &str) -> io::Result<Option<String>> {
        self.log(format!("create {mime}"));
        if self.answer_none {
            return Ok(None);
        }
        let id = self.new_id();
        self.put(&id, name, mime);
        if self.fail_new_queries {
            self.query_fails.borrow_mut().push(id.clone());
        }
        Ok(Some(id))
    }

    fn rename(&self, doc: &str, name: &str) -> io::Result<Option<String>> {
        self.log(format!("rename {doc} {name}"));
        if self.answer_none {
            return Ok(None);
        }
        let mut row = self
            .docs
            .borrow_mut()
            .remove(doc)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "gone"))?;
        row.name = name.to_owned();
        let id = if self.rename_changes_id {
            self.new_id()
        } else {
            doc.to_owned()
        };
        self.docs.borrow_mut().insert(id.clone(), row);
        if self.fail_new_queries {
            self.query_fails.borrow_mut().push(id.clone());
        }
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
            None => Err(io::Error::new(io::ErrorKind::NotFound, "missing")),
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
        ..Script::with_root()
    });
    let e = docs.create("root", TITLE, false).unwrap_err();
    assert_fixed(&e);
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
    assert_eq!(docs.calls().names(), ["a.md", "vault"], "nothing moved");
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
    docs.delete("never").unwrap();
    for (answer, ok) in [
        (Ok(true), true),
        (Ok(false), false),
        (Err(io::Error::new(io::ErrorKind::NotFound, "x")), true),
        (
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "x")),
            false,
        ),
    ] {
        let docs = TreeDocuments::new(Script {
            delete_answer: Some(answer),
            ..Script::with_root()
        });
        assert_eq!(docs.delete("n").is_ok(), ok);
    }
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
fn provider_the_real_export_runs_over_scripted_calls() {
    // The vault writer over the provider rules: a note written and its time read.
    use earshot_store::VaultFs;
    let fs = crate::SafVaultFs::new("V:/vault", TreeDocuments::new(Script::with_root()));
    let note = std::path::Path::new("V:/vault").join(TITLE);
    fs.write_new(&note, b"one").unwrap();
    assert!(fs.stat(&note).unwrap().modified.is_ok());
}
