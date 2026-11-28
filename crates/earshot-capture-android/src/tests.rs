//! Host-side tests of the capture queue, the source and the session registry (no JNI).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use earshot_core::audio::{SampleRate, i16_to_f32};
use earshot_core::capture::{
    AudioSource, CaptureEvent, DeviceTime, Discontinuity, DiscontinuityKind, EndOfStream,
    EndReason, MONO, SourceStatus, TrackId,
};

use super::*;

const SR: u32 = 48_000;
/// 10 ms at 48 kHz.
const PF: usize = 480;
/// 10 ms in nanoseconds.
const PN: i64 = 10_000_000;
/// The session origin, in nanoseconds of the monotonic clock.
const T0: i64 = 5_000_000_000;

fn rate() -> SampleRate {
    SampleRate::new(SR).unwrap()
}

fn origin() -> DeviceTime {
    DeviceTime::from_nanos(T0 as u64)
}

fn at(nanos: i64) -> DeviceTime {
    DeviceTime::from_nanos(nanos as u64)
}

/// `n` PCM16 samples counting up from `from`.
fn pcm(from: i16, n: usize) -> Vec<i16> {
    (0..n).map(|k| from.wrapping_add(k as i16)).collect()
}

fn as_f32(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().copied().map(i16_to_f32).collect()
}

/// A chunk with no horizon (the JNI entry passes the clock; host tests choose).
fn send(p: &Producer, pcm: &[i16], time_nanos: i64) -> bool {
    p.chunk(pcm, time_nanos, None)
}

fn fresh() -> (Registry, AndroidSource, Producer) {
    let reg = Registry::new();
    let (source, id) = reg.begin(rate(), origin()).unwrap();
    let producer = reg.producer(id).expect("a begun session has a producer");
    (reg, source, producer)
}

/// Pumps until the source says it is idle or ended, collecting every event and any error.
fn drain(source: &mut AndroidSource) -> (Vec<CaptureEvent>, Vec<CaptureError>, SourceStatus) {
    let mut events = Vec::new();
    let mut errors = Vec::new();
    for _ in 0..16 {
        match source.pump(&mut events) {
            Ok(SourceStatus::Delivered) => {}
            Ok(status) => return (events, errors, status),
            Err(e) => errors.push(e),
        }
    }
    panic!("the source never went idle: {events:?}");
}

fn frames(events: &[CaptureEvent]) -> Vec<(DeviceTime, Vec<f32>)> {
    events
        .iter()
        .filter_map(|e| match e {
            CaptureEvent::Frames {
                track,
                device_ts,
                frames,
            } => {
                assert_eq!(*track, TrackId::Mic, "the only track is the mic");
                Some((*device_ts, frames.clone()))
            }
            _ => None,
        })
        .collect()
}

fn data_lost(events: &[CaptureEvent]) -> Vec<DeviceTime> {
    events
        .iter()
        .filter_map(|e| match e {
            CaptureEvent::Discontinuity {
                discontinuity:
                    Discontinuity {
                        at,
                        kind: DiscontinuityKind::DataLost,
                    },
                ..
            } => Some(*at),
            _ => None,
        })
        .collect()
}

fn ends(events: &[CaptureEvent]) -> Vec<EndOfStream> {
    events
        .iter()
        .filter_map(|e| match e {
            CaptureEvent::End(end) => Some(end.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn capture_session_is_one_mono_mic_at_the_origin() {
    let (_reg, source, _p) = fresh();
    let session = source.session();
    assert_eq!(session.origin, origin());
    assert_eq!(session.mic.rate, rate());
    assert_eq!(session.mic.channels, MONO);
    assert!(session.reference.is_none(), "no reference track on Android");
}

#[test]
fn capture_chunks_arrive_at_their_timestamps_as_mono_frames() {
    let (_reg, mut source, p) = fresh();
    let mut sent = Vec::new();
    for i in 0..3 {
        let chunk = pcm(i as i16 * 1000, PF);
        assert!(send(&p, &chunk, T0 + i * PN));
        sent.push(chunk);
    }
    let (events, errors, status) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(status, SourceStatus::Idle);
    let f = frames(&events);
    assert_eq!(f.len(), 3);
    for (i, ((ts, x), chunk)) in f.iter().zip(&sent).enumerate() {
        assert_eq!(*ts, at(T0 + i as i64 * PN));
        assert_eq!(
            x,
            &as_f32(chunk),
            "one sample per frame, converted from PCM16"
        );
    }
    assert!(ends(&events).is_empty());
}

#[test]
fn capture_pump_with_nothing_queued_is_idle_and_delivers_nothing() {
    let (_reg, mut source, _p) = fresh();
    let mut events = Vec::new();
    assert_eq!(source.pump(&mut events).unwrap(), SourceStatus::Idle);
    assert!(events.is_empty());
}

#[test]
fn capture_first_chunk_is_trimmed_to_the_origin() {
    let (_reg, mut source, p) = fresh();
    // Wholly before the origin: dropped.
    send(&p, &pcm(0, PF), T0 - 2 * PN);
    // Straddles the origin by 5 ms (240 frames).
    let straddle = pcm(0, PF);
    send(&p, &straddle, T0 - PN / 2);
    let (events, _, _) = drain(&mut source);
    let f = frames(&events);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].0, origin(), "frame 0 sits exactly at the origin");
    assert_eq!(f[0].1, as_f32(&straddle[240..]));
}

#[test]
fn capture_late_first_chunk_keeps_its_timestamp() {
    let (_reg, mut source, p) = fresh();
    send(&p, &pcm(0, PF), T0 + 100 * PN);
    let (events, _, _) = drain(&mut source);
    assert_eq!(frames(&events)[0].0, at(T0 + 100 * PN), "a gap is legal");
}

#[test]
fn capture_chunk_without_a_timestamp_goes_to_the_previous_end() {
    let (_reg, mut source, p) = fresh();
    send(&p, &pcm(0, PF), NO_TIMESTAMP);
    send(&p, &pcm(0, PF), T0 + 3 * PN);
    send(&p, &pcm(0, PF), NO_TIMESTAMP);
    let (events, _, _) = drain(&mut source);
    let ts: Vec<_> = frames(&events).iter().map(|f| f.0).collect();
    assert_eq!(ts, vec![origin(), at(T0 + 3 * PN), at(T0 + 4 * PN)]);
}

#[test]
fn capture_timestamps_never_go_backwards() {
    let (_reg, mut source, p) = fresh();
    send(&p, &pcm(0, PF), T0 + 5 * PN);
    send(&p, &pcm(0, PF), T0 + PN); // before the previous start
    send(&p, &pcm(0, PF), T0 + 6 * PN); // exactly at the previous (restamped) start
    // 0.1 ms before the previous chunk's end, after its start: timestamp jitter, not repeated
    // audio, so it keeps its stamp and every frame (the WASAPI emitter's rule).
    send(&p, &pcm(0, PF), T0 + 8 * PN - 100_000);
    let (events, _, _) = drain(&mut source);
    let f = frames(&events);
    let ts: Vec<_> = f.iter().map(|f| f.0).collect();
    assert_eq!(
        ts,
        vec![
            at(T0 + 5 * PN),
            at(T0 + 6 * PN),
            at(T0 + 7 * PN),
            at(T0 + 8 * PN - 100_000)
        ]
    );
    assert!(ts.windows(2).all(|w| w[0] < w[1]), "{ts:?}");
    assert!(
        f.iter().all(|f| f.1.len() == PF),
        "never trimmed after the first"
    );
}

#[test]
fn capture_empty_chunks_are_ignored() {
    let (_reg, mut source, p) = fresh();
    assert!(!send(&p, &[], T0));
    let (events, _, status) = drain(&mut source);
    assert!(events.is_empty());
    assert_eq!(status, SourceStatus::Idle);
}

#[test]
fn capture_queue_past_its_cap_drops_frames_then_marks_the_loss() {
    let (_reg, mut source, p) = fresh();
    let cap = queue_limit(rate());
    assert_eq!(cap, QUEUE_CAP.as_secs() * u64::from(SR));
    // Fill to the cap exactly in one-second chunks: all kept.
    let second = SR as usize;
    let mut t = T0;
    for _ in 0..QUEUE_CAP.as_secs() {
        assert!(send(&p, &pcm(0, second), t));
        t += 1_000_000_000;
    }
    // One more chunk passes the cap: dropped, and so is everything until the queue halves.
    assert!(!send(&p, &pcm(0, PF), t), "past the cap");
    t += PN;
    let (events, errors, _) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(frames(&events).len(), QUEUE_CAP.as_secs() as usize);
    assert!(
        data_lost(&events).is_empty(),
        "the loss is marked on the next frames"
    );
    // The consumer drained the queue: the next chunk is kept, preceded by one DataLost at its
    // own time.
    assert!(send(&p, &pcm(0, PF), t));
    assert!(send(&p, &pcm(0, PF), t + PN));
    let (events, _, _) = drain(&mut source);
    assert_eq!(data_lost(&events), vec![at(t)]);
    assert!(matches!(
        events[0],
        CaptureEvent::Discontinuity {
            track: TrackId::Mic,
            ..
        }
    ));
    assert_eq!(frames(&events).len(), 2);
}

#[test]
fn capture_queue_resumes_only_below_half_its_cap() {
    let (_reg, mut source, p) = fresh();
    let half = (queue_limit(rate()) / 2) as usize;
    // Just over half, then enough to pass the cap.
    assert!(send(&p, &pcm(0, half + 1), T0));
    assert!(!send(&p, &pcm(0, half), T0 + 1));
    // Still above half: dropped although the cap itself would allow it.
    assert!(!send(&p, &pcm(0, PF), T0 + 2));
    let (events, _, _) = drain(&mut source);
    assert_eq!(frames(&events).len(), 1);
    assert!(send(&p, &pcm(0, PF), T0 + 3_000_000_000_000));
}

#[test]
fn capture_stop_flushes_what_was_captured_then_ends_once() {
    let (reg, mut source, p) = fresh();
    send(&p, &pcm(0, PF), T0);
    source.stop();
    // A chunk that comes after the stop (the service had not seen it yet) is dropped.
    assert!(!send(&p, &pcm(0, PF), T0 + PN));
    let (events, errors, status) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(status, SourceStatus::Ended);
    assert_eq!(frames(&events).len(), 1);
    assert_eq!(
        ends(&events),
        vec![EndOfStream {
            at: at(T0 + PN),
            reason: EndReason::Stopped,
        }]
    );
    assert!(
        matches!(events.last(), Some(CaptureEvent::End(_))),
        "the end is last"
    );
    // Later pumps deliver nothing.
    let mut more = Vec::new();
    assert_eq!(source.pump(&mut more).unwrap(), SourceStatus::Ended);
    assert!(more.is_empty());
    // The session left the registry: a new one may begin.
    assert!(reg.producer(p.id()).is_none());
    assert!(reg.begin(rate(), origin()).is_ok());
}

#[test]
fn capture_stop_before_any_audio_ends_at_the_origin() {
    let (_reg, mut source, _p) = fresh();
    source.stop();
    let (events, _, status) = drain(&mut source);
    assert_eq!(status, SourceStatus::Ended);
    assert_eq!(
        ends(&events),
        vec![EndOfStream {
            at: origin(),
            reason: EndReason::Stopped,
        }]
    );
}

#[test]
fn capture_stop_during_a_chunk_keeps_the_chunk_whole_or_drops_it_whole() {
    // The producer copies a chunk and queues it under the queue's lock, and the stop closes the
    // queue under the same lock: a chunk racing a stop is either all in before the end or all
    // out. Both sides start together on a barrier; the race runs until both outcomes were seen
    // (a bound for a failing case only).
    const N: usize = 48;
    let (mut kept_seen, mut dropped_seen) = (false, false);
    for _ in 0..100_000 {
        let (_reg, mut source, p) = fresh();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let theirs = std::sync::Arc::clone(&barrier);
        let sender = std::thread::spawn(move || {
            theirs.wait();
            send(&p, &pcm(7, N), T0)
        });
        barrier.wait();
        source.stop();
        let kept = sender.join().unwrap();
        let (events, _, status) = drain(&mut source);
        assert_eq!(status, SourceStatus::Ended);
        let f = frames(&events);
        if kept {
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].1, as_f32(&pcm(7, N)), "whole");
            kept_seen = true;
        } else {
            assert!(f.is_empty());
            dropped_seen = true;
        }
        assert_eq!(ends(&events).len(), 1);
        if kept_seen && dropped_seen {
            return;
        }
    }
    panic!("the race never showed both outcomes: kept {kept_seen}, dropped {dropped_seen}");
}

#[test]
fn capture_failure_is_reported_once_then_the_end_follows() {
    let (_reg, mut source, p) = fresh();
    send(&p, &pcm(0, PF), T0);
    p.failed(FAIL_READ);
    // Nothing after the failure is kept.
    assert!(!send(&p, &pcm(0, PF), T0 + PN));
    let (events, errors, status) = drain(&mut source);
    assert_eq!(errors, vec![CaptureError::ReadFailed]);
    assert_eq!(status, SourceStatus::Ended);
    assert_eq!(
        frames(&events).len(),
        1,
        "captured audio is delivered first"
    );
    assert_eq!(
        ends(&events),
        vec![EndOfStream {
            at: at(T0 + PN),
            reason: EndReason::Failed,
        }]
    );
    // A stop after the failure changes nothing.
    source.stop();
    let mut more = Vec::new();
    assert_eq!(source.pump(&mut more).unwrap(), SourceStatus::Ended);
    assert!(more.is_empty());
}

#[test]
fn capture_a_failure_after_the_stop_is_ignored() {
    let (_reg, mut source, p) = fresh();
    source.stop();
    p.failed(FAIL_SERVICE_ENDED);
    let (events, errors, _) = drain(&mut source);
    assert!(
        errors.is_empty(),
        "the service ending after our own stop is not a failure"
    );
    assert_eq!(ends(&events)[0].reason, EndReason::Stopped);
}

#[test]
fn capture_only_the_first_failure_counts() {
    let (_reg, mut source, p) = fresh();
    p.failed(FAIL_RECORDER);
    p.failed(FAIL_READ);
    let (events, errors, _) = drain(&mut source);
    assert_eq!(errors, vec![CaptureError::RecorderUnavailable]);
    assert_eq!(ends(&events).len(), 1);
}

#[test]
fn capture_failure_codes_map_to_errors() {
    assert_eq!(
        CaptureError::from_code(FAIL_RECORDER),
        CaptureError::RecorderUnavailable
    );
    assert_eq!(CaptureError::from_code(FAIL_READ), CaptureError::ReadFailed);
    assert_eq!(
        CaptureError::from_code(FAIL_SERVICE_ENDED),
        CaptureError::ServiceEnded
    );
    assert_eq!(
        CaptureError::from_code(FAIL_FOREGROUND),
        CaptureError::ForegroundRefused
    );
    assert_eq!(
        CaptureError::from_code(FAIL_BUSY),
        CaptureError::ServiceBusy
    );
    assert_eq!(CaptureError::from_code(99), CaptureError::Unknown(99));
    // The Kotlin service's constants are pinned against these by earshot-android's
    // `android_pins` tests.
}
#[test]
fn capture_registry_holds_one_session_at_a_time() {
    let reg = Registry::new();
    let (first, id) = reg.begin(rate(), origin()).unwrap();
    assert!(matches!(reg.begin(rate(), origin()), Err(Busy)));
    assert!(reg.producer(id).is_some());
    // An id that is not the active session's reaches nothing (a stale service).
    assert!(reg.producer(SessionId::from_raw(id.raw() + 1)).is_none());
    assert!(reg.producer(SessionId::from_raw(0)).is_none());
    assert!(reg.producer(SessionId::from_raw(-1)).is_none());
    drop(first);
    assert!(
        reg.producer(id).is_none(),
        "a dropped source leaves the registry"
    );
    let (_second, id2) = reg.begin(rate(), origin()).unwrap();
    assert_ne!(id, id2, "ids are never reused");
    assert!(id2.raw() > 0);
}

#[test]
fn capture_a_stale_producer_reaches_nothing_after_the_source_is_gone() {
    let (_reg, source, p) = fresh();
    drop(source);
    assert!(!send(&p, &pcm(0, PF), T0), "closed on drop");
}

#[test]
fn capture_stopper_runs_once_on_stop_or_drop() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let reg = Registry::new();
    let (source, _id) = reg.begin(rate(), origin()).unwrap();
    let c = Arc::clone(&calls);
    let mut source = source.with_stopper(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    source.stop();
    source.stop();
    drop(source);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Dropped without a stop: still once.
    let (source, _id) = reg.begin(rate(), origin()).unwrap();
    let c = Arc::clone(&calls);
    drop(source.with_stopper(move || {
        c.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // A source that already ended on a failure still tells the service to stop.
    let (source, id) = reg.begin(rate(), origin()).unwrap();
    let c = Arc::clone(&calls);
    let mut source = source.with_stopper(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    reg.producer(id).unwrap().failed(FAIL_READ);
    let _ = drain(&mut source);
    drop(source);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn capture_a_stamp_past_the_horizon_is_no_timestamp() {
    // One bad stamp (later than the clock when the chunk arrived) must not move the rest of
    // the meeting: it goes to the previous end, and the next good stamp is believed again.
    let (_reg, mut source, p) = fresh();
    assert!(p.chunk(&pcm(0, PF), T0, Some(at(T0 + PN))));
    let bogus = T0 + 3_600 * 1_000_000_000;
    assert!(p.chunk(&pcm(0, PF), bogus, Some(at(T0 + 2 * PN))));
    assert!(p.chunk(&pcm(0, PF), T0 + 2 * PN, Some(at(T0 + 3 * PN))));
    // A stamp exactly at the horizon is believed.
    assert!(p.chunk(&pcm(0, PF), T0 + 5 * PN, Some(at(T0 + 5 * PN))));
    let (events, _, _) = drain(&mut source);
    let ts: Vec<_> = frames(&events).iter().map(|f| f.0).collect();
    assert_eq!(
        ts,
        vec![at(T0), at(T0 + PN), at(T0 + 2 * PN), at(T0 + 5 * PN)]
    );
}

#[test]
fn capture_a_loss_whose_chunk_was_trimmed_away_marks_the_next_kept_frames() {
    // Fill the queue with chunks stamped before the origin, pass the cap, drain, and send a
    // chunk that is still before the origin: its loss waits for the first kept frames.
    let (_reg, mut source, p) = fresh();
    let second = SR as usize;
    // 4 s before the origin: a one-second chunk there is wholly trimmed.
    let early = T0 - 4 * 1_000_000_000;
    for _ in 0..QUEUE_CAP.as_secs() {
        assert!(send(&p, &pcm(0, second), early));
    }
    assert!(!send(&p, &pcm(0, PF), early), "past the cap");
    let (events, _, _) = drain(&mut source);
    assert!(events.is_empty(), "everything predates the origin");
    assert!(
        send(&p, &pcm(0, PF), early),
        "kept after the drain, after a loss"
    );
    let (events, _, _) = drain(&mut source);
    assert!(events.is_empty(), "trimmed away: the loss waits");
    assert!(send(&p, &pcm(0, PF), T0 + PN));
    let (events, _, _) = drain(&mut source);
    assert_eq!(data_lost(&events), vec![at(T0 + PN)]);
    assert_eq!(frames(&events).len(), 1);
    // Only once.
    assert!(send(&p, &pcm(0, PF), T0 + 2 * PN));
    let (events, _, _) = drain(&mut source);
    assert!(data_lost(&events).is_empty());
}

#[test]
fn capture_a_chunk_without_a_timestamp_right_after_a_loss_marks_the_loss_at_the_previous_end() {
    let (_reg, mut source, p) = fresh();
    let second = SR as usize;
    let mut t = T0;
    for _ in 0..QUEUE_CAP.as_secs() {
        assert!(send(&p, &pcm(0, second), t));
        t += 1_000_000_000;
    }
    assert!(!send(&p, &pcm(0, PF), t), "past the cap");
    let _ = drain(&mut source);
    assert!(send(&p, &pcm(0, PF), NO_TIMESTAMP));
    let (events, _, _) = drain(&mut source);
    let end = at(t);
    assert_eq!(data_lost(&events), vec![end]);
    assert_eq!(frames(&events)[0].0, end);
}

#[test]
fn capture_copy_length_is_clamped_to_the_array_and_the_bound() {
    assert_eq!(copy_len(960, 960), 960);
    assert_eq!(copy_len(480, 960), 480, "the frames the service read");
    assert_eq!(copy_len(2_000, 960), 960, "never past the array");
    assert_eq!(copy_len(-1, 960), 0, "negative");
    assert_eq!(copy_len(960, -1), 0, "a negative length");
    assert_eq!(copy_len(0, 960), 0, "zero");
    assert_eq!(copy_len(i32::MAX, i32::MAX), MAX_CHUNK_FRAMES, "oversize");
    assert_eq!(copy_len(i32::MIN, i32::MAX), 0);
}

#[test]
fn capture_first_audio_deadline_rule_is_clock_free() {
    let at = |s: u64| Duration::from_secs(s);
    let d = FIRST_AUDIO_DEADLINE;
    assert!(
        !first_audio_overdue(None, at(3600), false),
        "not armed: no deadline"
    );
    assert!(!first_audio_overdue(
        Some(at(10)),
        at(10) + d - Duration::from_nanos(1),
        false
    ));
    assert!(
        first_audio_overdue(Some(at(10)), at(10) + d, false),
        "at the deadline"
    );
    assert!(
        !first_audio_overdue(Some(at(10)), at(10) + d * 10, true),
        "heard"
    );
    // A clock reading before the arming (never on a monotonic clock) is not overdue.
    assert!(!first_audio_overdue(Some(at(10)), at(5), false));
}

/// A hand clock: the time it reads, set by the test.
fn hand_clock() -> (Arc<AtomicU64>, Clock) {
    let nanos = Arc::new(AtomicU64::new(0));
    let theirs = Arc::clone(&nanos);
    (
        nanos,
        Arc::new(move || Duration::from_nanos(theirs.load(Ordering::SeqCst))),
    )
}

fn set(clock: &AtomicU64, d: Duration) {
    clock.store(d.as_nanos() as u64, Ordering::SeqCst);
}

#[test]
fn capture_no_audio_after_the_deadline_ends_the_session_with_an_error() {
    let reg = Registry::new();
    let (source, _id) = reg.begin(rate(), origin()).unwrap();
    let (now, clock) = hand_clock();
    let mut source = source.with_clock(clock);
    // Not armed yet (the start is not confirmed): no deadline however long.
    set(&now, Duration::from_secs(3600));
    let (events, errors, status) = drain(&mut source);
    assert!(events.is_empty() && errors.is_empty());
    assert_eq!(status, SourceStatus::Idle);
    source.arm_first_audio();
    set(
        &now,
        Duration::from_secs(3600) + FIRST_AUDIO_DEADLINE - Duration::from_millis(1),
    );
    let (_, errors, status) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(status, SourceStatus::Idle, "just inside the deadline");
    set(&now, Duration::from_secs(3600) + FIRST_AUDIO_DEADLINE);
    let (events, errors, status) = drain(&mut source);
    assert_eq!(errors, vec![CaptureError::NoAudio]);
    assert_eq!(status, SourceStatus::Ended);
    assert_eq!(
        ends(&events),
        vec![EndOfStream {
            at: origin(),
            reason: EndReason::Failed,
        }]
    );
    assert!(
        reg.begin(rate(), origin()).is_ok(),
        "the session left the registry"
    );
}

#[test]
fn capture_audio_in_time_meets_the_deadline_for_good() {
    let (reg, source, p) = fresh();
    let (now, clock) = hand_clock();
    let mut source = source.with_clock(clock);
    source.arm_first_audio();
    assert!(send(&p, &pcm(0, PF), T0));
    set(&now, FIRST_AUDIO_DEADLINE * 100);
    let (events, errors, status) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(
        status,
        SourceStatus::Idle,
        "a later silence is a gap, not a failure"
    );
    assert_eq!(frames(&events).len(), 1);
    drop(reg);
}

#[test]
fn capture_a_stop_before_the_deadline_is_a_stop_not_a_failure() {
    let (_reg, source, _p) = fresh();
    let (now, clock) = hand_clock();
    let mut source = source.with_clock(clock);
    source.arm_first_audio();
    source.stop();
    set(&now, FIRST_AUDIO_DEADLINE * 2);
    let (events, errors, _) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(ends(&events)[0].reason, EndReason::Stopped);
}

#[test]
fn capture_no_audio_stops_the_service_exactly_once() {
    use std::sync::atomic::AtomicUsize;
    let reg = Registry::new();
    let (source, _id) = reg.begin(rate(), origin()).unwrap();
    let (now, clock) = hand_clock();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let mut source = source.with_clock(clock).with_stopper(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    source.arm_first_audio();
    set(&now, FIRST_AUDIO_DEADLINE);
    let (_, errors, status) = drain(&mut source);
    assert_eq!(errors, vec![CaptureError::NoAudio]);
    assert_eq!(status, SourceStatus::Ended);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the service is told to stop"
    );
    source.stop();
    drop(source);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "and only once");
}

#[test]
fn capture_a_chunk_landing_while_the_deadline_is_judged_meets_it() {
    // The clock is read between the pump's two looks at the queue; this clock sends a chunk
    // when read, so the chunk lands exactly between them. It must count as heard.
    let (_reg, source, p) = fresh();
    let now = Arc::new(AtomicU64::new(0));
    let theirs = Arc::clone(&now);
    let sender = p.clone();
    let sent = std::sync::atomic::AtomicBool::new(false);
    let clock: Clock = Arc::new(move || {
        let t = Duration::from_nanos(theirs.load(Ordering::SeqCst));
        if t >= FIRST_AUDIO_DEADLINE && !sent.swap(true, Ordering::SeqCst) {
            sender.chunk(&pcm(0, PF), T0, None);
        }
        t
    });
    let mut source = source.with_clock(clock);
    source.arm_first_audio();
    set(&now, FIRST_AUDIO_DEADLINE);
    let mut events = Vec::new();
    let first = source.pump(&mut events);
    assert_eq!(first, Ok(SourceStatus::Idle), "not NoAudio");
    let (events, errors, status) = drain(&mut source);
    assert!(errors.is_empty());
    assert_eq!(status, SourceStatus::Idle);
    assert_eq!(
        frames(&events).len(),
        1,
        "the chunk is delivered by the next pump"
    );
}
