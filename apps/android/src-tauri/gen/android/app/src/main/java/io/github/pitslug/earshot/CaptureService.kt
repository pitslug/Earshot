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

/**
 * The microphone foreground service (T10.3, PLAN D7): reads PCM16 mono from [AudioRecord] on
 * its own thread and hands every chunk to Rust through [nativeChunk], a JNI method in the same
 * process (earshot-capture-android's `android.rs`). PCM never goes through Tauri's plugin IPC.
 *
 * Started only by [RecorderPlugin] while the app is in the foreground, with the session id Rust
 * gave it; stopped by Rust through the plugin. It is never restarted by the system
 * ([START_NOT_STICKY]): a recording the system ended is reported to Rust as [FAIL_SERVICE_ENDED].
 * A partial wake lock keeps the CPU running while the screen is off.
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

    const val EXTRA_SESSION = "io.github.pitslug.earshot.extra.SESSION"
    const val EXTRA_RATE = "io.github.pitslug.earshot.extra.RATE"

    /** Failure codes, the same numbers as earshot-capture-android's `FAIL_*` (pinned by its tests). */
    const val FAIL_RECORDER = 1
    const val FAIL_READ = 2
    const val FAIL_SERVICE_ENDED = 3
    const val FAIL_FOREGROUND = 4

    /** No timestamp for a chunk (earshot-capture-android's `NO_TIMESTAMP`). */
    private const val NO_TIMESTAMP = -1L

    /** Length of one read: 20 ms. */
    private const val CHUNK_MS = 20

    /** How long [onDestroy] waits for the reader thread to finish its last read. */
    private const val READER_JOIN_MS = 500L

    init {
      // Already loaded by the activity in this process; loading again is a no-op.
      System.loadLibrary("earshot_android_lib")
    }

    /** Starts the service for `session` at `rate` Hz. Call only while the app is in the foreground. */
    fun start(context: Context, session: Long, rate: Int) {
      val intent = Intent(context, CaptureService::class.java)
        .putExtra(EXTRA_SESSION, session)
        .putExtra(EXTRA_RATE, rate)
      context.startForegroundService(intent)
    }

    /** Stops the service, if it runs. */
    fun stop(context: Context) {
      context.stopService(Intent(context, CaptureService::class.java))
    }
  }

  /** Queues `frames` samples of `pcm`, the first captured at `timeNanos` (monotonic clock). */
  external fun nativeChunk(session: Long, pcm: ShortArray, frames: Int, timeNanos: Long)

  /** The service stopped capturing on its own with one of the `FAIL_*` codes. */
  external fun nativeFailed(session: Long, code: Int)

  private var reader: Reader? = null
  private var wakeLock: PowerManager.WakeLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val session = intent?.getLongExtra(EXTRA_SESSION, 0L) ?: 0L
    val rate = intent?.getIntExtra(EXTRA_RATE, 0) ?: 0
    if (reader != null) {
      // Already recording: a second start changes nothing.
      return START_NOT_STICKY
    }
    if (session <= 0L || rate <= 0) {
      stopSelf()
      return START_NOT_STICKY
    }
    try {
      showChannel()
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
      } else {
        startForeground(NOTIFICATION_ID, notification())
      }
    } catch (e: Exception) {
      nativeFailed(session, FAIL_FOREGROUND)
      stopSelf()
      return START_NOT_STICKY
    }
    val power = getSystemService(Context.POWER_SERVICE) as PowerManager
    wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG).apply {
      setReferenceCounted(false)
      acquire()
    }
    reader = Reader(session, rate).also { it.start() }
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    reader?.let {
      it.running = false
      it.join(READER_JOIN_MS)
      // Ignored by Rust when it asked for the stop (the session is closed by then).
      nativeFailed(it.session, FAIL_SERVICE_ENDED)
    }
    reader = null
    wakeLock?.let { if (it.isHeld) it.release() }
    wakeLock = null
    super.onDestroy()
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

  /** Stops the service from the reader thread after a failure it reported. */
  private fun stopFromReader() {
    Handler(Looper.getMainLooper()).post { stopSelf() }
  }

  /** Reads the microphone until [running] is cleared or a read fails. */
  private inner class Reader(val session: Long, private val rate: Int) : Thread("earshot-capture") {
    @Volatile var running = true

    override fun run() {
      Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
      val record = open()
      if (record == null) {
        nativeFailed(session, FAIL_RECORDER)
        stopFromReader()
        return
      }
      try {
        record.startRecording()
        if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
          nativeFailed(session, FAIL_RECORDER)
          stopFromReader()
          return
        }
        val chunk = rate * CHUNK_MS / 1000
        val buf = ShortArray(chunk)
        val stamp = AudioTimestamp()
        // Frames read since the recording started: the position of the next chunk's first frame.
        var position = 0L
        while (running) {
          val n = record.read(buf, 0, chunk)
          if (n < 0) {
            nativeFailed(session, FAIL_READ)
            stopFromReader()
            return
          }
          if (n == 0) continue
          nativeChunk(session, buf, n, chunkTime(record, stamp, position, n))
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
     * The monotonic time of the chunk's first frame: from the recorder's own timestamp of a
     * frame position when it gives one, else the time the read returned less the chunk's length.
     */
    private fun chunkTime(record: AudioRecord, stamp: AudioTimestamp, position: Long, frames: Int): Long {
      if (record.getTimestamp(stamp, AudioTimestamp.TIMEBASE_MONOTONIC) == AudioRecord.SUCCESS) {
        val time = stamp.nanoTime + (position - stamp.framePosition) * 1_000_000_000L / rate
        if (time >= 0) return time
      }
      val time = System.nanoTime() - frames * 1_000_000_000L / rate
      return if (time >= 0) time else NO_TIMESTAMP
    }
  }
}
