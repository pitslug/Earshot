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
 * Glue only. [doWork] hands Rust the application context for the vault
 * (KeystoreSecrets.nativeInit) and runs one background pass in Rust (`nativePass`,
 * earshot-android's background_jni.rs) on the worker's own thread, which decides everything: the
 * pass goes only to the relay this phone paired with, and only while sync is on. Its answer is
 * [DONE], [RETRY] or [OFF] (sync is off or the phone is not paired), when the work cancels itself.
 * MainActivity schedules it each time the screen starts ([schedule], KEEP), so turning sync on
 * starts background passes at the next start of the screen, and turning it off or leaving stops
 * them at the next run, which sends nothing.
 */
class BackgroundSync(context: Context, params: WorkerParameters) : Worker(context, params) {
  override fun doWork(): Result {
    val code = try {
      System.loadLibrary(LIBRARY)
      KeystoreSecrets.nativeInit(applicationContext)
      nativePass(applicationContext.dataDir.absolutePath, applicationContext.cacheDir.absolutePath)
    } catch (e: Throwable) {
      RETRY
    }
    return when (code) {
      DONE -> Result.success()
      OFF -> {
        cancel(applicationContext)
        Result.success()
      }
      else -> Result.retry()
    }
  }

  companion object {
    private const val LIBRARY = "earshot_android_lib"
    private const val LOG_TAG = "earshot-sync"
    private const val NAME = "earshot-background-sync"
    private const val MINUTES = 15L
    private const val DONE = 0
    private const val RETRY = 1
    private const val OFF = 2

    /** Enqueues the unique periodic work, keeping one already enqueued (main thread). */
    fun schedule(context: Context) {
      try {
        val constraints = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()
        val request = PeriodicWorkRequest.Builder(BackgroundSync::class.java, MINUTES, TimeUnit.MINUTES).setConstraints(constraints).build()
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)
      } catch (e: Throwable) {
        Log.e(LOG_TAG, "background sync could not be scheduled")
      }
    }

    /** Cancels the unique periodic work. */
    fun cancel(context: Context) {
      WorkManager.getInstance(context).cancelUniqueWork(NAME)
    }

    @JvmStatic
    private external fun nativePass(dataDir: String, cacheDir: String): Int
  }
}
