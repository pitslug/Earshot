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
