use std::time::Duration;

use earshot_runtime::power::{PowerProbe, PowerSupply};
use earshot_runtime::thermal::{ThermalProbe, ThermalState};

use super::*;

#[test]
fn device_thermal_every_android_status_maps_to_its_state() {
    // PowerManager.THERMAL_STATUS_* (API 29), every value Android defines.
    let table = [
        (THERMAL_STATUS_NONE, 0, ThermalState::Cool),
        (THERMAL_STATUS_LIGHT, 1, ThermalState::Warm),
        (THERMAL_STATUS_MODERATE, 2, ThermalState::Hot),
        (THERMAL_STATUS_SEVERE, 3, ThermalState::Hot),
        (THERMAL_STATUS_CRITICAL, 4, ThermalState::Hot),
        (THERMAL_STATUS_EMERGENCY, 5, ThermalState::Hot),
        (THERMAL_STATUS_SHUTDOWN, 6, ThermalState::Hot),
    ];
    for (constant, value, state) in table {
        assert_eq!(constant, value, "Android's value of the constant");
        assert_eq!(thermal_from_status(Some(value)), state, "status {value}");
    }
}

#[test]
fn device_thermal_no_reading_and_unknown_values_are_unknown() {
    // Below API 29 the Kotlin side answers NO_READING; nothing started, or a failed JNI call,
    // is None; a value a newer Android adds is not guessed at.
    for status in [
        None,
        Some(NO_READING),
        Some(NO_BATTERY),
        Some(7),
        Some(100),
        Some(i32::MAX),
        Some(i32::MIN),
    ] {
        assert_eq!(
            thermal_from_status(status),
            ThermalState::Unknown,
            "{status:?}"
        );
    }
    // Unknown counts as cool for the policy, as T10.4b's seam says.
    assert!(thermal_from_status(None).counts_as_cool());
}

#[test]
fn device_power_plugged_values_map_to_the_supply() {
    // BatteryManager.EXTRA_PLUGGED: 0 is on battery, each BATTERY_PLUGGED_* value is mains.
    assert_eq!(ON_BATTERY, 0);
    assert_eq!(power_from_plugged(Some(ON_BATTERY)), PowerSupply::Battery);
    for (constant, value) in [
        (BATTERY_PLUGGED_AC, 1),
        (BATTERY_PLUGGED_USB, 2),
        (BATTERY_PLUGGED_WIRELESS, 4),
        (BATTERY_PLUGGED_DOCK, 8),
    ] {
        assert_eq!(constant, value, "Android's value of the constant");
        assert_eq!(
            power_from_plugged(Some(value)),
            PowerSupply::Mains,
            "{value}"
        );
    }
    // Two known sources at once are still mains.
    assert_eq!(
        power_from_plugged(Some(BATTERY_PLUGGED_AC | BATTERY_PLUGGED_USB)),
        PowerSupply::Mains
    );
    // EXTRA_PRESENT false: a device with no battery.
    assert_eq!(power_from_plugged(Some(NO_BATTERY)), PowerSupply::NoBattery);
}

#[test]
fn device_power_no_reading_and_unknown_values_are_unknown() {
    for plugged in [
        None,
        Some(NO_READING),
        Some(16),
        Some(BATTERY_PLUGGED_AC | 16),
        Some(-3),
        Some(i32::MAX),
        Some(i32::MIN),
    ] {
        assert_eq!(
            power_from_plugged(plugged),
            PowerSupply::Unknown,
            "{plugged:?}"
        );
    }
}

#[test]
fn device_sentinels_never_collide_with_android_values() {
    let android = [
        THERMAL_STATUS_NONE,
        THERMAL_STATUS_LIGHT,
        THERMAL_STATUS_MODERATE,
        THERMAL_STATUS_SEVERE,
        THERMAL_STATUS_CRITICAL,
        THERMAL_STATUS_EMERGENCY,
        THERMAL_STATUS_SHUTDOWN,
        ON_BATTERY,
        BATTERY_PLUGGED_AC,
        BATTERY_PLUGGED_USB,
        BATTERY_PLUGGED_WIRELESS,
        BATTERY_PLUGGED_DOCK,
    ];
    for sentinel in [NO_READING, NO_BATTERY] {
        assert!(sentinel < 0 && !android.contains(&sentinel), "{sentinel}");
    }
    assert_ne!(NO_READING, NO_BATTERY);
}

#[test]
fn device_readings_off_android_are_unknown_through_the_seams() {
    // No JNI off Android (and nothing started): the sources answer Unknown, which the policy
    // treats as cool and as mains.
    assert_eq!(
        ThermalProbe::new(PhoneThermal).state(),
        ThermalState::Unknown
    );
    assert_eq!(PowerProbe::new(PhonePower).supply(), PowerSupply::Unknown);
}

/// A reader answering `thermal` and `plugged`, counting its calls.
fn reader(
    thermal: Option<i32>,
    plugged: Option<i32>,
    calls: &std::sync::atomic::AtomicUsize,
) -> impl Fn(&str) -> Option<i32> + '_ {
    move |method| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match method {
            THERMAL_METHOD => thermal,
            PLUGGED_METHOD => plugged,
            _ => panic!("{method}"),
        }
    }
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn ok_spawn() -> std::io::Result<()> {
    Ok(())
}

fn failed_spawn() -> std::io::Result<()> {
    Err(std::io::Error::other("no thread"))
}

#[test]
fn device_cache_before_any_start_is_not_started_and_answers_nothing() {
    let cache = cache::Cache::new();
    assert!(!cache.started());
    assert_eq!(cache.age(secs(1)), None);
    assert_eq!(cache.thermal(secs(1)), None);
    assert_eq!(cache.plugged(secs(1)), None);
    // Off Android nothing ever starts the process's readings.
    assert!(!started());
    assert_eq!(reading_age(), None);
}

#[test]
fn device_cache_a_poll_before_the_start_answers_nothing() {
    // A poll alone (as at the start, before the poller is known to run) is never an answer.
    let cache = cache::Cache::new();
    cache.poll(|_| Some(THERMAL_STATUS_SEVERE), secs(10));
    assert_eq!(cache.age(secs(10)), Some(Duration::ZERO));
    assert_eq!(cache.thermal(secs(10)), None);
    assert_eq!(cache.plugged(secs(10)), None);
}

#[test]
fn device_start_polls_once_spawns_once_and_answers() {
    let cache = cache::Cache::new();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let spawns = std::cell::Cell::new(0);
    let spawn = || {
        spawns.set(spawns.get() + 1);
        Ok(())
    };
    assert!(cache::start(
        &cache,
        reader(Some(THERMAL_STATUS_SEVERE), Some(ON_BATTERY), &calls),
        secs(100),
        spawn
    ));
    assert!(cache.started());
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "one poll"
    );
    assert_eq!(spawns.get(), 1);
    assert_eq!(cache.thermal(secs(100)), Some(THERMAL_STATUS_SEVERE));
    assert_eq!(cache.plugged(secs(100)), Some(ON_BATTERY));
    // A second start (MainActivity, then CaptureService) polls and spawns nothing.
    assert!(cache::start(
        &cache,
        reader(Some(THERMAL_STATUS_NONE), None, &calls),
        secs(101),
        || panic!("a second poller")
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(cache.thermal(secs(101)), Some(THERMAL_STATUS_SEVERE));
}

#[test]
fn device_start_with_a_failed_spawn_resets_the_cache_and_a_retry_starts() {
    let cache = cache::Cache::new();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    assert!(!cache::start(
        &cache,
        reader(
            Some(THERMAL_STATUS_SEVERE),
            Some(BATTERY_PLUGGED_AC),
            &calls
        ),
        secs(5),
        failed_spawn
    ));
    // No first reading is left frozen: never started, nothing asked.
    assert!(!cache.started());
    assert_eq!(cache.age(secs(5)), None);
    assert_eq!(cache.thermal(secs(5)), None);
    assert_eq!(cache.plugged(secs(5)), None);
    // The next start tries again, polls afresh and answers.
    assert!(cache::start(
        &cache,
        reader(Some(THERMAL_STATUS_LIGHT), Some(ON_BATTERY), &calls),
        secs(6),
        ok_spawn
    ));
    assert!(cache.started());
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        4,
        "two polls"
    );
    assert_eq!(cache.thermal(secs(6)), Some(THERMAL_STATUS_LIGHT));
    assert_eq!(cache.plugged(secs(6)), Some(ON_BATTERY));
}

#[test]
fn device_cache_answers_until_stale_after_then_nothing() {
    let cache = cache::Cache::new();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let t0 = secs(1_000);
    assert!(cache::start(
        &cache,
        reader(Some(THERMAL_STATUS_MODERATE), Some(ON_BATTERY), &calls),
        t0,
        ok_spawn
    ));
    assert_eq!(STALE_AFTER, 3 * POLL_INTERVAL);
    let edge = t0 + STALE_AFTER;
    assert_eq!(cache.age(edge), Some(STALE_AFTER));
    assert_eq!(cache.thermal(edge), Some(THERMAL_STATUS_MODERATE));
    assert_eq!(cache.plugged(edge), Some(ON_BATTERY));
    // One nanosecond past the limit: the poller stopped answering, so nothing is answered.
    let past = edge + Duration::from_nanos(1);
    assert_eq!(cache.thermal(past), None);
    assert_eq!(cache.plugged(past), None);
    assert!(cache.started(), "still started; only too old");
    // The next poll makes it fresh again.
    cache.poll(|_| Some(THERMAL_STATUS_NONE), past);
    assert_eq!(cache.thermal(past), Some(THERMAL_STATUS_NONE));
    // A clock reading before the poll (never expected) counts as age zero.
    assert_eq!(cache.age(secs(1)), Some(Duration::ZERO));
}

#[test]
fn device_cache_latest_answer_stands_a_failed_read_included() {
    let cache = cache::Cache::new();
    assert!(cache::start(
        &cache,
        |_| Some(THERMAL_STATUS_NONE),
        secs(1),
        ok_spawn
    ));
    assert_eq!(cache.thermal(secs(1)), Some(THERMAL_STATUS_NONE));
    // A failed JNI call is "nothing could be asked", not the old value.
    cache.poll(|_| None, secs(2));
    assert_eq!(cache.thermal(secs(2)), None);
    assert_eq!(cache.plugged(secs(2)), None);
    // "No reading" from Kotlin stays apart from "nothing asked".
    cache.poll(|_| Some(NO_READING), secs(3));
    assert_eq!(cache.thermal(secs(3)), Some(NO_READING));
}

#[test]
fn device_cache_keeps_every_i32_exactly() {
    let cache = cache::Cache::new();
    assert!(cache::start(&cache, |_| None, secs(1), ok_spawn));
    for value in [i32::MIN, -1, 0, 1, i32::MAX] {
        cache.poll(|_| Some(value), secs(2));
        assert_eq!(cache.thermal(secs(2)), Some(value));
        assert_eq!(cache.plugged(secs(2)), Some(value));
    }
}

#[test]
fn device_asset_reads_a_stream_to_its_end_within_the_limit() {
    let chunks = |parts: Vec<Option<Option<Vec<u8>>>>| {
        let mut parts = parts.into_iter();
        move || parts.next().unwrap_or(None)
    };
    let whole = read_to_end(
        chunks(vec![
            Some(Some(b"ab".to_vec())),
            Some(Some(b"c".to_vec())),
            Some(None),
        ]),
        3,
    );
    assert_eq!(whole.as_deref(), Some(&b"abc"[..]));
    assert_eq!(read_to_end(chunks(vec![Some(None)]), 3), Some(Vec::new()));
    // One byte past the limit, a failed read, or a read that gives nothing: no answer.
    assert_eq!(
        read_to_end(
            chunks(vec![Some(Some(b"ab".to_vec())), Some(Some(b"cd".to_vec()))]),
            3
        ),
        None
    );
    assert_eq!(
        read_to_end(chunks(vec![Some(Some(b"a".to_vec())), None]), 3),
        None
    );
    assert_eq!(read_to_end(chunks(vec![Some(Some(Vec::new()))]), 3), None);
}

#[test]
fn device_asset_is_nothing_off_android() {
    assert_eq!(app_asset(NOTICES_ASSET), None);
    assert!(NOTICES_ASSET.starts_with("licences/"));
}
