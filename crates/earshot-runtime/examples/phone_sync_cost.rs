//! `phone_sync_cost`: what a finished phone meeting costs to sync (T10.8, evaluation only).
//!
//! Two devices on an in-process relay (`LocalRelay`), on the production paths: setup with the
//! setup secret, join with a pairing code, voiceprint sync switched on on both, then
//! `SyncClient::tick` (production sealing, push, pull and `apply_remote`). The "phone" records
//! one in-person meeting of invented text and asks the "desktop" for its summary
//! (`offload::ask_for`); the desktop pulls it, writes a summary and marks the request done; the
//! phone pulls that back. Every phase reports the requests, bytes each way (from the sync
//! client's own audit log) and wall time of the phone's ticks, then the same phases are
//! projected onto a phone from the assumptions printed beside them.
//!
//! A finished in-person phone meeting's synced rows: the meeting, its one mic track, its
//! speaker rows, the live pass's segments (kept after the final pass), the final pass's
//! segments, the people its voices were named after, their voiceprints and voice samples
//! (voiceprint sync on), and the summary request. Audio never syncs.
//!
//! ```text
//! cargo run --release -p earshot-runtime --example phone_sync_cost -- [--minutes 60]
//!     [--words-per-minute 150] [--words-per-final 20] [--words-per-live 40] [--voices 4]
//! ```
//!
//! Prints one JSON object of counts, sizes and times only: no row text.

use std::sync::Arc;
use std::time::{Duration, Instant};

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
use earshot_store::{DataDir, Store};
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

/// A temporary folder removed on drop.
struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp(tag: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "earshot-phone-sync-cost-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp folder");
    TempDir(dir)
}

struct Device {
    svc: Services,
    vault: Arc<MemoryVault>,
    _dir: TempDir,
}

fn device(tag: &str) -> Device {
    let dir = temp(tag);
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

/// A unit embedding near `centre`: a voice's centroid.
fn embedding_near(centre: &[f32], rng: &mut ChaCha8Rng) -> Embedding {
    let mut v: Vec<f32> = centre
        .iter()
        .map(|c| c + (f32::from(u8::try_from(rng.next_u32() % 20).unwrap_or(0)) - 10.0) / 400.0)
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut().for_each(|x| *x /= norm);
    Embedding::new(EmbeddingModelId::new(MODEL), v)
}

/// What the phone holds after a finished in-person meeting: counts of each row kind written.
struct Written {
    meeting: EntityId,
    live: usize,
    finals: usize,
    speakers: usize,
    people: usize,
    prints: usize,
    samples: usize,
}

/// One finished in-person meeting on `dev`, every row a real store write.
fn finished_meeting(dev: &Device, shape: &Shape) -> Written {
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

    // Voices: the user (Me) and colleagues in the room, each named after a person.
    let mut speakers = Vec::new();
    let mut people = Vec::new();
    for v in 0..shape.voices {
        let (role, name, is_me) = if v == 0 {
            (SpeakerRole::Me, "Me".to_string(), true)
        } else {
            (SpeakerRole::Room, format!("Invented colleague {v}"), false)
        };
        let p = Person::new(name.clone(), is_me, &mut stamp);
        store.put_person(p.clone()).expect("person");
        let s = Speaker::new(m.id, role, name, Some(p.id), &mut stamp);
        store.put_speaker(s.clone()).expect("speaker");
        speakers.push(s);
        people.push(p);
    }

    // The live pass's rows (one per decoded stretch, no speaker) stay after the final pass.
    let mut live = 0;
    for chunk in all.chunks(shape.words_per_live.max(1)) {
        let id = EntityId::generate(stamp.clock, &mut *stamp.rng);
        let seg = Segment::from_words(id, mic.id, chunk.to_vec(), MeetingTime::ZERO);
        let row = SegmentRow::new(m.id, TranscriptPass::Live, seg, stamp.hlc, stamp.clock);
        store.put_segment(row).expect("live segment");
        live += 1;
    }
    // The final pass's rows, each labelled with a speaker in turn.
    let mut finals = 0;
    for (i, chunk) in all.chunks(shape.words_per_final.max(1)).enumerate() {
        let id = EntityId::generate(stamp.clock, &mut *stamp.rng);
        let mut seg = Segment::from_words(id, mic.id, chunk.to_vec(), MeetingTime::ZERO);
        seg.speaker_id = Some(speakers[i % speakers.len()].id);
        let row = SegmentRow::new(m.id, TranscriptPass::Final, seg, stamp.hlc, stamp.clock);
        store.put_segment(row).expect("final segment");
        finals += 1;
    }

    // Saved voices: one enrolment each (the user's own sample, colleagues from this meeting).
    let mut erng = ChaCha8Rng::seed_from_u64(9);
    let config = EnrolmentConfig::default();
    for (p, s) in people.iter().zip(&speakers) {
        let centre: Vec<f32> = (0..EMBEDDING_DIM)
            .map(|_| f32::from(u8::try_from(erng.next_u32() % 200).unwrap_or(0)) - 100.0)
            .collect();
        // One centroid per voice, as `edit::save_voice` and `my_voice` enrol (one sample each).
        let embs = [embedding_near(&centre, &mut erng)];
        let origin = if p.is_me {
            SampleOrigin::Own
        } else {
            SampleOrigin::Meeting {
                meeting: m.id,
                speaker: s.id,
            }
        };
        earshot_core::voiceprint::enroll(
            &mut *store,
            p.id,
            &embs,
            Duration::from_secs(60),
            origin,
            &config,
            &mut stamp,
        )
        .expect("enrol");
    }
    let model = EmbeddingModelId::new(MODEL);
    let prints = store.voiceprints(&model).expect("prints").len();
    let samples = store.samples(&model).expect("samples").len();
    Written {
        meeting: m.id,
        live,
        finals,
        speakers: speakers.len(),
        people: people.len(),
        prints,
        samples,
    }
}

/// An hour's summary of invented text: the shape a long meeting's summary takes.
fn summary_of(dev: &Device, meeting: EntityId) {
    let clock = Arc::clone(&dev.svc.clock);
    let mut rng = ChaCha8Rng::seed_from_u64(10);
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
    // The target marks the request done (in the app, `store_summary_answering`'s transaction).
    for mut r in store.summary_requests().expect("requests") {
        if r.meeting_id == meeting {
            r.state = RequestState::Done;
            r.meta.touch(stamp.hlc, stamp.clock);
            store.put_summary_request(r).expect("request");
        }
    }
}

/// What one phase cost the phone: ticks, requests, bytes each way, wall time.
#[derive(Default, Clone, Copy)]
struct Cost {
    ticks: usize,
    requests: usize,
    sent: u64,
    received: u64,
    wall: Duration,
    rows_pushed: usize,
    rows_written: usize,
}

fn audit_totals(log: &AuditLog) -> (usize, u64, u64) {
    let e = log.entries();
    (
        e.len(),
        e.iter().map(|x| x.request_bytes).sum(),
        e.iter().map(|x| x.response_bytes).sum(),
    )
}

/// Ticks `client` until a tick moves nothing, measuring it.
fn settle(client: &SyncClient) -> Cost {
    let log = client.audit_log();
    let (r0, s0, b0) = audit_totals(&log);
    let mut cost = Cost::default();
    let start = Instant::now();
    for _ in 0..MAX_TICKS {
        let r = client.tick().expect("tick");
        cost.ticks += 1;
        cost.rows_pushed += r.pushed;
        cost.rows_written += r.written;
        if r.pushed + r.written == 0 && cost.ticks > 1 {
            break;
        }
        if r.pushed + r.written == 0 {
            // A first tick that moved nothing is the whole phase.
            break;
        }
    }
    cost.wall = start.elapsed();
    assert_eq!(log.dropped(), 0, "the audit log dropped entries");
    let (r1, s1, b1) = audit_totals(&log);
    cost.requests = r1 - r0;
    cost.sent = s1 - s0;
    cost.received = b1 - b0;
    cost
}

/// A single tick (the cost of a sync pass that finds nothing new), measured.
fn one_tick(client: &SyncClient) -> Cost {
    let log = client.audit_log();
    let (r0, s0, b0) = audit_totals(&log);
    let start = Instant::now();
    let r = client.tick().expect("tick");
    let wall = start.elapsed();
    let (r1, s1, b1) = audit_totals(&log);
    Cost {
        ticks: 1,
        requests: r1 - r0,
        sent: s1 - s0,
        received: b1 - b0,
        wall,
        rows_pushed: r.pushed,
        rows_written: r.written,
    }
}

/// Phone assumptions: CPU slowdown against this desktop, round trip, upload and download rate.
const CPU_FACTORS: [f64; 2] = [4.0, 8.0];
const RTTS_MS: [f64; 2] = [50.0, 200.0];
/// Mobile upload and download in Mbit/s: (good, poor).
const UP_MBIT: [f64; 2] = [5.0, 1.0];
const DOWN_MBIT: [f64; 2] = [20.0, 3.0];

/// The phone estimate for `c`: (best, worst) seconds. Computed, never measured: the desktop's
/// wall time (which includes the in-process relay's own work) times the CPU factor, plus one
/// round trip per request, plus bytes over the link.
fn phone_estimate(c: &Cost) -> (f64, f64) {
    let at = |k: usize| {
        let cpu = c.wall.as_secs_f64() * CPU_FACTORS[k];
        let rtt = c.requests as f64 * RTTS_MS[k] / 1000.0;
        let up = c.sent as f64 * 8.0 / (UP_MBIT[k] * 1e6);
        let down = c.received as f64 * 8.0 / (DOWN_MBIT[k] * 1e6);
        cpu + rtt + up + down
    };
    (at(0), at(1))
}

fn cost_json(c: &Cost) -> serde_json::Value {
    let (best, worst) = phone_estimate(c);
    json!({
        "ticks": c.ticks,
        "requests": c.requests,
        "bytes_sent": c.sent,
        "bytes_received": c.received,
        "rows_pushed": c.rows_pushed,
        "rows_written_here": c.rows_written,
        "desktop_wall_ms": (c.wall.as_secs_f64() * 1000.0).round(),
        "phone_estimate_s": { "best": (best * 10.0).round() / 10.0, "worst": (worst * 10.0).round() / 10.0 },
    })
}

fn arg_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse().unwrap_or_else(|_| panic!("{name}: not a number")))
        .unwrap_or(default)
}

fn main() {
    let shape = Shape {
        minutes: arg_or("--minutes", 60),
        words_per_minute: arg_or("--words-per-minute", 150),
        words_per_final: arg_or("--words-per-final", 20),
        words_per_live: arg_or("--words-per-live", 40),
        voices: arg_or("--voices", 4usize).max(1),
    };
    let relay_dir = temp("relay");
    let server = Relay::open(&Config {
        setup_secret: SECRET.into(),
        data: relay_dir.0.join("relay"),
        listen: "127.0.0.1:0".parse().expect("listen"),
    })
    .expect("relay");
    let relay = LocalRelay::start(server).expect("local relay");
    let url = relay.url();

    let desktop = device("desktop");
    let phone = device("phone");
    set_up_first_device(&desktop.svc, &*desktop.vault, &url, SECRET).expect("set up");
    let offer = offer_pairing_code(&desktop.svc, desktop.vault()).expect("pairing code");
    join_with_code(&phone.svc, &*phone.vault, &url, offer.code()).expect("join");
    drop(offer);
    set_sync_voiceprints(&desktop.svc, true).expect("voiceprints on (desktop)");
    set_sync_voiceprints(&phone.svc, true).expect("voiceprints on (phone)");
    let dc = SyncClient::new(desktop.svc.clone(), desktop.vault()).expect("desktop client");
    let pc = SyncClient::new(phone.svc.clone(), phone.vault()).expect("phone client");
    // Both start settled, so the phases below measure only the meeting.
    settle(&dc);
    settle(&pc);
    let idle = one_tick(&pc);

    // (a) The phone finishes a meeting and asks the desktop for its summary.
    let written = finished_meeting(&phone, &shape);
    let target = desktop.svc.store().device();
    earshot_runtime::offload::ask_for(&phone.svc, written.meeting, target)
        .expect("ask")
        .expect("a request was written");
    let queued = phone.svc.store().outbox_len().expect("outbox");
    let push = settle(&pc);
    let left = phone.svc.store().outbox_len().expect("outbox");

    // The desktop pulls it, writes the summary and pushes it with the request marked done.
    let desktop_pull = settle(&dc);
    let reached = desktop
        .svc
        .store()
        .segments(written.meeting)
        .map(|s| s.len())
        .unwrap_or(0);
    summary_of(&desktop, written.meeting);
    let desktop_push = settle(&dc);

    // (b) The phone pulls the summary back.
    let pull = settle(&pc);
    let summary_here = phone
        .svc
        .store()
        .summaries(written.meeting)
        .map(|s| s.iter().any(|x| !x.meta.deleted))
        .unwrap_or(false);
    let done_here = phone
        .svc
        .store()
        .summary_requests()
        .map(|rs| rs.iter().any(|r| r.state == RequestState::Done))
        .unwrap_or(false);

    // Presence: one beat as the app sends it while open.
    let log = pc.audit_log();
    let (r0, s0, b0) = audit_totals(&log);
    let start = Instant::now();
    pc.send_presence(false).expect("presence");
    let beat_wall = start.elapsed();
    let (r1, s1, b1) = audit_totals(&log);
    let beat = Cost {
        ticks: 0,
        requests: r1 - r0,
        sent: s1 - s0,
        received: b1 - b0,
        wall: beat_wall,
        ..Cost::default()
    };

    let out = json!({
        "simulated": {
            "minutes": shape.minutes,
            "words_per_minute": shape.words_per_minute,
            "words": shape.words(),
            "words_per_final_segment": shape.words_per_final,
            "words_per_live_segment": shape.words_per_live,
            "rows": {
                "meeting": 1,
                "tracks": 1,
                "speakers": written.speakers,
                "live_segments": written.live,
                "final_segments": written.finals,
                "people": written.people,
                "voiceprints": written.prints,
                "voice_samples": written.samples,
                "summary_requests": 1,
            },
            "rows_queued_on_phone": queued,
            "embedding_dim": EMBEDDING_DIM,
        },
        "phone_push_meeting_and_request": cost_json(&push),
        "phone_pull_summary": cost_json(&pull),
        "phone_idle_tick": cost_json(&idle),
        "phone_presence_beat": cost_json(&beat),
        "desktop_pull_meeting": cost_json(&desktop_pull),
        "desktop_push_summary": cost_json(&desktop_push),
        "checks": {
            "phone_outbox_left": left,
            "desktop_segments_received": reached,
            "summary_reached_phone": summary_here,
            "request_done_on_phone": done_here,
        },
        "phone_assumptions": {
            "cpu_factor": { "best": CPU_FACTORS[0], "worst": CPU_FACTORS[1] },
            "rtt_ms": { "best": RTTS_MS[0], "worst": RTTS_MS[1] },
            "up_mbit_s": { "best": UP_MBIT[0], "worst": UP_MBIT[1] },
            "down_mbit_s": { "best": DOWN_MBIT[0], "worst": DOWN_MBIT[1] },
            "rule": "desktop wall time x cpu factor + requests x rtt + bytes over the link; computed, not measured; the wall time includes the in-process relay's own work",
        },
    });
    println!("{out}");
    drop(relay);
}
