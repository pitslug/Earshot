package io.github.pitslug.earshot

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.core.content.FileProvider
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.UUID

/** What Rust names a grant with (earshot-android's `vault_folder::GrantArgs`). */
@InvokeArg
class GrantArgs {
  var uri: String = ""
}

/** What Rust keeps when it releases the other grants (earshot-android's `vault_folder::KeepArgs`). */
@InvokeArg
class KeepArgs {
  var keep: String? = null
}

/** What Rust shares a note with (earshot-android's `vault_folder::ShareArgs`). */
@InvokeArg
class ShareArgs {
  var title: String = ""
  var text: String = ""
}

/** What Rust shares a long note with as a file (earshot-android's `vault_folder::ShareFileArgs`). */
@InvokeArg
class ShareFileArgs {
  var title: String = ""
  var fileName: String = ""
  var text: String = ""
}

/**
 * The Obsidian vault folder for Rust (T10.5bc). Registered by earshot-android's `vault_plugin`
 * and called only from Rust (`run_mobile_plugin`): the window's capabilities do not name it.
 * Glue only: which folder is kept, which grant is released and when are Rust's
 * (`vault_folder.rs`, tested on the host). The tree URI goes only to Rust; rejections carry
 * fixed words.
 *
 * [load] hands the vault's JNI the context (`SafDocuments.nativeInit`); [isReady] says whether
 * that worked. [chooseFolder] opens the system folder picker and takes a persisted read and write
 * grant on the folder chosen. [grantHeld] and [releaseGrant] ask about and give back such a
 * grant; [releaseOthers] gives back every grant but one. [shareNote] opens the share sheet with
 * one note as text; no file is written for it. [shareNoteFile] (T10.5, a note Rust judged too
 * long for an Intent's text) writes the note to a subfolder of its own, with a random name, of
 * [SHARED_DIR] in the app's private cache and opens the share sheet with it through the
 * FileProvider (not exported; the read grant goes with the Intent to the app chosen only), so
 * each share has its own URI. Subfolders older than [SHARED_MAX_AGE_MS] are swept when the plugin
 * loads and before each file share; a share that fails deletes its own at once.
 */
@TauriPlugin
class VaultPlugin(private val activity: Activity) : Plugin(activity) {
  companion object {
    /** Rejection codes, the same strings as earshot-android's `vault_folder` (pinned by tests). */
    const val CANCELLED = "cancelled"
    const val NOT_KEPT = "not_kept"
    const val FAILED = "failed"
    /** The cache folder of shared notes (earshot-android's `SHARED_NOTES_DIR`, `file_paths.xml`). */
    const val SHARED_DIR = "shared-notes"
    /** The FileProvider's authority after the package name (the manifest's provider). */
    const val AUTHORITY_SUFFIX = ".fileprovider"
    /** How long a shared note's subfolder is kept (earshot-android's `SHARED_NOTE_MAX_AGE_MS`). */
    const val SHARED_MAX_AGE_MS = 86400000L
    /** A long note's file could not be written (earshot-android's `NOT_WRITTEN`). */
    const val NOT_WRITTEN = "not_written"
  }

  private var ready = false

  override fun load(webView: WebView) {
    sweepShared()
    ready = try {
      SafDocuments.nativeInit(activity)
    } catch (e: Throwable) {
      false
    }
  }

  @Command
  fun isReady(invoke: Invoke) {
    val answer = JSObject()
    answer.put("ready", ready)
    invoke.resolve(answer)
  }

  @Command
  fun chooseFolder(invoke: Invoke) {
    try {
      startActivityForResult(invoke, Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), "folderChosen")
    } catch (e: Exception) {
      invoke.reject("the folder picker could not open", FAILED)
    }
  }

  @ActivityCallback
  fun folderChosen(invoke: Invoke, result: ActivityResult) {
    val tree = result.data?.data
    if (result.resultCode != Activity.RESULT_OK || tree == null) {
      invoke.reject("no folder was chosen", CANCELLED)
      return
    }
    try {
      activity.contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    } catch (e: Exception) {
      invoke.reject("the folder could not be kept", NOT_KEPT)
      return
    }
    val answer = JSObject()
    answer.put("uri", tree.toString())
    invoke.resolve(answer)
  }

  @Command
  fun grantHeld(invoke: Invoke) {
    val args = invoke.parseArgs(GrantArgs::class.java)
    val wanted = Uri.parse(args.uri)
    val held = activity.contentResolver.persistedUriPermissions.any { it.uri == wanted && it.isReadPermission && it.isWritePermission }
    val answer = JSObject()
    answer.put("held", held)
    invoke.resolve(answer)
  }

  @Command
  fun releaseGrant(invoke: Invoke) {
    val args = invoke.parseArgs(GrantArgs::class.java)
    try {
      activity.contentResolver.releasePersistableUriPermission(Uri.parse(args.uri), Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    } catch (e: Exception) {
      // No such grant is held: there is nothing to give back.
    }
    invoke.resolve()
  }

  @Command
  fun releaseOthers(invoke: Invoke) {
    val args = invoke.parseArgs(KeepArgs::class.java)
    val keep = args.keep?.let { Uri.parse(it) }
    for (grant in activity.contentResolver.persistedUriPermissions) {
      if (grant.uri == keep) continue
      val modes = (if (grant.isReadPermission) Intent.FLAG_GRANT_READ_URI_PERMISSION else 0) or (if (grant.isWritePermission) Intent.FLAG_GRANT_WRITE_URI_PERMISSION else 0)
      try {
        activity.contentResolver.releasePersistableUriPermission(grant.uri, modes)
      } catch (e: Exception) {
        // Gone meanwhile: nothing more to give back.
      }
    }
    invoke.resolve()
  }

  @Command
  fun shareNote(invoke: Invoke) {
    val args = invoke.parseArgs(ShareArgs::class.java)
    val send = Intent(Intent.ACTION_SEND)
    send.type = "text/markdown"
    send.putExtra(Intent.EXTRA_SUBJECT, args.title)
    send.putExtra(Intent.EXTRA_TEXT, args.text)
    try {
      activity.startActivity(Intent.createChooser(send, null))
    } catch (e: Exception) {
      invoke.reject("the share sheet could not open", FAILED)
      return
    }
    invoke.resolve()
  }

  @Command
  fun shareNoteFile(invoke: Invoke) {
    val args = invoke.parseArgs(ShareFileArgs::class.java)
    val dir = File(File(activity.cacheDir, SHARED_DIR), UUID.randomUUID().toString())
    val note = File(dir, args.fileName)
    val uri: Uri
    try {
      sweepShared()
      if (note.parentFile != dir || note.name != args.fileName || args.fileName.startsWith(".")) throw IllegalArgumentException()
      dir.mkdirs()
      note.writeText(args.text)
      uri = FileProvider.getUriForFile(activity, activity.packageName + AUTHORITY_SUFFIX, note)
    } catch (e: Exception) {
      dir.deleteRecursively()
      invoke.reject("the note could not be written for sharing", NOT_WRITTEN)
      return
    }
    val send = Intent(Intent.ACTION_SEND)
    send.type = "text/markdown"
    send.putExtra(Intent.EXTRA_SUBJECT, args.title)
    send.putExtra(Intent.EXTRA_STREAM, uri)
    send.clipData = ClipData.newRawUri(args.title, uri)
    send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    try {
      activity.startActivity(Intent.createChooser(send, null))
    } catch (e: Exception) {
      dir.deleteRecursively()
      invoke.reject("the share sheet could not open the note", FAILED)
      return
    }
    invoke.resolve()
  }

  private fun sweepShared() {
    try {
      val now = System.currentTimeMillis()
      for (entry in File(activity.cacheDir, SHARED_DIR).listFiles() ?: emptyArray()) {
        val age = now - entry.lastModified()
        if (age > SHARED_MAX_AGE_MS || age < -SHARED_MAX_AGE_MS) entry.deleteRecursively()
      }
    } catch (e: Exception) {
      // Unreadable now: the next file share or start tries again.
    }
  }
}
