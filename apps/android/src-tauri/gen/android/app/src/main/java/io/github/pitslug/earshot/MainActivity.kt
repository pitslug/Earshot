package io.github.pitslug.earshot

import android.os.Bundle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    DeviceReadings.start(this)
    KeystoreSecrets.start(this)
  }

  override fun onStart() {
    super.onStart()
    BackgroundSync.schedule(this)
  }
}
