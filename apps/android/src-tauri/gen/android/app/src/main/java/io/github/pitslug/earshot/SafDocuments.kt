package io.github.pitslug.earshot

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import java.io.ByteArrayOutputStream
import java.io.FileNotFoundException

/**
 * The Storage Access Framework calls of the Obsidian vault (T10.5bb), called only from Rust
 * (earshot-vault-android's `android.rs`, names in its `bridge.rs`). Each function is one
 * DocumentsContract or ContentResolver call on the documents of one tree, glue only: every rule
 * (what a row means, deleting a document whose row cannot be read back, putting a rename back,
 * which exception is which error) is Rust's, tested on the host. Rows go back as plain arrays,
 * [COLUMNS] strings per row, null where the provider gives none. Exceptions are left to Rust,
 * which reads only their class, never their message.
 */
object SafDocuments {
  /** The columns of a row, in this order (earshot-vault-android's `bridge::COLUMNS`). */
  private val COLUMNS = arrayOf(
    Document.COLUMN_DOCUMENT_ID,
    Document.COLUMN_DISPLAY_NAME,
    Document.COLUMN_MIME_TYPE,
    Document.COLUMN_SIZE,
    Document.COLUMN_LAST_MODIFIED,
  )

  private const val BUFFER = 65536

  /**
   * Hands Rust the application context and answers whether Rust is ready. Called by the vault
   * plugin's `load` (T10.5bc), after Tauri has loaded the native library; nothing calls it
   * before then. Every other function is a blocking binder call: never on the main thread.
   */
  @JvmStatic
  external fun nativeInit(context: Context): Boolean

  @JvmStatic
  fun treeDocumentId(tree: String): String {
    return DocumentsContract.getTreeDocumentId(Uri.parse(tree))
  }

  @JvmStatic
  fun query(context: Context, tree: String, doc: String): Array<String?> {
    return rows(context, uri(tree, doc))
  }

  @JvmStatic
  fun children(context: Context, tree: String, dir: String): Array<String?> {
    return rows(context, DocumentsContract.buildChildDocumentsUriUsingTree(Uri.parse(tree), dir))
  }

  @JvmStatic
  fun create(context: Context, tree: String, dir: String, mime: String, name: String): String? {
    val made = DocumentsContract.createDocument(context.contentResolver, uri(tree, dir), mime, name)
    return made?.let { DocumentsContract.getDocumentId(it) }
  }

  @JvmStatic
  fun rename(context: Context, tree: String, doc: String, name: String): String? {
    val renamed = DocumentsContract.renameDocument(context.contentResolver, uri(tree, doc), name)
    return renamed?.let { DocumentsContract.getDocumentId(it) }
  }

  @JvmStatic
  fun delete(context: Context, tree: String, doc: String): Boolean {
    return DocumentsContract.deleteDocument(context.contentResolver, uri(tree, doc))
  }

  @JvmStatic
  fun read(context: Context, tree: String, doc: String, max: Int): ByteArray {
    val input = context.contentResolver.openInputStream(uri(tree, doc)) ?: throw FileNotFoundException("no stream")
    input.use { stream ->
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
  fun write(context: Context, tree: String, doc: String, content: ByteArray) {
    val file = context.contentResolver.openFileDescriptor(uri(tree, doc), "w") ?: throw FileNotFoundException("no file")
    ParcelFileDescriptor.AutoCloseOutputStream(file).use { out ->
      out.write(content)
      out.flush()
      out.fd.sync()
    }
  }

  private fun uri(tree: String, doc: String): Uri {
    return DocumentsContract.buildDocumentUriUsingTree(Uri.parse(tree), doc)
  }

  private fun rows(context: Context, uri: Uri): Array<String?> {
    val cursor = context.contentResolver.query(uri, COLUMNS, null, null, null) ?: throw IllegalStateException("no cursor")
    cursor.use { c ->
      val out = ArrayList<String?>()
      while (c.moveToNext()) {
        for (column in COLUMNS) {
          val i = c.getColumnIndex(column)
          out.add(if (i < 0 || c.isNull(i)) null else c.getString(i))
        }
      }
      return out.toTypedArray()
    }
  }
}
