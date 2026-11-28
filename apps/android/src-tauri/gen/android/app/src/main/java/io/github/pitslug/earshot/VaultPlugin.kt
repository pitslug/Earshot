package io.github.pitslug.earshot

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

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
 * one note as text; no file is written for it. Each rejection code is raised on one path only.
 */
@TauriPlugin
class VaultPlugin(private val activity: Activity) : Plugin(activity) {
  companion object {
    /** Rejection codes, the same strings as earshot-android's `vault_folder` (pinned by tests). */
    const val CANCELLED = "cancelled"
    const val NOT_KEPT = "not_kept"
    const val FAILED = "failed"
  }

  private var ready = false

  override fun load(webView: WebView) {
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
}
