//! The phone's thermal state and power supply (T10.4e), behind the seams of the in-person
//! policy (T10.4b, `earshot_runtime::in_person`): [`PhoneThermal`] is a
//! [`ThermalSource`](earshot_runtime::thermal::ThermalSource) and [`PhonePower`] a
//! [`PowerSource`](earshot_runtime::power::PowerSource). A phone meeting's plan and cleanup read
//! them (T10.4, earshot-android's `phone_meeting.rs`).
//!
//! The readings come from the Kotlin object `DeviceReadings` in the app's Gradle project
//! (`gen/android/app/src/main/java/io/github/pitslug/earshot/DeviceReadings.kt`), over JNI
//! ([`android`], Android only):
//! - `MainActivity.onCreate` and `CaptureService.onCreate` call `DeviceReadings.start` (only
//!   the first successful call counts), which hands Rust the application context through the
//!   native method `nativeInit`;
//! - `nativeInit` reads both values once on the calling thread, then starts the poller thread
//!   `earshot-device-readings`, which reads them again every [`POLL_INTERVAL`] by calling the
//!   static Kotlin functions `thermalStatus` (`PowerManager.getCurrentThermalStatus`, API 29+)
//!   and `plugged` (the sticky `ACTION_BATTERY_CHANGED` intent's `EXTRA_PLUGGED` and
//!   `EXTRA_PRESENT`);
//! - [`PhoneThermal::state`] and [`PhonePower::supply`] only read the last answers from memory:
//!   no call into Java. The cost is two system (binder) calls of at most milliseconds every
//!   [`POLL_INTERVAL`] on the poller thread, for the life of the process, and an answer up to
//!   [`POLL_INTERVAL`] old.
//! - An answer is given only while the readings are started and the last completed poll is at
//!   most [`STALE_AFTER`] old ([`reading_age`]); otherwise the reading is Unknown. A start whose
//!   poller could not be spawned is reset to "not asked" (no first reading is left frozen) and
//!   the next `start` tries again.
//!
//! Neither read needs a permission. The Kotlin side returns Android's numbers unchanged (or
//! [`NO_READING`] / [`NO_BATTERY`]); this crate decides what they mean, in the pure, host-tested
//! [`thermal_from_status`] and [`power_from_plugged`]. Anything that cannot be read (not
//! Android, `start` never ran, a failed JNI call, below API 29, a value a newer Android adds)
//! is [`ThermalState::Unknown`] or [`PowerSupply::Unknown`], which the policy treats as a cool
//! device on mains. [`started`] tells "never started" apart from "no reading".

#![deny(unsafe_code)]

// All `unsafe` of the crate: the JNI entry point and the one call into liblog.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod android;

// The writers (`start`, `poll`) run only on Android and in tests.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
mod cache;

pub use cache::STALE_AFTER;

#[cfg(test)]
mod tests;

use std::time::Duration;

use earshot_runtime::power::{PowerSource, PowerSupply};
use earshot_runtime::thermal::{ThermalSource, ThermalState};

/// `PowerManager.THERMAL_STATUS_NONE`: not under throttling.
pub const THERMAL_STATUS_NONE: i32 = 0;
/// `PowerManager.THERMAL_STATUS_LIGHT`: light throttling, the user experience not affected.
pub const THERMAL_STATUS_LIGHT: i32 = 1;
/// `PowerManager.THERMAL_STATUS_MODERATE`: moderate throttling.
pub const THERMAL_STATUS_MODERATE: i32 = 2;
/// `PowerManager.THERMAL_STATUS_SEVERE`: severe throttling.
pub const THERMAL_STATUS_SEVERE: i32 = 3;
/// `PowerManager.THERMAL_STATUS_CRITICAL`: the platform has done all it can to reduce power.
pub const THERMAL_STATUS_CRITICAL: i32 = 4;
/// `PowerManager.THERMAL_STATUS_EMERGENCY`: key components are shutting down.
pub const THERMAL_STATUS_EMERGENCY: i32 = 5;
/// `PowerManager.THERMAL_STATUS_SHUTDOWN`: the device must shut down at once.
pub const THERMAL_STATUS_SHUTDOWN: i32 = 6;

/// `BatteryManager.EXTRA_PLUGGED` when the phone runs on its battery.
pub const ON_BATTERY: i32 = 0;
/// `BatteryManager.BATTERY_PLUGGED_AC`.
pub const BATTERY_PLUGGED_AC: i32 = 1;
/// `BatteryManager.BATTERY_PLUGGED_USB`.
pub const BATTERY_PLUGGED_USB: i32 = 2;
/// `BatteryManager.BATTERY_PLUGGED_WIRELESS`.
pub const BATTERY_PLUGGED_WIRELESS: i32 = 4;
/// `BatteryManager.BATTERY_PLUGGED_DOCK` (API 33).
pub const BATTERY_PLUGGED_DOCK: i32 = 8;

/// Every power source `EXTRA_PLUGGED` names in the Android versions this build knows.
const KNOWN_PLUGS: i32 =
    BATTERY_PLUGGED_AC | BATTERY_PLUGGED_USB | BATTERY_PLUGGED_WIRELESS | BATTERY_PLUGGED_DOCK;

/// What `DeviceReadings` returns for a reading the phone cannot give (Kotlin `NO_READING`):
/// below API 29 for the thermal state, or no battery intent.
pub const NO_READING: i32 = -1;
/// What `DeviceReadings.plugged` returns when the battery intent says there is no battery
/// (`EXTRA_PRESENT` false; Kotlin `NO_BATTERY`).
pub const NO_BATTERY: i32 = -2;

/// How often the poller reads both values again (a judgement: the in-person policy's power poll,
/// `LiveConfig::power_poll`, is 5 s too, and a phone's thermal status changes over tens of
/// seconds).
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// The binary name of the Kotlin object the readings come from.
pub const READINGS_CLASS: &str = "io/github/pitslug/earshot/DeviceReadings";
/// The static Kotlin function that reads the thermal status.
pub const THERMAL_METHOD: &str = "thermalStatus";
/// The static Kotlin function that reads the plugged state.
pub const PLUGGED_METHOD: &str = "plugged";
/// The JNI signature of both: `(context: Context): Int`.
pub const READ_SIGNATURE: &str = "(Landroid/content/Context;)I";
/// The static Kotlin function that reads the app's native library folder (T10.4).
pub const LIBRARY_DIR_METHOD: &str = "nativeLibraryDir";
/// Its JNI signature: `(context: Context): String`.
pub const LIBRARY_DIR_SIGNATURE: &str = "(Landroid/content/Context;)Ljava/lang/String;";

/// The APK's third-party notices, by their path below the APK's `assets` folder (T10.6d):
/// `cargo xtask android build` writes them to `assets/<this>` (xtask's
/// `android::notices::NOTICES_ENTRY`, pinned to this line by
/// `android_notices_file_is_in_the_apks_licence_folder_where_the_app_reads_it`).
pub const NOTICES_ASSET: &str = "licences/third-party-notices.txt";

/// The most bytes [`app_asset`] reads from one asset (a judgement: the notices are under one
/// megabyte today, so this leaves them room to grow).
pub const ASSET_MAX_BYTES: usize = 16 << 20;

/// The bytes of the APK's asset `name` (its path below `assets/`), read through Android's
/// asset manager on the application context `nativeInit` kept (T10.6d). `None` off Android,
/// before `DeviceReadings.start` ran, when the asset is missing or unreadable, or when it holds
/// more than [`ASSET_MAX_BYTES`]. Blocks while it reads: call it off the main thread.
#[must_use]
pub fn app_asset(name: &str) -> Option<Vec<u8>> {
    #[cfg(target_os = "android")]
    {
        android::asset(name, ASSET_MAX_BYTES)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = name;
        None
    }
}

/// Reads a stream to its end through `next` (one `InputStream.read` each: `None` a failure,
/// `Some(None)` the end, `Some(Some(bytes))` what it gave), refusing more than `max` bytes. A
/// read that gives nothing and is not the end counts as a failure, so a stream that never ends
/// cannot hold the caller.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn read_to_end(
    mut next: impl FnMut() -> Option<Option<Vec<u8>>>,
    max: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        match next()? {
            None => return Some(out),
            Some(chunk) if chunk.is_empty() || out.len() + chunk.len() > max => return None,
            Some(chunk) => out.extend(chunk),
        }
    }
}

/// The thermal state a `getCurrentThermalStatus` answer stands for (`None`: nothing could be
/// asked). A judgement on Android's descriptions: light throttling is warm (optional work
/// waits), moderate throttling and above is hot (the model steps down, no re-transcription).
/// [`NO_READING`] and any value Android does not define are unknown.
#[must_use]
pub fn thermal_from_status(status: Option<i32>) -> ThermalState {
    match status {
        Some(THERMAL_STATUS_NONE) => ThermalState::Cool,
        Some(THERMAL_STATUS_LIGHT) => ThermalState::Warm,
        Some(
            THERMAL_STATUS_MODERATE
            | THERMAL_STATUS_SEVERE
            | THERMAL_STATUS_CRITICAL
            | THERMAL_STATUS_EMERGENCY
            | THERMAL_STATUS_SHUTDOWN,
        ) => ThermalState::Hot,
        _ => ThermalState::Unknown,
    }
}

/// The power supply an `EXTRA_PLUGGED` answer stands for (`None`: nothing could be asked):
/// [`ON_BATTERY`] is the battery, any combination of the known `BATTERY_PLUGGED_*` sources is
/// mains, [`NO_BATTERY`] is a device with no battery. [`NO_READING`] and a source this build
/// does not know are unknown (which the policy treats as mains).
#[must_use]
pub fn power_from_plugged(plugged: Option<i32>) -> PowerSupply {
    match plugged {
        Some(ON_BATTERY) => PowerSupply::Battery,
        Some(NO_BATTERY) => PowerSupply::NoBattery,
        Some(p) if p > 0 && p & !KNOWN_PLUGS == 0 => PowerSupply::Mains,
        _ => PowerSupply::Unknown,
    }
}

/// The app's native library folder (`ApplicationInfo.nativeLibraryDir`, through
/// `DeviceReadings.nativeLibraryDir` on the context `nativeInit` kept), where the APK's own ONNX
/// Runtime is (T10.4: `earshot_runtime::backends::ANDROID_ONNX` is registered from it before a
/// meeting's first ONNX load). `None` off Android, before `DeviceReadings.start` ran, or when the
/// call fails or answers nothing. Attaches this thread for the call.
#[must_use]
pub fn native_library_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "android")]
    {
        android::library_dir().map(std::path::PathBuf::from)
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// Whether the readings were started: `nativeInit` ran, read both values once and started the
/// poller. Always false off Android.
#[must_use]
pub fn started() -> bool {
    cache::CACHE.started()
}

/// How long ago the last poll completed (`None`: none has). Readings older than
/// [`STALE_AFTER`] answer nothing.
#[must_use]
pub fn reading_age() -> Option<std::time::Duration> {
    cache::CACHE.age(cache::now())
}

/// The phone's thermal state ([`thermal_from_status`] over the last `DeviceReadings.thermalStatus`
/// answer, read from memory; [`ThermalState::Unknown`] off Android, before [`started`] or past [`STALE_AFTER`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct PhoneThermal;

impl ThermalSource for PhoneThermal {
    fn state(&self) -> ThermalState {
        thermal_from_status(cache::CACHE.thermal(cache::now()))
    }
}

/// The phone's power supply ([`power_from_plugged`] over the last `DeviceReadings.plugged`
/// answer, read from memory; [`PowerSupply::Unknown`] off Android, before [`started`] or past [`STALE_AFTER`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct PhonePower;

impl PowerSource for PhonePower {
    fn supply(&self) -> PowerSupply {
        power_from_plugged(cache::CACHE.plugged(cache::now()))
    }
}
