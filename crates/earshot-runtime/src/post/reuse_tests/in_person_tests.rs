//! An in-person meeting end to end (T10.4b): one mic track recorded by a real live session
//! from a replay source (no reference track, so no canceller and no echo locks), live speech
//! stretches and live speaker work, then the cleanup driven by
//! [`crate::in_person::CleanupScheduler`] on a hand clock: the final pass (single-track
//! diarisation, the in-person policy) first, and the re-transcription only with spare
//! capacity within the deadline. Every name contains `in_person` (and `post`).

use std::collections::BTreeSet;

use earshot_proc::HandClock;

use super::*;
use crate::in_person::{
    CLEANUP_DEADLINE, Capacity, CleanupAction, CleanupOutcome, CleanupScheduler, CleanupStep,
    DeadlineClock, DropReason, RunReport,
};
use crate::power::PowerSupply;
use crate::thermal::{FakeThermal, ThermalProbe, ThermalState};

/// What the device has to spare, read from the phone's (fake) thermal reading.
fn capacity(thermal: &ThermalProbe) -> Capacity {
    Capacity {
        thermal: thermal.state(),
        power: PowerSupply::Mains,
        live_backlog: Duration::ZERO,
    }
}

/// The two-voice in-person meeting, checked to be what an in-person meeting records.
fn in_person_meeting() -> (Recorded, Vec<f32>, Vec<Word>) {
    let (rec, audio, w) = record_with_speakers(Some(2), false);
    let kinds: BTreeSet<TrackId> = rec.outcome.tracks.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, BTreeSet::from([TrackId::Mic]), "mic only");
    assert!(crate::post::in_room_kinds(&kinds), "recorded in the room");
    assert!(rec.outcome.echo_locks.is_empty(), "no canceller, no lock");
    assert!(rec.input.echo_locks.is_empty());
    assert_eq!(rec.input.tracks.len(), 1);
    (rec, audio, w)
}

/// Runs the final pass (reusing the live work) as the scheduler's first step and checks
/// the in-person policy: two room voices on the mic, no transcriber call.
fn run_speakers_step(rec: &Recorded, audio: &[f32], w: &[Word]) {
    let oracle = Oracle::new(vec![(audio.to_vec(), w.to_vec())]);
    let calls = Arc::clone(&oracle.calls);
    let windows = Arc::new(AtomicUsize::new(0));
    let mut post = speaker_processor(oracle, SEG_MODEL, LEVEL_MODEL, 0.5, Some(2), &windows);
    let (outcome, view) = run_speakers(&mut post, &rec.svc, rec.input.clone());
    assert!(
        calls.lock().unwrap().is_empty(),
        "the live stretches stand: nothing decoded again"
    );
    assert!(matches!(
        window_use(&outcome, TrackId::Mic),
        SpeakerWindowUse::Reused { .. }
    ));
    let speakers = speakers_of(&outcome);
    assert_eq!(speakers.len(), 2, "{speakers:?}");
    for (role, track, _, _) in &speakers {
        assert_eq!((*role, *track), (SpeakerRole::Room, TrackId::Mic));
    }
    assert_eq!(
        words_of(&view),
        w.iter().map(|x| x.text.clone()).collect::<Vec<_>>()
    );
    assert!(
        view.iter().all(|(_, _, s)| s.is_some()),
        "every line has a voice"
    );
}

#[test]
fn post_in_person_meeting_hot_after_the_end_keeps_the_live_words() {
    let (rec, audio, w) = in_person_meeting();
    let thermal = FakeThermal::new(ThermalState::Hot);
    let probe = ThermalProbe::new(thermal.clone());
    let clock = HandClock::default();
    let mut cleanup = CleanupScheduler::new(DeadlineClock::from_clock(clock.wall()), true);
    // The live words as the meeting stored them, read before the scheduler ran.
    let live = live_words(&rec);
    assert!(final_view(&rec.svc).is_empty(), "no final transcript yet");

    // Speakers first, though the phone is hot.
    assert!(matches!(
        cleanup.next(&capacity(&probe)),
        CleanupAction::RunSpeakers
    ));
    run_speakers_step(&rec, &audio, &w);
    cleanup.finished(CleanupStep::Speakers, RunReport::Completed);
    let stored = final_view(&rec.svc);
    assert_eq!(
        words_of(&stored),
        live,
        "the final transcript is the live words"
    );

    // Hot for the whole half hour: no re-transcription starts.
    for _ in 0..30 {
        assert!(matches!(
            cleanup.next(&capacity(&probe)),
            CleanupAction::Wait
        ));
        clock.advance(Duration::from_secs(59));
    }
    clock.advance(CLEANUP_DEADLINE);
    // Cool again, but past the deadline: dropped, and the live words stand.
    thermal.set(ThermalState::Cool);
    assert!(matches!(
        cleanup.next(&capacity(&probe)),
        CleanupAction::Done(CleanupOutcome::LiveWordsStand(DropReason::Deadline))
    ));
    assert_eq!(final_view(&rec.svc), stored);
    assert_eq!(words_of(&final_view(&rec.svc)), live);
}

/// The words of the meeting's live draft rows, in stored order.
fn live_words(rec: &Recorded) -> Vec<String> {
    let store = rec.svc.store();
    let words: Vec<String> = live_segments(&**store, rec.outcome.meeting, TranscriptPass::Live)
        .unwrap()
        .into_iter()
        .flat_map(|r| r.segment.words.into_iter().map(|w| w.text))
        .collect();
    assert!(!words.is_empty(), "the meeting stored live words");
    words
}

#[test]
fn post_in_person_meeting_with_spare_capacity_is_retranscribed_in_time() {
    let (rec, audio, w) = in_person_meeting();
    let thermal = FakeThermal::new(ThermalState::Warm);
    let probe = ThermalProbe::new(thermal.clone());
    let clock = HandClock::default();
    let mut cleanup = CleanupScheduler::new(DeadlineClock::from_clock(clock.wall()), true);

    assert!(matches!(
        cleanup.next(&capacity(&probe)),
        CleanupAction::RunSpeakers
    ));
    run_speakers_step(&rec, &audio, &w);
    cleanup.finished(CleanupStep::Speakers, RunReport::Completed);
    let stored = final_view(&rec.svc);

    // Warm: not spare. Cool after ten minutes: the re-transcription starts.
    assert!(matches!(
        cleanup.next(&capacity(&probe)),
        CleanupAction::Wait
    ));
    clock.advance(Duration::from_secs(600));
    thermal.set(ThermalState::Cool);
    let CleanupAction::RunRetranscription { run, cancel } = cleanup.next(&capacity(&probe)) else {
        panic!("spare capacity within the deadline starts the re-transcription");
    };
    // The re-transcription decodes the whole recording again (no live work reused).
    let oracle = Oracle::new(vec![(audio.clone(), w.clone())]);
    let calls = Arc::clone(&oracle.calls);
    let windows = Arc::new(AtomicUsize::new(0));
    let mut post = speaker_processor(oracle, SEG_MODEL, LEVEL_MODEL, 0.5, Some(2), &windows);
    let outcome = post
        .run(
            &rec.svc,
            whole_speakers(&rec.input),
            &mut ChaCha8Rng::seed_from_u64(92),
            &cancel,
        )
        .unwrap();
    assert!(!calls.lock().unwrap().is_empty(), "decoded again");
    assert!(windows.load(SeqCst) > 0, "diarised again");
    assert_eq!(outcome.speakers.len(), 2);
    cleanup.finished(CleanupStep::Retranscription(run), RunReport::Completed);
    assert!(matches!(
        cleanup.next(&capacity(&probe)),
        CleanupAction::Done(CleanupOutcome::Complete {
            retranscribed: true
        })
    ));
    // The same words and voices on fakes that decode exactly what the live work heard.
    assert_eq!(words_of(&final_view(&rec.svc)), words_of(&stored));
}
