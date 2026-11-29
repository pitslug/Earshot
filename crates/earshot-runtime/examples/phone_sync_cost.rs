//! `phone_sync_cost`: what a finished phone meeting costs to sync (T10.8, evaluation only).
//!
//! Two devices on an in-process relay (`LocalRelay`), on the production paths: setup with the
//! setup secret, join with a pairing code, voiceprint sync switched on on both, then
//! `SyncClient::tick` (production sealing, push, pull and `apply_remote`). The "phone" records
//! one in-person meeting of invented text and asks the "desktop" for its summary
//! (`offload::ask_for`); the desktop pulls it, claims the request, writes a summary and marks
//! the request done; the phone pulls that back. Every phase reports the requests, bytes each
//! way (from the sync client's own audit log) and wall time of its ticks, then projects them
//! onto a phone from the assumptions printed beside them (computed, never measured).
//!
//! The rows of a finished in-person phone meeting, as the app writes them:
//! - while recording: the meeting, its one mic track, its speaker rows, the people its voices
//!   are named after, and the live pass's segments (one per decoded stretch);
//! - the final pass's write transaction: the final segments (one `pass_run`), then the
//!   production `clear_replaced_text` and `send_lines_first`, which on the meeting's owner
//!   rewrite every live row replaced by a final line as a cleared tombstone (no text, words or
//!   speaker; docs/sync-spec.md 15.2);
//! - the colleagues' saved voices (voiceprint sync on), one centroid each, and the summary
//!   request. The user's own voice sample was saved and synced long before: it is pushed in a
//!   phase of its own before the meeting. Audio never syncs.
//!
//! Two scenarios: the phone first syncs after the meeting (`after_meeting`), or it synced while
//! recording, so the live rows went out with text and their cleared forms follow
//! (`synced_during_recording`).
//!
//! The desktop's claim and its summary with the request marked done are hand-written rows of
//! the production shapes (the production writers need a summary model and the offload host);
//! the sync they cause is the production path.
//!
//! ```text
//! cargo run --release -p earshot-runtime --example phone_sync_cost -- [--minutes 60]
//!     [--words-per-minute 150] [--words-per-final 20] [--words-per-live 40] [--voices 4]
//!     [--scratch <folder>]
//! ```
//!
//! Prints one JSON object of counts, sizes and times only (no row text) and exits non-zero
//! when any check fails.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use earshot_core::asr::{MeetingTime, Segment, Word};
use earshot_core::capture::TrackId;
use earshot_core::diar::{Embedding, EmbeddingModelId, SpeakerRole};
use earshot_core::identity::EntityId;
use earshot_core::model::{
    ClockDomain, Meeting, MeetingRepo, RequestState, SegmentRow, Speaker, Stamp, Summary,
    SummaryRequestRepo, Track, TranscriptPass,
};
use earshot_core::prompt::Template;
use earshot_core::summary::{ActionItem, Decision, NoteBullet, NoteSection, SummaryV1};
use earshot_core::voiceprint::{EnrolmentConfig, Person, SampleOrigin, VoiceprintRepo};
use earshot_net::AuditLog;
use earshot_runtime::Services;
use earshot_runtime::sync::{
    MemoryVault, SyncClient, SyncVault, join_with_code, offer_pairing_code, set_sync_voiceprints,
    set_up_first_device,
};
use earshot_store::{DataDir, Store, StoreError};
use earshot_sync_server::{Config, LocalRelay, Relay};
use rand_chacha::ChaCha8Rng;
use rand_core::{Rng, SeedableRng};
use serde_json::json;

const SECRET: &str = "an-invented-setup-secret-for-the-cost-run";
/// CAM++'s embedding length (`earshot_onnx::embed::CAMPPLUS_DIM`).
const EMBEDDING_DIM: usize = 512;
/// The shipped embedder's id, so sample rows carry the real model string.
const MODEL: &str = "campplus-en-voxceleb@357a834f702b";
/// The most ticks a phase may take before it must have settled.
const MAX_TICKS: usize = 10;
/// Invented vocabulary for the transcript (no names, no meeting content).
const VOCAB: &[&str] = &[
    "the", "we", "should", "invented", "release", "plan", "check", "next", "week", "budget", "and",
    "then", "maybe", "review", "draft", "sample", "numbers", "agree", "on", "it", "a", "to", "of",
    "that", "is", "for", "with", "update", "later", "today", "schedule", "item",
];

/// The sync engine's source, read for the push constants the figures depend on (they are
/// private to the engine, so they are read from the code rather than restated here).
const ENGINE_SOURCE: &str = include_str!("../src/sync/engine.rs");
/// The presence source, read for the padded presence size.
const PRESENCE_SOURCE: &str = include_str!("../src/sync/presence.rs");

/// The value of `const <name>: <type> = <value>;` in `source`, as written.
fn const_in(source: &str, name: &str) -> String {
    source
        .lines()
        .find_map(|l| {
            let at = l.find(&format!("const {name}:"))?;
            let rest = &l[at..];
            let v = rest.split('=').nth(1)?.trim().trim_end_matches(';').trim();
            Some(v.to_string())
        })
        .unwrap_or_else(|| panic!("no const {name} in the source"))
}

/// A temporary folder removed on drop.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp(scratch: &Path, tag: &str) -> TempDir {
    let dir = scratch.join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch folder");
    TempDir(dir)
}

struct Device {
    svc: Services,
    vault: Arc<MemoryVault>,
    _dir: TempDir,
}

fn device(scratch: &Path, tag: &str) -> Device {
    let dir = temp(scratch, tag);
    let data = DataDir::new(dir.0.join("data"));
    data.create().expect("data folder");
    let store = Store::open(&data.db_path()).expect("store");
    let svc = Services::new(store, data, Arc::new(earshot_net::SystemClock)).expect("services");
    Device {
        svc,
        vault: Arc::new(MemoryVault::default()),
        _dir: dir,
    }
}

impl Device {
    fn vault(&self) -> Arc<dyn SyncVault> {
        Arc::clone(&self.vault) as Arc<dyn SyncVault>
    }
}

/// The meeting's shape, from the command line.
#[derive(Clone, Copy)]
struct Shape {
    minutes: u64,
    words_per_minute: u64,
    words_per_final: usize,
    words_per_live: usize,
    voices: usize,
}

impl Shape {
    fn words(&self) -> usize {
        usize::try_from(self.minutes * self.words_per_minute).expect("word count")
    }
}

/// Invented words spread evenly over the meeting, each with a time and probability.
fn words(shape: &Shape, rng: &mut ChaCha8Rng) -> Vec<Word> {
    let n = shape.words();
    let span_ms = shape.minutes * 60_000;
    let step = span_ms / n.max(1) as u64;
    (0..n)
        .map(|i| {
            let w = VOCAB[(rng.next_u32() as usize) % VOCAB.len()];
            let start = i as u64 * step;
            let p = 0.6 + f32::from(u8::try_from(rng.next_u32() % 40).unwrap_or(0)) / 100.0;
            Word::new(w, start, start + step * 4 / 5, p)
        })
        .collect()
}

/// A unit embedding near a random centre: a voice's centroid.
fn centroid(rng: &mut ChaCha8Rng) -> Embedding {
    let mut v: Vec<f32> = (0..EMBEDDING_DIM)
        .map(|_| f32::from(u8::try_from(rng.next_u32() % 200).unwrap_or(0)) - 100.0)
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut().for_each(|x| *x /= norm);
    Embedding::new(EmbeddingModelId::new(MODEL), v)
}

/// Saves one voice (one centroid, one sample, as `edit::save_voice` and `my_voice` enrol).
fn save_voice(dev: &Device, person: EntityId, origin: SampleOrigin, seed: u64) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let embs = [centroid(&mut rng)];
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut rng,
    };
    earshot_core::voiceprint::enroll(
        &mut *store,
        person,
        &embs,
        Duration::from_secs(60),
        origin,
        &EnrolmentConfig::default(),
        &mut stamp,
    )
    .expect("enrol");
}

/// The user's own person and voice sample, saved and synced before any meeting.
fn own_voice(dev: &Device) -> EntityId {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(6);
    let me = {
        let mut db = dev.svc.store();
        let (store, hlc) = db.parts();
        let mut stamp = Stamp {
            clock: &*clock,
            hlc,
            rng: &mut rng,
        };
        let p = Person::new("Me", true, &mut stamp);
        store.put_person(p.clone()).expect("me");
        p.id
    };
    save_voice(dev, me, SampleOrigin::Own, 60);
    me
}

/// What the phone's recording wrote.
struct Recorded {
    meeting: EntityId,
    track: EntityId,
    speakers: Vec<EntityId>,
    colleagues: Vec<EntityId>,
    words: Vec<Word>,
    live: usize,
}

/// The rows written while recording: meeting, track, speakers, people, live segments.
fn record(dev: &Device, shape: &Shape, me: EntityId) -> Recorded {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(7);
    let all = words(shape, &mut rng);
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    let mut srng = ChaCha8Rng::seed_from_u64(8);
    let mut stamp = Stamp {
        clock: &*clock,
        hlc,
        rng: &mut srng,
    };
    let now = clock.now_unix_ms();
    let mut m = Meeting::new("Invented planning", now, 600, Template::General, &mut stamp);
    m.duration_ms = Some(shape.minutes * 60_000);
    let mic = Track::new(m.id, TrackId::Mic, None, ClockDomain::Replay, &mut stamp);
    store.put_meeting(m.clone()).expect("meeting");
    store.put_track(mic.clone()).expect("track");
    // Voices: the user (Me, their person existing) and colleagues named after new people.
    let mut speakers = Vec::new();
    let mut colleagues = Vec::new();
    for v in 0..shape.voices {
        let s = if v == 0 {
            Speaker::new(m.id, SpeakerRole::Me, "Me", Some(me), &mut stamp)
        } else {
            let name = format!("Invented colleague {v}");
            let p = Person::new(name.clone(), false, &mut stamp);
            store.put_person(p.clone()).expect("person");
            colleagues.push(p.id);
            Speaker::new(m.id, SpeakerRole::Room, name, Some(p.id), &mut stamp)
        };
        store.put_speaker(s.clone()).expect("speaker");
        speakers.push(s.id);
    }
    // The live pass's rows: one per decoded stretch, no speaker.
    let mut live = 0;
    for chunk in all.chunks(shape.words_per_live.max(1)) {
        let id = EntityId::generate(stamp.clock, &mut *stamp.rng);
        let seg = Segment::from_words(id, mic.id, chunk.to_vec(), MeetingTime::ZERO);
        let row = SegmentRow::new(m.id, TranscriptPass::Live, seg, stamp.hlc, stamp.clock);
        store.put_segment(row).expect("live segment");
        live += 1;
    }
    Recorded {
        meeting: m.id,
        track: mic.id,
        speakers,
        colleagues,
        words: all,
        live,
    }
}

/// The final pass's write transaction as production ends it: final rows of one `pass_run`,
/// then `clear_replaced_text` and `send_lines_first`. Returns (finals, cleared rows).
fn final_pass(dev: &Device, shape: &Shape, rec: &Recorded) -> (usize, usize) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(11);
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    store
        .transaction(|tx| -> Result<(usize, usize), StoreError> {
            let stamp = Stamp {
                clock: &*clock,
                hlc: &mut *hlc,
                rng: &mut rng,
            };
            let pass_run = EntityId::generate(stamp.clock, &mut *stamp.rng);
            let mut finals = 0;
            for (i, chunk) in rec.words.chunks(shape.words_per_final.max(1)).enumerate() {
                let id = EntityId::generate(stamp.clock, &mut *stamp.rng);
                let mut seg = Segment::from_words(id, rec.track, chunk.to_vec(), MeetingTime::ZERO);
                seg.speaker_id = Some(rec.speakers[i % rec.speakers.len()]);
                let mut row = SegmentRow::new(
                    rec.meeting,
                    TranscriptPass::Final,
                    seg,
                    stamp.hlc,
                    stamp.clock,
                );
                row.pass_run = Some(pass_run);
                tx.put_segment(row)?;
                finals += 1;
            }
            let cleared = tx.clear_replaced_text(rec.meeting, None, &mut *hlc, &*clock)?;
            tx.send_lines_first(&mut *hlc, &*clock)?;
            Ok((finals, cleared.rows))
        })
        .expect("final pass")
}

/// The desktop claims the request (the target's `Claimed` write).
fn claim(dev: &Device, meeting: EntityId) {
    set_request(dev, meeting, RequestState::Claimed);
}

fn set_request(dev: &Device, meeting: EntityId, state: RequestState) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut db = dev.svc.store();
    let (store, hlc) = db.parts();
    for mut r in store.summary_requests().expect("requests") {
        if r.meeting_id == meeting {
            r.state = state;
            r.meta.touch(hlc, &*clock);
            store.put_summary_request(r).expect("request");
        }
    }
}

/// An hour's summary of invented text (the shape a long meeting's summary takes), then the
/// request marked done (in the app, `store_summary_answering`'s one transaction).
fn summary_of(dev: &Device, meeting: EntityId) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(10);
    {
        let mut db = dev.svc.store();
        let (store, hlc) = db.parts();
        let finals: Vec<EntityId> = store
            .segments(meeting)
            .expect("segments")
            .into_iter()
            .filter(|r| r.pass == TranscriptPass::Final)
            .map(|r| r.segment.id)
            .collect();
        let cite = |i: usize| {
            vec![
                finals[(i * 7) % finals.len()],
                finals[(i * 7 + 3) % finals.len()],
            ]
        };
        let sentence = "An invented point about the release plan, its budget and the next review.";
        let summary = SummaryV1 {
            title: "Invented planning".into(),
            tldr: format!("{sentence} {sentence} {sentence}"),
            enhanced_notes: (0..6)
                .map(|h| NoteSection {
                    heading: format!("Invented topic {h}"),
                    bullets: (0..5)
                        .map(|b| NoteBullet {
                            text: sentence.into(),
                            source_segment_ids: cite(h * 5 + b),
                        })
                        .collect(),
                })
                .collect(),
            decisions: (0..8)
                .map(|i| Decision {
                    text: sentence.into(),
                    source_segment_ids: cite(100 + i),
                })
                .collect(),
            action_items: (0..12)
                .map(|i| ActionItem {
                    owner: format!("Invented colleague {}", i % 3 + 1),
                    task: sentence.into(),
                    due: Some("next week".into()),
                    source_segment_ids: cite(200 + i),
                })
                .collect(),
            open_questions: (0..5).map(|_| sentence.to_string()).collect(),
            topics: (0..6).map(|t| format!("Invented topic {t}")).collect(),
        };
        let mut stamp = Stamp {
            clock: &*clock,
            hlc,
            rng: &mut rng,
        };
        let s = Summary::new(meeting, Template::General, None, summary, &mut stamp);
        store.put_summary(s).expect("summary");
    }
    set_request(dev, meeting, RequestState::Done);
}

/// What one phase cost: ticks that moved rows, requests, bytes each way, wall time. The
/// trailing quiet tick (the one that found nothing) is not in it: see [`Phase::quiet`].
#[derive(Default, Clone, Copy)]
struct Cost {
    ticks: usize,
    requests: usize,
    sent: u64,
    received: u64,
    wall: Duration,
    rows_pushed: usize,
    rows_pulled: usize,
}

/// A phase and the quiet tick that ended it.
struct Phase {
    work: Cost,
    quiet: Cost,
    settled: bool,
}

fn audit_totals(log: &AuditLog) -> (usize, u64, u64) {
    let e = log.entries();
    (
        e.len(),
        e.iter().map(|x| x.request_bytes).sum(),
        e.iter().map(|x| x.response_bytes).sum(),
    )
}

/// One tick, measured.
fn one_tick(client: &SyncClient) -> Cost {
    let log = client.audit_log();
    let (r0, s0, b0) = audit_totals(&log);
    let start = Instant::now();
    let r = client.tick().expect("tick");
    let wall = start.elapsed();
    assert_eq!(log.dropped(), 0, "the audit log dropped entries");
    let (r1, s1, b1) = audit_totals(&log);
    Cost {
        ticks: 1,
        requests: r1 - r0,
        sent: s1 - s0,
        received: b1 - b0,
        wall,
        rows_pushed: r.pushed,
        rows_pulled: r.pulled,
    }
}

/// Ticks `client` until a tick moves nothing (pushes and pulls no row), measuring the ticks
/// that moved rows apart from that quiet one. `settled` is false when `MAX_TICKS` ran out.
fn settle(client: &SyncClient) -> Phase {
    let mut work = Cost::default();
    for _ in 0..MAX_TICKS {
        let t = one_tick(client);
        if t.rows_pushed + t.rows_pulled == 0 {
            return Phase {
                work,
                quiet: t,
                settled: true,
            };
        }
        work.ticks += 1;
        work.requests += t.requests;
        work.sent += t.sent;
        work.received += t.received;
        work.wall += t.wall;
        work.rows_pushed += t.rows_pushed;
        work.rows_pulled += t.rows_pulled;
    }
    Phase {
        work,
        quiet: Cost::default(),
        settled: false,
    }
}

/// Phone assumptions (unsourced judgements): CPU slowdown against this desktop, round trip,
/// connection setup, upload and download rate. Index 0 is the best case, 1 the worst.
const CPU_FACTORS: [f64; 2] = [4.0, 8.0];
const RTTS_MS: [f64; 2] = [50.0, 200.0];
/// Round trips to open one connection: DNS, TCP and a TLS 1.3 handshake.
const SETUP_RTTS: f64 = 3.0;
/// Mobile upload and download in Mbit/s.
const UP_MBIT: [f64; 2] = [5.0, 1.0];
const DOWN_MBIT: [f64; 2] = [20.0, 3.0];

/// The phone estimate for `c`: (best, worst) seconds, computed, never measured.
fn phone_estimate(c: &Cost) -> (f64, f64) {
    let at = |k: usize| {
        let cpu = c.wall.as_secs_f64() * CPU_FACTORS[k];
        let rtt = (SETUP_RTTS + c.requests as f64) * RTTS_MS[k] / 1000.0;
        let up = c.sent as f64 * 8.0 / (UP_MBIT[k] * 1e6);
        let down = c.received as f64 * 8.0 / (DOWN_MBIT[k] * 1e6);
        cpu + rtt + up + down
    };
    (at(0), at(1))
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn cost_json(c: &Cost) -> serde_json::Value {
    let (best, worst) = phone_estimate(c);
    json!({
        "ticks": c.ticks,
        "requests": c.requests,
        "bytes_sent": c.sent,
        "bytes_received": c.received,
        "rows_pushed": c.rows_pushed,
        "rows_pulled": c.rows_pulled,
        "desktop_wall_ms": (c.wall.as_secs_f64() * 1000.0).round(),
        "phone_estimate_s": { "best": round1(best), "worst": round1(worst) },
    })
}

fn phase_json(p: &Phase) -> serde_json::Value {
    json!({ "work": cost_json(&p.work), "quiet_tick": cost_json(&p.quiet), "settled": p.settled })
}

/// Collects failed checks by name.
#[derive(Default)]
struct Checks(Vec<String>);

impl Checks {
    fn expect(&mut self, ok: bool, what: &str) {
        if !ok {
            self.0.push(what.to_string());
        }
    }

    fn settled(&mut self, p: &Phase, what: &str) {
        self.expect(p.settled, &format!("{what}: never reached a quiet tick"));
    }
}

/// One scenario on a fresh relay and devices.
fn scenario(
    shape: &Shape,
    scratch: &Path,
    synced_during_recording: bool,
    checks: &mut Checks,
) -> serde_json::Value {
    let tag = if synced_during_recording {
        "during"
    } else {
        "after"
    };
    let relay_dir = temp(scratch, &format!("relay-{tag}"));
    let server = Relay::open(&Config {
        setup_secret: SECRET.into(),
        data: relay_dir.0.join("relay"),
        listen: "127.0.0.1:0".parse().expect("listen"),
    })
    .expect("relay");
    let relay = LocalRelay::start(server).expect("local relay");
    let url = relay.url();
    let desktop = device(scratch, &format!("desktop-{tag}"));
    let phone = device(scratch, &format!("phone-{tag}"));
    set_up_first_device(&desktop.svc, &*desktop.vault, &url, SECRET).expect("set up");
    let offer = offer_pairing_code(&desktop.svc, desktop.vault()).expect("pairing code");
    join_with_code(&phone.svc, &*phone.vault, &url, offer.code()).expect("join");
    drop(offer);
    set_sync_voiceprints(&desktop.svc, true).expect("voiceprints on (desktop)");
    set_sync_voiceprints(&phone.svc, true).expect("voiceprints on (phone)");
    let dc = SyncClient::new(desktop.svc.clone(), desktop.vault()).expect("desktop client");
    let pc = SyncClient::new(phone.svc.clone(), phone.vault()).expect("phone client");
    let s = settle(&dc);
    checks.settled(&s, &format!("{tag}: desktop start"));
    let s = settle(&pc);
    checks.settled(&s, &format!("{tag}: phone start"));

    // Long before: the user's own voice is saved and synced.
    let me = own_voice(&phone);
    let own = settle(&pc);
    checks.settled(&own, &format!("{tag}: own voice push"));
    let s = settle(&dc);
    checks.settled(&s, &format!("{tag}: desktop own voice pull"));

    // The meeting.
    let rec = record(&phone, shape, me);
    let during = synced_during_recording.then(|| {
        let p = settle(&pc);
        checks.settled(&p, &format!("{tag}: push while recording"));
        p
    });
    let (finals, cleared) = final_pass(&phone, shape, &rec);
    for (i, (p, s)) in rec.colleagues.iter().zip(&rec.speakers[1..]).enumerate() {
        let origin = SampleOrigin::Meeting {
            meeting: rec.meeting,
            speaker: *s,
        };
        save_voice(&phone, *p, origin, 70 + i as u64);
    }
    let target = desktop.svc.store().device();
    let asked = earshot_runtime::offload::ask_for(&phone.svc, rec.meeting, target).expect("ask");
    checks.expect(asked.is_some(), "the summary request was written");
    let queued = phone.svc.store().outbox_len().expect("outbox");
    let push = settle(&pc);
    checks.settled(&push, &format!("{tag}: push after the meeting"));
    let left = phone.svc.store().outbox_len().expect("outbox");
    checks.expect(
        left == 0,
        &format!("{tag}: phone outbox empty after the push"),
    );

    // The desktop pulls the meeting and claims the request.
    let desktop_pull = settle(&dc);
    checks.settled(&desktop_pull, &format!("{tag}: desktop pull"));
    let rows = desktop
        .svc
        .store()
        .segments(rec.meeting)
        .expect("desktop segments");
    let live_here: Vec<&SegmentRow> = rows
        .iter()
        .filter(|r| r.pass == TranscriptPass::Live)
        .collect();
    let finals_here = rows
        .iter()
        .filter(|r| r.pass == TranscriptPass::Final)
        .count();
    checks.expect(
        live_here.len() == rec.live && finals_here == finals,
        &format!("{tag}: desktop holds every live and final row sent"),
    );
    let live_cleared = live_here
        .iter()
        .filter(|r| r.segment.text.is_empty() && r.segment.words.is_empty())
        .count();
    checks.expect(
        live_cleared == rec.live,
        &format!("{tag}: every live row reached the desktop cleared"),
    );
    claim(&desktop, rec.meeting);
    let desktop_claim = settle(&dc);
    checks.settled(&desktop_claim, &format!("{tag}: desktop claim push"));
    // The phone hears the claim (while open; else it arrives with the summary).
    let claim_pull = settle(&pc);
    checks.settled(&claim_pull, &format!("{tag}: phone claim pull"));
    summary_of(&desktop, rec.meeting);
    let desktop_push = settle(&dc);
    checks.settled(&desktop_push, &format!("{tag}: desktop summary push"));

    // The phone pulls the summary back.
    let pull = settle(&pc);
    checks.settled(&pull, &format!("{tag}: phone summary pull"));
    let summary_here = phone
        .svc
        .store()
        .summaries(rec.meeting)
        .map(|s| s.iter().any(|x| !x.meta.deleted))
        .unwrap_or(false);
    checks.expect(
        summary_here,
        &format!("{tag}: the summary reached the phone"),
    );
    let done_here = phone
        .svc
        .store()
        .summary_requests()
        .map(|rs| {
            rs.iter()
                .any(|r| r.meeting_id == rec.meeting && r.state == RequestState::Done)
        })
        .unwrap_or(false);
    checks.expect(
        done_here,
        &format!("{tag}: the request reads done on the phone"),
    );

    // Presence: one beat as the app sends it while open.
    let log = pc.audit_log();
    let (r0, s0, b0) = audit_totals(&log);
    let start = Instant::now();
    pc.send_presence(false).expect("presence");
    let beat_wall = start.elapsed();
    let (r1, s1, b1) = audit_totals(&log);
    let beat = Cost {
        requests: r1 - r0,
        sent: s1 - s0,
        received: b1 - b0,
        wall: beat_wall,
        ..Cost::default()
    };
    let out = json!({
        "rows": {
            "meeting": 1,
            "tracks": 1,
            "speakers": rec.speakers.len(),
            "new_people": rec.colleagues.len(),
            "live_segments": rec.live,
            "live_cleared_by_final_pass": cleared,
            "final_segments": finals,
            "colleague_voice_samples": rec.colleagues.len(),
            "summary_requests": 1,
            "queued_on_phone_after_meeting": queued,
        },
        "phone_push_own_voice_earlier": phase_json(&own),
        "phone_push_while_recording": during.as_ref().map(phase_json),
        "phone_push_after_meeting": phase_json(&push),
        "desktop_pull_meeting": phase_json(&desktop_pull),
        "desktop_push_claim": phase_json(&desktop_claim),
        "phone_pull_claim": phase_json(&claim_pull),
        "desktop_push_summary": phase_json(&desktop_push),
        "phone_pull_summary": phase_json(&pull),
        "phone_presence_beat": cost_json(&beat),
    });
    drop(relay);
    out
}

/// `git describe`-style commit of the build, `-dirty` when the tree has changes.
fn commit() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let Some(hash) = run(&["rev-parse", "--short=12", "HEAD"]) else {
        return "unknown".into();
    };
    match run(&["status", "--porcelain"]) {
        Some(s) if s.is_empty() => hash,
        _ => format!("{hash}-dirty"),
    }
}

/// `t` as `YYYY-MM-DDTHH:MM:SSZ` (Howard Hinnant's civil-from-days).
fn utc(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn arg_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse().unwrap_or_else(|_| panic!("{name}: not a value")))
        .unwrap_or(default)
}

fn main() {
    let started = SystemTime::now();
    let shape = Shape {
        minutes: arg_or("--minutes", 60),
        words_per_minute: arg_or("--words-per-minute", 150),
        words_per_final: arg_or("--words-per-final", 20),
        words_per_live: arg_or("--words-per-live", 40),
        voices: arg_or("--voices", 4usize).max(1),
    };
    let scratch = arg_or(
        "--scratch",
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/phone-sync-cost")
            .display()
            .to_string(),
    );
    let scratch = PathBuf::from(scratch);
    std::fs::create_dir_all(&scratch).expect("scratch folder");
    let mut checks = Checks::default();
    let after = scenario(&shape, &scratch, false, &mut checks);
    let during = scenario(&shape, &scratch, true, &mut checks);
    let out = json!({
        "commit": commit(),
        "started_utc": utc(started),
        "host": {
            "arch": std::env::consts::ARCH,
            "os": std::env::consts::OS,
            "logical_cores": std::thread::available_parallelism().map_or(0, std::num::NonZero::get),
        },
        "shipped_constants": {
            "PUSH_PAGE": const_in(ENGINE_SOURCE, "PUSH_PAGE"),
            "PUSH_BYTES": const_in(ENGINE_SOURCE, "PUSH_BYTES"),
            "MAX_PULL_PAGES": const_in(ENGINE_SOURCE, "MAX_PULL_PAGES"),
            "PULL_DEFAULT": earshot_sync::wire::PULL_DEFAULT,
            "ENVELOPE_FORMAT": earshot_sync::ENVELOPE_FORMAT,
            "presence PADDED_LEN": const_in(PRESENCE_SOURCE, "PADDED_LEN"),
        },
        "simulated": {
            "minutes": shape.minutes,
            "words_per_minute": shape.words_per_minute,
            "words": shape.words(),
            "words_per_final_segment": shape.words_per_final,
            "words_per_live_segment": shape.words_per_live,
            "voices": shape.voices,
            "embedding_dim": EMBEDDING_DIM,
        },
        "after_meeting": after,
        "synced_during_recording": during,
        "phone_assumptions": {
            "cpu_factor": { "best": CPU_FACTORS[0], "worst": CPU_FACTORS[1] },
            "rtt_ms": { "best": RTTS_MS[0], "worst": RTTS_MS[1] },
            "setup_rtts_per_phase": SETUP_RTTS,
            "up_mbit_s": { "best": UP_MBIT[0], "worst": UP_MBIT[1] },
            "down_mbit_s": { "best": DOWN_MBIT[0], "worst": DOWN_MBIT[1] },
            "rule": "phone seconds = desktop wall x cpu factor + (3 setup round trips for one new connection per phase: DNS, TCP, TLS 1.3; then 1 per request, the connection kept) x rtt + bytes sent / upload + bytes received / download. Computed, never measured. Every factor is an unsourced judgement. The desktop wall includes the in-process relay's own work (its SQLite writes and fsyncs), so the CPU term is pessimistic. A phase's quiet tick (the tick that found nothing) is reported apart and is not in the phase's estimate.",
        },
        "not_simulated": "The desktop's Claimed and Done writes and its summary are hand-written rows of the production shapes (the production writers need a summary model and the offload host); the sync they cause is the production path. The phone's offload step and the desktop's helper step make no network calls of their own.",
        "failures": checks.0,
    });
    println!("{out}");
    if !checks.0.is_empty() {
        std::process::exit(1);
    }
}
