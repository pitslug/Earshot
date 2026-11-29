package io.github.pitslug.earshot

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Log
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.KeyStore
import java.security.KeyStoreException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The phone's secrets for Rust (T10.8c): the sync vault key, this device's token and the API key,
 * each wrapped by an AES key that lives in Android Keystore and never leaves it, and kept in the
 * app's private files ([DIR] below `filesDir`, excluded from cloud backup and device transfer by
 * backup_rules.xml and data_extraction_rules.xml). Called only from Rust
 * (earshot-keystore-android's `android.rs`, names in its `bridge.rs`). Glue only: one Keystore,
 * cipher or file call per function; every rule (which file is which secret, the file's shape,
 * what a damaged or missing file means) is Rust's, tested on the host. Exceptions are left to
 * Rust, which reads only their class, never their message. Only [wrap] makes the Keystore key,
 * and never over one the Keystore lists but cannot give; [unwrap] only looks it up, and a key
 * that is not there is a KeyPermanentlyInvalidatedException (a secret that does not open).
 * Every function but [start] is a blocking Keystore or file call: never on the main thread.
 */
object KeystoreSecrets {
  private const val LIBRARY = "earshot_android_lib"
  private const val LOG_TAG = "earshot-keystore"
  private const val PROVIDER = "AndroidKeyStore"
  private const val ALIAS = "earshot-secrets-v1"
  private const val TRANSFORMATION = "AES/GCM/NoPadding"
  private const val KEY_BITS = 256
  private const val TAG_BITS = 128
  private const val DIR = "secrets"
  private const val BUFFER = 4096

  /** Whether the failure to start has been logged (main thread only, as [start]). */
  private var failureLogged = false

  /**
   * Hands Rust the application context. MainActivity calls it in onCreate (main thread); it
   * touches neither the Keystore nor a file. Any failure (a Throwable) is caught and logged once,
   * with fixed words.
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
      Log.e(LOG_TAG, "the phone's secrets are unavailable: they could not be started")
    }
  }

  @JvmStatic
  external fun nativeInit(context: Context): Boolean

  @JvmStatic
  fun wrap(aad: ByteArray, plain: ByteArray): ByteArray {
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.ENCRYPT_MODE, key())
    cipher.updateAAD(aad)
    val sealed = cipher.doFinal(plain)
    return cipher.iv + sealed
  }

  @JvmStatic
  fun unwrap(aad: ByteArray, iv: ByteArray, sealed: ByteArray): ByteArray {
    val key = store().getKey(ALIAS, null) as? SecretKey ?: throw KeyPermanentlyInvalidatedException()
    val cipher = Cipher.getInstance(TRANSFORMATION)
    cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, iv))
    cipher.updateAAD(aad)
    return cipher.doFinal(sealed)
  }

  @JvmStatic
  fun write(context: Context, name: String, blob: ByteArray) {
    val dir = dir(context)
    val temp = File(dir, "$name.tmp")
    FileOutputStream(temp).use { out ->
      out.write(blob)
      out.flush()
      out.fd.sync()
    }
    if (!temp.renameTo(File(dir, name))) throw IOException("not renamed")
  }

  @JvmStatic
  fun read(context: Context, name: String, max: Int): ByteArray? {
    val file = File(File(context.filesDir, DIR), name)
    if (!file.isFile) return null
    file.inputStream().use { stream ->
      val out = ByteArrayOutputStream()
      val buf = ByteArray(BUFFER)
      while (out.size() < max) {
        val n = stream.read(buf, 0, minOf(BUFFER, max - out.size()))
        if (n < 0) break
        out.write(buf, 0, n)
      }
      return out.toByteArray()
    }
  }

  @JvmStatic
  fun delete(context: Context, name: String): Boolean {
    return File(File(context.filesDir, DIR), name).delete()
  }

  private fun dir(context: Context): File {
    val dir = File(context.filesDir, DIR)
    if (!dir.isDirectory && !dir.mkdirs()) throw IOException("no folder")
    return dir
  }

  private fun store(): KeyStore {
    val store = KeyStore.getInstance(PROVIDER)
    store.load(null)
    return store
  }

  @Synchronized
  private fun key(): SecretKey {
    val store = store()
    val existing = store.getKey(ALIAS, null) as? SecretKey
    if (existing != null) return existing
    if (store.containsAlias(ALIAS)) throw KeyStoreException("unreadable")
    val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(KEY_BITS)
      .build()
    val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
    generator.init(spec)
    return generator.generateKey()
  }
}
