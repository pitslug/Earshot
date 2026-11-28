//! The real export (`earshot_store::export_note`) over [`SafVaultFs`] on the fake provider: a
//! backend is judged by what the export does through it, not only by its operations alone.

use std::path::Path;

use earshot_core::export::{ExportInput, ExportOptions, RenderedExport, render};
use earshot_core::identity::{DeviceId, Hlc, ManualClock};
use earshot_core::model::{Meeting, MeetingRepo, Stamp};
use earshot_core::prompt::Template;
use earshot_core::summary::SummaryV1;
use earshot_store::{ExportAction, ExportReport, Store, StoreError, export_note};
use rand_chacha::ChaCha8Rng;
use rand_core::SeedableRng;

use crate::fake::{FakeDocs, ROOT};
use crate::{ASIDE_SUFFIX, SafVaultFs};

const DEVICE: DeviceId = DeviceId::from_bytes([0xde; 16]);
const VAULT: &str = "saf-vault";

struct World {
    fs: SafVaultFs<FakeDocs>,
    store: Store,
    clock: ManualClock,
    rng: ChaCha8Rng,
    meeting: Meeting,
}

impl World {
    fn new() -> Self {
        let clock = ManualClock::new(1_792_209_900_000);
        let mut rng = ChaCha8Rng::seed_from_u64(5);
        let mut hlc = Hlc::new(DEVICE);
        let mut meeting = Meeting::new(
            "Weekly sync",
            1_792_209_900_000,
            600,
            Template::General,
            &mut Stamp {
                clock: &clock,
                hlc: &mut hlc,
                rng: &mut rng,
            },
        );
        meeting.duration_ms = Some(600_000);
        let mut store = Store::open_in_memory().unwrap();
        store.put_meeting(meeting.clone()).unwrap();
        World {
            fs: SafVaultFs::new(VAULT, FakeDocs::new()),
            store,
            clock,
            rng,
            meeting,
        }
    }

    fn docs(&self) -> &FakeDocs {
        self.fs.documents()
    }

    fn render(&self, tldr: &str) -> RenderedExport {
        let summary = SummaryV1 {
            title: "Weekly".into(),
            tldr: tldr.into(),
            enhanced_notes: vec![],
            decisions: vec![],
            action_items: vec![],
            open_questions: vec![],
            topics: vec![],
        };
        render(
            &ExportInput {
                transcript: None,
                meeting: &self.meeting,
                attendees: &["Ada".to_owned()],
                speakers: &[],
                segments: &[],
                notes: &[],
                summary: Some(&summary),
                unknown_speaker_lines: &[],
                user: None,
            },
            &ExportOptions::default(),
        )
        .unwrap()
    }

    fn export(&mut self, r: &RenderedExport) -> Result<ExportReport, StoreError> {
        self.clock.advance_ms(1000);
        export_note(
            &mut self.store,
            &self.fs,
            Path::new(VAULT),
            DEVICE,
            self.meeting.id,
            r,
            &self.clock,
            &mut self.rng,
        )
    }

    /// The render's folder (made if missing) and file name.
    fn folder_and_file(&self, r: &RenderedExport) -> (String, String) {
        let (folder, file) = r.path.as_str().rsplit_once('/').unwrap();
        assert_eq!(folder, "Meetings");
        let id = self
            .docs()
            .dir_id(ROOT, folder)
            .unwrap_or_else(|| self.docs().put_dir(ROOT, folder));
        (id, file.to_owned())
    }
}

#[test]
fn saf_export_creates_then_updates_through_the_seam() {
    let mut w = World::new();
    let r1 = w.render("First.");
    assert_eq!(w.export(&r1).unwrap().action, ExportAction::Created);
    let (dir, file) = w.folder_and_file(&r1);
    assert_eq!(w.docs().names(&dir), std::slice::from_ref(&file));
    assert_eq!(
        w.docs().content(&dir, &file).unwrap(),
        r1.to_file().into_bytes()
    );
    let r2 = w.render("Second.");
    assert_eq!(w.export(&r2).unwrap().action, ExportAction::Updated);
    assert_eq!(
        w.docs().names(&dir),
        std::slice::from_ref(&file),
        "no temp or aside copy is left"
    );
    assert_eq!(
        w.docs().content(&dir, &file).unwrap(),
        r2.to_file().into_bytes()
    );
    assert_eq!(w.export(&r2).unwrap().action, ExportAction::Unchanged);
    assert!(
        w.docs().names(ROOT).iter().all(|n| n == "Meetings"),
        "no probe is left"
    );
}

#[test]
fn saf_export_finds_its_note_renamed_in_another_case() {
    let mut w = World::new();
    let r1 = w.render("First.");
    w.export(&r1).unwrap();
    let (dir, file) = w.folder_and_file(&r1);
    let lower = file.to_lowercase();
    assert_ne!(lower, file);
    w.docs().rename_raw(&dir, &file, &lower);
    let r2 = w.render("Second.");
    let report = w.export(&r2).unwrap();
    assert_eq!(report.action, ExportAction::Updated);
    assert_eq!(
        report.path, r1.path,
        "the recorded path still names the note"
    );
    assert_eq!(
        w.docs().names(&dir),
        std::slice::from_ref(&file),
        "one note, not a second"
    );
    assert_eq!(
        w.docs().content(&dir, &file).unwrap(),
        r2.to_file().into_bytes()
    );
}

#[test]
fn saf_export_moves_past_a_file_in_another_case() {
    let mut w = World::new();
    let r = w.render("First.");
    let (dir, file) = w.folder_and_file(&r);
    w.docs()
        .put_file(&dir, &file.to_lowercase(), b"the person's own file", 1);
    let report = w.export(&r).unwrap();
    assert_eq!(report.action, ExportAction::Created);
    let stem = file.strip_suffix(".md").unwrap();
    assert_eq!(report.path.as_str(), format!("Meetings/{stem} (2).md"));
    assert_eq!(
        w.docs().content(&dir, &file.to_lowercase()).unwrap(),
        b"the person's own file"
    );
    assert_eq!(
        w.export(&w.render("Second.")).unwrap().action,
        ExportAction::Updated
    );
    assert_eq!(w.docs().names(&dir).len(), 2);
}

#[test]
fn saf_export_moves_past_a_name_two_documents_share() {
    let mut w = World::new();
    let r = w.render("First.");
    let (dir, file) = w.folder_and_file(&r);
    w.docs().put_file(&dir, &file, b"one", 1);
    w.docs().put_file(&dir, &file, b"two", 1);
    let report = w.export(&r).unwrap();
    assert_eq!(report.action, ExportAction::Created);
    let stem = file.strip_suffix(".md").unwrap();
    assert_eq!(report.path.as_str(), format!("Meetings/{stem} (2).md"));
    assert_eq!(w.docs().names(&dir).len(), 3);
}

#[test]
fn saf_export_recovers_a_replace_stopped_between_its_renames() {
    let mut w = World::new();
    let r1 = w.render("First.");
    w.export(&r1).unwrap();
    let (dir, file) = w.folder_and_file(&r1);
    // A replace killed after moving the old note aside, before the temp took its name.
    w.docs()
        .rename_raw(&dir, &file, &format!(".{file}.1-0{ASIDE_SUFFIX}"));
    let r2 = w.render("Second.");
    assert_eq!(w.export(&r2).unwrap().action, ExportAction::Updated);
    assert_eq!(w.docs().names(&dir), std::slice::from_ref(&file));
    assert_eq!(
        w.docs().content(&dir, &file).unwrap(),
        r2.to_file().into_bytes()
    );
}

#[test]
fn saf_export_deletes_aside_copies_left_beside_the_note_whatever_their_age() {
    // A crash after the second rename: the new note is in place and the old copy is a
    // leftover. A rename keeps a document's time, so no age tells it apart; one that only
    // looks like an aside of this note (another note's) is left alone.
    let mut w = World::new();
    let r1 = w.render("First.");
    w.export(&r1).unwrap();
    let (dir, file) = w.folder_and_file(&r1);
    let old = format!(".{file}.1-0{ASIDE_SUFFIX}");
    let new = format!(".{file}.1-1{ASIDE_SUFFIX}");
    let other = format!(".{file}.B.md.1-0{ASIDE_SUFFIX}");
    let now = w.docs().now_ms();
    w.docs().put_file(&dir, &old, b"old", now - 10 * 60 * 1000);
    w.docs().put_file(&dir, &new, b"just now", now);
    w.docs().put_file(&dir, &other, b"another note's", now);
    let r2 = w.render("Second.");
    w.export(&r2).unwrap();
    assert_eq!(w.docs().names(&dir), [other, file]);
}

#[test]
fn saf_export_recovers_a_synced_note_with_no_record_stopped_between_its_renames() {
    // The note arrived by sync (this device holds no record of it) and a replace of it was
    // stopped after the old note went aside: the no-record arm reads the render's path
    // first, so it must be recovered before that read.
    let mut w = World::new();
    let r1 = w.render("First.");
    let (dir, file) = w.folder_and_file(&r1);
    w.docs().put_file(
        &dir,
        &format!(".{file}.7-3{ASIDE_SUFFIX}"),
        r1.to_file().as_bytes(),
        w.docs().now_ms(),
    );
    let r2 = w.render("Second.");
    let report = w.export(&r2).unwrap();
    assert_eq!(
        report.action,
        ExportAction::Updated,
        "this meeting's note, found"
    );
    assert_eq!(report.path, r1.path);
    assert_eq!(w.docs().names(&dir), std::slice::from_ref(&file));
    assert_eq!(
        w.docs().content(&dir, &file).unwrap(),
        r2.to_file().into_bytes()
    );
}
