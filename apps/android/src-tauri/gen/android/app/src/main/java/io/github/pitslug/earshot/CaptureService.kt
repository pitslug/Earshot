package io.github.pitslug.earshot

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaRecorder
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.util.Log

/**
 * The microphone foreground service (T10.3, PLAN D7): reads PCM16 mono from [AudioRecord] on
 * its own thread and hands every chunk to Rust through [nativeChunk], a JNI method in the same
 * process (earshot-capture-android's `android.rs`). PCM never goes through Tauri's plugin IPC.
 *
 * Which session records, and what a start or stop does, is decided only by the pure
 * [CaptureLifecycle.transition]: this class turns each event into a [CaptureCommand], keeps the
 * returned [CaptureState] and applies the [CaptureAction]s. Every `onStartCommand` makes the
 * service a foreground service first, before anything can return or stop it, because Android
 * ends an app whose `startForegroundService` is not answered by `startForeground`.
 *
 * It is never restarted by the system ([START_NOT_STICKY]). A partial wake lock keeps the CPU
 * running while the screen is off.
 */
class CaptureService : Service() {
  companion object {
    /** The notification's title: the only text the service shows. No meeting content. */
    const val NOTIFICATION_TITLE = "Earshot is recording"

    /** The notification channel's name, shown in the system's notification settings. */
    const val CHANNEL_NAME = "Recording"

    private const val CHANNEL_ID = "earshot-recording"
    private const val NOTIFICATION_ID = 1
    private const val WAKE_LOCK_TAG = "earshot:recording"
    private const val LOG_TAG = "earshot-capture"

    /**
     * The wake lock's safety timeout: 4 hours, a judgement (longer than any meeting we expect,
     * short enough that a recording somehow left running does not hold the CPU awake for days).
     * Past it a recording with the screen off may pause while the phone sleeps.
     */
    private const val WAKE_LOCK_TIMEOUT_MS = 4L * 60 * 60 * 1000

    const val ACTION_START = "io.github.pitslug.earshot.action.START"
    const val ACTION_STOP = "io.github.pitslug.earshot.action.STOP"
    const val EXTRA_SESSION = "io.github.pitslug.earshot.extra.SESSION"
    const val EXTRA_RATE = "io.github.pitslug.earshot.extra.RATE"

    /** No timestamp for a chunk (earshot-capture-android's `NO_TIMESTAMP`). */
    const val NO_TIMESTAMP = -1L

    /** The library holding the JNI methods: earshot-android's `[lib] name` (pinned by tests). */
    const val LIBRARY = "earshot_android_lib"

    /** Length of one read: 20 ms. */
    private const val CHUNK_MS = 20

    /** How long stopping waits for the reader thread to finish its last read. */
    private const val READER_JOIN_MS = 500L

    /**
     * The sessions' state. Read and written on the main thread only, where the plugin's
     * commands and the service's callbacks run. Kept here, not in the instance, because a start
     * or stop can be asked for before the service exists.
     */
    private var state = CaptureState()

    /** The running service, if any (main thread only). */
    private var live: CaptureService? = null

    init {
      // Already loaded by the activity in this process; loading again is a no-op.
      System.loadLibrary(LIBRARY)
    }

    /** The session asked to start and not yet asked to stop (0: none): the plugin's busy check. */
    val requestedSession: Long
      get() = state.requested

    /** Starts the service for `session` at `rate` Hz. Call only while the app is in the foreground. */
    fun start(context: Context, session: Long, rate: Int) {
      val intent = Intent(context, CaptureService::class.java)
        .setAction(ACTION_START)
        .putExtra(EXTRA_SESSION, session)
        .putExtra(EXTRA_RATE, rate)
      context.startForegroundService(intent)
      dispatch(context, live, CaptureCommand.Request(session))
    }

    /**
     * Stops `session` if it is the session asked to start or the one recording: a stop for any
     * other session changes nothing. The stop goes to the service in order behind its start.
     */
    fun stop(context: Context, session: Long) {
      dispatch(context, live, CaptureCommand.AskStop(session))
    }

    /**
     * Applies [CaptureLifecycle.transition] for `command`, its service actions on `service`: the
     * instance that dispatched, or for a command from the plugin the running instance, if any.
     * Main thread only.
     */
    private fun dispatch(context: Context?, service: CaptureService?, command: CaptureCommand) {
      val next = CaptureLifecycle.transition(state, command)
      state = next.state
      for (action in next.actions) {
        when (action) {
          is CaptureAction.SendStop -> context?.let { sendStop(it, action.session) }
          is CaptureAction.StartReader -> service?.startReader(action.session, action.rate)
          is CaptureAction.StopReader -> service?.stopReader(action.session)
          is CaptureAction.Report -> service?.report(action.session, action.code)
          is CaptureAction.Finish -> service?.finish()
        }
      }
    }

    private fun sendStop(context: Context, session: Long) {
      val intent = Intent(context, CaptureService::class.java)
        .setAction(ACTION_STOP)
        .putExtra(EXTRA_SESSION, session)
      try {
        context.startService(intent)
      } catch (e: Exception) {
        // Typically the app is in the background and the service is not a foreground service
        // yet, so its start is still on its way; any refusal is treated the same. Never
        // stopService here: a service stopped before it calls startForeground can end the app.
        // The lifecycle cancels the session instead.
        dispatch(context, live, CaptureCommand.StopUndelivered(session))
      }
    }
  }

  /** Queues `frames` samples of `pcm`, the first captured at `timeNanos` (monotonic clock). */
  external fun nativeChunk(session: Long, pcm: ShortArray, frames: Int, timeNanos: Long)

  /** The service stopped capturing on its own with one of the `FAIL_*` codes. */
  external fun nativeFailed(session: Long, code: Int)

  private var reader: Reader? = null
  private var wakeLock: PowerManager.WakeLock? = null

  /** The newest start id delivered: `stopSelfResult` with it never ends a start still queued. */
  private var lastStartId = 0

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    live = this
    DeviceReadings.start(this)
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    lastStartId = startId
    live = this
    val session = intent?.getLongExtra(EXTRA_SESSION, 0L) ?: 0L
    // First, before any return or stop: answer the startForegroundService. If Android refuses
    // (it should not: the plugin starts only from the foreground with the microphone granted),
    // the lifecycle reports it and finishes; whether a refused startForeground still counts as
    // answered is not something these sources show.
    val foreground = enterForeground()
    val command = when (intent?.action) {
      ACTION_START -> CaptureCommand.Start(session, intent?.getIntExtra(EXTRA_RATE, 0) ?: 0, foreground)
      ACTION_STOP -> CaptureCommand.Stop(session)
      else -> CaptureCommand.Stop(0L)
    }
    dispatch(this, this, command)
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    dispatch(this, this, CaptureCommand.Destroyed)
    if (live === this) live = null
    super.onDestroy()
  }

  /** Makes this a foreground service of type microphone; whether Android allowed it. */
  private fun enterForeground(): Boolean {
    return try {
      showChannel()
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
      } else {
        startForeground(NOTIFICATION_ID, notification())
      }
      true
    } catch (e: Exception) {
      false
    }
  }

  /**
   * Nothing records: leaves the foreground and stops, but only if no newer start has been
   * delivered since ([lastStartId]), so a late stop never ends a start still queued behind it.
   */
  private fun finish() {
    if (stopSelfResult(lastStartId)) stopForeground(STOP_FOREGROUND_REMOVE)
  }

  private fun startReader(session: Long, rate: Int) {
    val power = getSystemService(Context.POWER_SERVICE) as PowerManager
    wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG).apply {
      setReferenceCounted(false)
      acquire(WAKE_LOCK_TIMEOUT_MS)
    }
    reader = Reader(session, rate).also { it.start() }
  }

  /** Stops the reader of `session`, if it runs, and lets go of the wake lock. Main thread only. */
  private fun stopReader(session: Long) {
    val r = reader ?: return
    if (r.session != session) return
    r.running = false
    r.join(READER_JOIN_MS)
    reader = null
    wakeLock?.let { if (it.isHeld) it.release() }
    wakeLock = null
  }

  /**
   * Tells Rust; never throws (a missing native method must not end the process). If the native
   * method cannot be reached the failure is logged with fixed words, and Rust ends the session
   * itself when no audio arrives in time (earshot-capture-android's `FIRST_AUDIO_DEADLINE`).
   */
  private fun report(session: Long, code: Int) {
    try {
      nativeFailed(session, code)
    } catch (e: LinkageError) {
      Log.e(LOG_TAG, "capture failed with code $code and the native library could not be told")
    }
  }

  private fun showChannel() {
    val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    val channel = NotificationChannel(CHANNEL_ID, CHANNEL_NAME, NotificationManager.IMPORTANCE_LOW)
    manager.createNotificationChannel(channel)
  }

  private fun notification(): Notification {
    val open = PendingIntent.getActivity(
      this,
      0,
      Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
      PendingIntent.FLAG_IMMUTABLE
    )
    return Notification.Builder(this, CHANNEL_ID)
      .setContentTitle(NOTIFICATION_TITLE)
      .setSmallIcon(android.R.drawable.ic_btn_speak_now)
      .setContentIntent(open)
      .setOngoing(true)
      .build()
  }

  /** After the reader of `session` failed on its own (it reported why): tell the lifecycle. */
  private fun readerEnded(session: Long) {
    Handler(Looper.getMainLooper()).post { dispatch(this, this, CaptureCommand.ReaderEnded(session)) }
  }
  /** Reads the microphone until [running] is cleared or something fails. */
  private inner class Reader(val session: Long, private val rate: Int) : Thread("earshot-capture") {
    @Volatile var running = true

    override fun run() {
      try {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        record()
      } catch (e: Exception) {
        // startRecording's IllegalStateException, or anything else the recorder throws.
        fail(CaptureLifecycle.FAIL_RECORDER)
      } catch (e: LinkageError) {
        // An UnsatisfiedLinkError on the first native call: `report` swallows the next one.
        fail(CaptureLifecycle.FAIL_RECORDER)
      }
    }

    private fun fail(code: Int) {
      report(session, code)
      readerEnded(session)
    }

    private fun record() {
      val record = open()
      if (record == null) {
        fail(CaptureLifecycle.FAIL_RECORDER)
        return
      }
      try {
        record.startRecording()
        if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
          fail(CaptureLifecycle.FAIL_RECORDER)
          return
        }
        val chunk = rate * CHUNK_MS / 1000
        val buf = ShortArray(chunk)
        val stamp = AudioTimestamp()
        // One timestamp source for the whole session, chosen at the first chunk: switching
        // from the recorder's timestamps to the read-return fallback mid-session would step
        // every stamp forward by the input latency.
        var useRecorderTime: Boolean? = null
        // Frames read since the recording started: the position of the next chunk's first frame.
        var position = 0L
        while (running) {
          val n = record.read(buf, 0, chunk)
          if (n < 0) {
            fail(CaptureLifecycle.FAIL_READ)
            return
          }
          if (n == 0) continue
          val recorderTime = recorderTime(record, stamp, position)
          if (useRecorderTime == null) useRecorderTime = recorderTime != null
          val time = if (useRecorderTime) {
            recorderTime ?: NO_TIMESTAMP
          } else {
            val t = System.nanoTime() - n * 1_000_000_000L / rate
            if (t >= 0) t else NO_TIMESTAMP
          }
          nativeChunk(session, buf, n, time)
          position += n
        }
      } finally {
        try {
          record.stop()
        } catch (e: IllegalStateException) {
          // Not recording: nothing to stop.
        }
        record.release()
      }
    }

    /** An initialised recorder, or null (no permission, the microphone in use, a refused rate). */
    private fun open(): AudioRecord? {
      if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
        return null
      }
      val min = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
      if (min <= 0) return null
      // Room for about 200 ms, so a late read does not overrun the recorder.
      val bytes = maxOf(min, rate * 2 / 5)
      val record = try {
        AudioRecord(
          MediaRecorder.AudioSource.MIC,
          rate,
          AudioFormat.CHANNEL_IN_MONO,
          AudioFormat.ENCODING_PCM_16BIT,
          bytes
        )
      } catch (e: Exception) {
        return null
      }
      if (record.state != AudioRecord.STATE_INITIALIZED) {
        record.release()
        return null
      }
      return record
    }

    /**
     * The monotonic time of the frame at `position` from the recorder's own timestamp of a frame
     * position, or null when it gives none.
     */
    private fun recorderTime(record: AudioRecord, stamp: AudioTimestamp, position: Long): Long? {
      if (record.getTimestamp(stamp, AudioTimestamp.TIMEBASE_MONOTONIC) != AudioRecord.SUCCESS) {
        return null
      }
      val time = stamp.nanoTime + (position - stamp.framePosition) * 1_000_000_000L / rate
      return if (time >= 0) time else null
    }
  }
}
