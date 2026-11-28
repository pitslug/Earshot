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

#[test]
fn device_cache_before_any_poll_is_not_started_and_asked_nothing() {
    let cache = cache::Cache::new();
    assert!(!cache.started());
    assert_eq!(cache.thermal(), None);
    assert_eq!(cache.plugged(), None);
    // Off Android nothing ever starts the process's readings.
    assert!(!started());
}

#[test]
fn device_cache_poll_asks_each_kotlin_function_once_and_keeps_the_answers() {
    let cache = cache::Cache::new();
    let asked = std::sync::Mutex::new(Vec::new());
    cache.poll(|method| {
        asked.lock().unwrap().push(method.to_owned());
        match method {
            THERMAL_METHOD => Some(THERMAL_STATUS_SEVERE),
            PLUGGED_METHOD => Some(ON_BATTERY),
            _ => panic!("{method}"),
        }
    });
    assert_eq!(*asked.lock().unwrap(), [THERMAL_METHOD, PLUGGED_METHOD]);
    assert_eq!(cache.thermal(), Some(THERMAL_STATUS_SEVERE));
    assert_eq!(cache.plugged(), Some(ON_BATTERY));
    // Polling alone does not mark the readings started: nativeInit does after its first poll.
    assert!(!cache.started());
    cache.mark_started();
    assert!(cache.started());
}

#[test]
fn device_cache_latest_answer_stands_a_failed_read_included() {
    let cache = cache::Cache::new();
    cache.poll(|_| Some(THERMAL_STATUS_NONE));
    assert_eq!(cache.thermal(), Some(THERMAL_STATUS_NONE));
    // A failed JNI call is "nothing could be asked", not the old value.
    cache.poll(|_| None);
    assert_eq!(cache.thermal(), None);
    assert_eq!(cache.plugged(), None);
    // "No reading" from Kotlin stays apart from "nothing asked".
    cache.poll(|_| Some(NO_READING));
    assert_eq!(cache.thermal(), Some(NO_READING));
}

#[test]
fn device_cache_keeps_every_i32_exactly() {
    let cache = cache::Cache::new();
    for value in [i32::MIN, -1, 0, 1, i32::MAX] {
        cache.poll(|_| Some(value));
        assert_eq!(cache.thermal(), Some(value));
        assert_eq!(cache.plugged(), Some(value));
    }
}
