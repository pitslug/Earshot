package io.github.pitslug.earshot

import android.content.Context
import android.util.Log
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequest
import androidx.work.WorkManager
import androidx.work.Worker
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit

/**
 * Sync while Earshot is in the background (T10.8vb): one WorkManager worker, unique periodic work
 * about every [MINUTES] minutes (the platform's minimum) while a network is connected. Doze and
 * battery saver delay it as the platform does; there is no foreground service, notification,
 * exact alarm or battery-optimisation exemption.
 *
 * Glue only; every decision is Rust's. Rust (earshot-android's background_jni.rs and
 * background_work.rs) calls [schedule] and [cancel] from its own threads whenever the store opens,
 * the phone joins a vault or leaves it, after reading whether this phone is paired with sync on;
 * nothing in Kotlin schedules or cancels. [start] hands Rust the application context
 * (MainActivity.onCreate, and the worker in a process WorkManager started). [doWork] hands the
 * vault its context and runs one background pass in Rust (`nativePass`) on the worker's own
 * thread; its answer is [RETRY] (run again later) or anything else (success).
 */
class BackgroundSync(context: Context, params: WorkerParameters) : Worker(context, params) {
  override fun doWork(): Result {
    val code = try {
      System.loadLibrary(LIBRARY)
      KeystoreSecrets.nativeInit(applicationContext)
      nativeInit(applicationContext)
      nativePass(applicationContext.dataDir.absolutePath, applicationContext.cacheDir.absolutePath)
    } catch (e: Throwable) {
      RETRY
    }
    return if (code == RETRY) Result.retry() else Result.success()
  }

  companion object {
    private const val LIBRARY = "earshot_android_lib"
    private const val LOG_TAG = "earshot-sync"
    private const val NAME = "earshot-background-sync"
    private const val MINUTES = 15L
    private const val RETRY = 1

    /** Whether the failure to start has been logged (main thread only, as [start]). */
    private var failureLogged = false

    /**
     * Hands Rust the application context. MainActivity calls it in onCreate (main thread); it
     * schedules nothing itself. Any failure (a Throwable) is caught and logged once, with fixed
     * words.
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
        Log.e(LOG_TAG, "background sync is unavailable: it could not be started")
      }
    }

    /** Enqueues the unique periodic work, keeping one already enqueued (Rust calls it). */
    @JvmStatic
    fun schedule(context: Context) {
      val constraints = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()
      val request = PeriodicWorkRequest.Builder(BackgroundSync::class.java, MINUTES, TimeUnit.MINUTES).setConstraints(constraints).build()
      WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)
    }

    /** Cancels the unique periodic work (Rust calls it). */
    @JvmStatic
    fun cancel(context: Context) {
      WorkManager.getInstance(context).cancelUniqueWork(NAME)
    }

    @JvmStatic
    private external fun nativeInit(context: Context): Boolean

    @JvmStatic
    private external fun nativePass(dataDir: String, cacheDir: String): Int
  }
}
