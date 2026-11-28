package io.github.pitslug.earshot

import android.Manifest
import android.app.Activity
import android.os.Build
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

/** What Rust starts a recording with (earshot-android's `recorder::StartArgs`). */
@InvokeArg
class StartArgs {
  var session: Long = 0
  var sampleRate: Int = 0
}

/**
 * Starts and stops [CaptureService] for Rust (T10.3). Registered by earshot-android's
 * `recorder` plugin and called only from Rust (`run_mobile_plugin`): the window has no
 * permission to call it. Only these two commands cross the plugin bridge; the audio itself goes
 * to Rust over JNI from the service.
 *
 * Starting asks for the microphone (and, on Android 13 and later, notifications) first when they
 * are not granted; the person answers the system's prompts. Without the microphone the start is
 * rejected with code [PERMISSION_DENIED]. Without notifications the recording still runs (the
 * system then lists it only in its task manager).
 */
@TauriPlugin(
  permissions = [
    Permission(strings = [Manifest.permission.RECORD_AUDIO], alias = RecorderPlugin.MICROPHONE),
    Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = RecorderPlugin.NOTIFICATIONS)
  ]
)
class RecorderPlugin(private val activity: Activity) : Plugin(activity) {
  companion object {
    const val MICROPHONE = "microphone"
    const val NOTIFICATIONS = "notifications"

    /** Rejection codes, read by earshot-android's `recorder::StartError`. */
    const val PERMISSION_DENIED = "permission_denied"
    const val NOT_ALLOWED = "not_allowed"
    const val INVALID_ARGS = "invalid_args"
  }

  @Command
  fun startRecording(invoke: Invoke) {
    val wanted = mutableListOf<String>()
    if (getPermissionState(MICROPHONE) != PermissionState.GRANTED) {
      wanted.add(MICROPHONE)
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && askable(NOTIFICATIONS)) {
      wanted.add(NOTIFICATIONS)
    }
    if (wanted.isEmpty()) {
      begin(invoke)
    } else {
      requestPermissionForAliases(wanted.toTypedArray(), invoke, "permissionsAnswered")
    }
  }

  @PermissionCallback
  fun permissionsAnswered(invoke: Invoke) {
    if (getPermissionState(MICROPHONE) == PermissionState.GRANTED) {
      begin(invoke)
    } else {
      invoke.reject("microphone permission not granted", PERMISSION_DENIED)
    }
  }

  @Command
  fun stopRecording(invoke: Invoke) {
    CaptureService.stop(activity)
    invoke.resolve()
  }

  /** Whether the system would still show a prompt for `alias`. */
  private fun askable(alias: String): Boolean {
    val state = getPermissionState(alias)
    return state == PermissionState.PROMPT || state == PermissionState.PROMPT_WITH_RATIONALE
  }

  private fun begin(invoke: Invoke) {
    val args = invoke.parseArgs(StartArgs::class.java)
    if (args.session <= 0L || args.sampleRate <= 0) {
      invoke.reject("invalid start arguments", INVALID_ARGS)
      return
    }
    try {
      CaptureService.start(activity, args.session, args.sampleRate)
    } catch (e: Exception) {
      // ForegroundServiceStartNotAllowedException (Android 12+) or a SecurityException.
      invoke.reject("the recording service could not start", NOT_ALLOWED)
      return
    }
    invoke.resolve()
  }
}
