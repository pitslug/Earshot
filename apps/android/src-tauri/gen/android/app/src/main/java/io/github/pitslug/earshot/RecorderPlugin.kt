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

/** What Rust starts a recording with (earshot-android's `recording::StartArgs`). */
@InvokeArg
class StartArgs {
  var session: Long = 0
  var sampleRate: Int = 0
}

/** What Rust stops a recording with (earshot-android's `recording::StopArgs`). */
@InvokeArg
class StopArgs {
  var session: Long = 0
}

/**
 * Starts and stops [CaptureService] for Rust (T10.3). Registered by earshot-android's
 * `recorder` plugin and called only from Rust (`run_mobile_plugin`): the window's capabilities
 * do not name it. Only these commands cross the plugin bridge; the audio itself goes to Rust
 * over JNI from the service.
 *
 * Rust asks for permissions first ([ensurePermissions]: the person answers the system's
 * prompts), then begins its session and starts it ([startRecording]), so the session's clock
 * starts after the prompts. Without the microphone both reject with [PERMISSION_DENIED].
 * Without notifications the recording still runs (the system then lists it only in its task
 * manager).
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

    /** Rejection codes, the same strings as earshot-android's `recording` (pinned by tests). */
    const val PERMISSION_DENIED = "permission_denied"
    const val NOT_ALLOWED = "not_allowed"
    const val BUSY = "busy"
    const val INVALID_ARGS = "invalid_args"
  }

  @Command
  fun ensurePermissions(invoke: Invoke) {
    val wanted = mutableListOf<String>()
    if (getPermissionState(MICROPHONE) != PermissionState.GRANTED) {
      wanted.add(MICROPHONE)
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && askable(NOTIFICATIONS)) {
      wanted.add(NOTIFICATIONS)
    }
    if (wanted.isEmpty()) {
      invoke.resolve()
    } else {
      requestPermissionForAliases(wanted.toTypedArray(), invoke, "permissionsAnswered")
    }
  }

  @PermissionCallback
  fun permissionsAnswered(invoke: Invoke) {
    if (getPermissionState(MICROPHONE) == PermissionState.GRANTED) {
      invoke.resolve()
    } else {
      invoke.reject("microphone permission not granted", PERMISSION_DENIED)
    }
  }

  @Command
  fun startRecording(invoke: Invoke) {
    val args = invoke.parseArgs(StartArgs::class.java)
    if (args.session <= 0L || args.sampleRate <= 0) {
      invoke.reject("invalid start arguments", INVALID_ARGS)
      return
    }
    if (getPermissionState(MICROPHONE) != PermissionState.GRANTED) {
      invoke.reject("microphone permission not granted", PERMISSION_DENIED)
      return
    }
    // Any start while a session is requested is refused, the same session included: a session
    // id is started at most once, so no second reader can run that no stop names.
    if (CaptureService.requestedSession != 0L) {
      invoke.reject("another recording is still running", BUSY)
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

  @Command
  fun stopRecording(invoke: Invoke) {
    val args = invoke.parseArgs(StopArgs::class.java)
    CaptureService.stop(activity, args.session)
    invoke.resolve()
  }

  /** Whether the system would still show a prompt for `alias`. */
  private fun askable(alias: String): Boolean {
    val state = getPermissionState(alias)
    return state == PermissionState.PROMPT || state == PermissionState.PROMPT_WITH_RATIONALE
  }
}
