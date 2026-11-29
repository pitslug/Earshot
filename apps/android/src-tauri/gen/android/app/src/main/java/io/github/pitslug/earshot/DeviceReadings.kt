package io.github.pitslug.earshot

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.Build
import android.os.PowerManager
import android.util.Log

/**
 * The phone's thermal state and power supply for Rust (T10.4e):
 * earshot-device-android's `android.rs` calls [thermalStatus] and [plugged] over JNI with the
 * application context [start] handed it, and decides what the numbers mean itself (its pure,
 * host-tested `thermal_from_status` and `power_from_plugged`). Neither read needs a permission.
 *
 * Rust also calls [nativeLibraryDir] before a meeting's first ONNX Runtime load (T10.4).
 *
 * Rust calls them every few seconds on its poller thread and keeps the answers in memory. Both
 * return Android's own number, or [NO_READING] / [NO_BATTERY], and never throw to Rust.
 */
object DeviceReadings {
  private const val LIBRARY = "earshot_android_lib"
  private const val LOG_TAG = "earshot-device"

  /** No reading: below API 29 for the thermal state, or no battery intent. */
  const val NO_READING = -1

  /** The battery intent says the phone has no battery (`EXTRA_PRESENT` false). */
  const val NO_BATTERY = -2

  /** Whether the failure to start has been logged (main thread only, as [start]). */
  private var failureLogged = false

  /**
   * Hands Rust the application context, which reads both values once and starts its poller.
   * MainActivity and CaptureService call it in onCreate (main thread); only the first call that
   * starts them counts. Any failure (a Throwable) is caught, so the readings can never affect
   * capture, and logged once, with fixed words.
   */
  fun start(context: Context) {
    val started = try {
      System.loadLibrary(LIBRARY)
      nativeInit(context.applicationContext)
    } catch (e: Throwable) {
      false
    }
    if (!started && !failureLogged) {
      failureLogged = true
      Log.e(LOG_TAG, "device readings unavailable: they could not be started")
    }
  }

  /** `PowerManager.getCurrentThermalStatus` (a `THERMAL_STATUS_*` value), [NO_READING] below API 29. */
  @JvmStatic
  fun thermalStatus(context: Context): Int {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      val power = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return NO_READING
      return try {
        power.currentThermalStatus
      } catch (e: Exception) {
        NO_READING
      }
    }
    return NO_READING
  }

  /** The sticky battery intent's `EXTRA_PLUGGED` (0 on battery), [NO_BATTERY] or [NO_READING]. */
  @JvmStatic
  fun plugged(context: Context): Int {
    val battery = try {
      context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
    } catch (e: Exception) {
      null
    } ?: return NO_READING
    if (!battery.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true)) return NO_BATTERY
    return battery.getIntExtra(BatteryManager.EXTRA_PLUGGED, NO_READING)
  }

  /** `ApplicationInfo.nativeLibraryDir`, where the APK's ONNX Runtime is (T10.4); "" when unknown. */
  @JvmStatic
  fun nativeLibraryDir(context: Context): String {
    return context.applicationInfo?.nativeLibraryDir ?: ""
  }

  @JvmStatic
  private external fun nativeInit(context: Context): Boolean
}
