package org.calamansi.native3ds.emulation

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.webkit.MimeTypeMap
import org.calamansi.native3ds.BuildConfig
import org.calamansi.native3ds.R
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.home.LibraryBridge
import org.calamansi.native3ds.settings.say
import org.calamansi.native3ds.ui.Sheet
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException

/**
 * The folders of the emulation that a player puts files in or takes them from, for file managers: plugins, and textures
 * that a game saved. A ROM hack has both of its own. The rest of the emulation's folder stays out of reach.
 *
 * Document IDs are "PLACE" and "PLACE/path", where PLACE is "plugins" or "textures", with "@KEY" for a ROM hack's.
 */
class EmulationProvider : DocumentsProvider() {
    override fun onCreate() = true

    override fun queryRoots(projection: Array<String>?): Cursor = MatrixCursor(projection ?: ROOT_COLUMNS).apply {
        newRow().add(Root.COLUMN_ROOT_ID, ROOT).add(Root.COLUMN_FLAGS, Root.FLAG_LOCAL_ONLY or Root.FLAG_SUPPORTS_CREATE).add(Root.COLUMN_TITLE, TITLE)
            .add(Root.COLUMN_DOCUMENT_ID, ROOT).add(Root.COLUMN_ICON, R.mipmap.ic_launcher)
    }

    override fun queryDocument(id: String, projection: Array<String>?): Cursor = MatrixCursor(projection ?: DOCUMENT_COLUMNS).also { add(it, id) }

    override fun queryChildDocuments(parent: String, projection: Array<String>?, sortOrder: String?): Cursor {
        val result = MatrixCursor(projection ?: DOCUMENT_COLUMNS)
        if (parent == ROOT) {
            val hacks = RomHacks.installed(context!!).filter { LibraryBridge.userDir(context!!, it).isDirectory }
            for (place in listOf("") + hacks.map { "@$it" }) for (kind in FOLDERS.keys) add(result, kind + place)
        } else {
            file(parent).listFiles().orEmpty().forEach { add(result, "$parent/${it.name}") }
        }
        result.setNotificationUri(context!!.contentResolver, children(parent))
        return result
    }

    /** Also for the file managers that take a whole folder. */
    override fun isChildDocument(parent: String, id: String) = parent == ROOT || id == parent || id.startsWith("$parent/")

    /** What a file manager watches while it shows the folder. */
    private fun children(parent: String) = DocumentsContract.buildChildDocumentsUri("${context!!.packageName}.files", parent)

    private fun changed(parent: String) = context!!.contentResolver.notifyChange(children(parent), null)

    private fun file(id: String): File {
        val place = id.substringBefore('/')
        val folder = folder(context!!, place)
        if ('/' !in id) folder.mkdirs()
        return below(folder, id.substringAfter('/', ""))
    }

    private fun add(to: MatrixCursor, id: String) {
        val row = to.newRow().add(Document.COLUMN_DOCUMENT_ID, id)
        if (id == ROOT) {
            row.add(Document.COLUMN_DISPLAY_NAME, TITLE).add(Document.COLUMN_MIME_TYPE, Document.MIME_TYPE_DIR).add(Document.COLUMN_FLAGS, 0)
            return
        }
        val file = file(id)
        if (!file.exists()) throw FileNotFoundException("There is no $id")
        val top = '/' !in id
        val name = if (!top) file.name else FOLDERS.getValue(id.substringBefore('@')).first + id.substringAfter('@', "").let { if (it.isEmpty()) "" else " of ${RomHacks.name(context!!, it)}" }
        val own = if (top) 0 else Document.FLAG_SUPPORTS_DELETE or Document.FLAG_SUPPORTS_RENAME
        row.add(Document.COLUMN_DISPLAY_NAME, name)
            .add(Document.COLUMN_MIME_TYPE, if (file.isDirectory) Document.MIME_TYPE_DIR else MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase()) ?: "application/octet-stream")
            .add(Document.COLUMN_FLAGS, own or if (file.isDirectory) Document.FLAG_DIR_SUPPORTS_CREATE else Document.FLAG_SUPPORTS_WRITE)
            .add(Document.COLUMN_SIZE, if (file.isFile) file.length() else null)
            .add(Document.COLUMN_LAST_MODIFIED, file.lastModified())
    }

    override fun openDocument(id: String, mode: String, signal: CancellationSignal?): ParcelFileDescriptor =
        ParcelFileDescriptor.open(file(id).takeIf { it.isFile } ?: throw FileNotFoundException("There is no $id"), ParcelFileDescriptor.parseMode(mode))

    override fun createDocument(parent: String, type: String, name: String): String {
        val folder = file(parent)
        val free = generateSequence(1) { it + 1 }.map { if (it == 1) name else "${name.substringBeforeLast('.')} ($it)" + name.substringAfterLast('.', "").let { end -> if (end.isEmpty()) "" else ".$end" } }
            .first { !below(folder, it).exists() }
        val made = below(folder, free)
        if (!(if (type == Document.MIME_TYPE_DIR) made.mkdir() else made.createNewFile())) throw FileNotFoundException("$free can't be made")
        changed(parent)
        return "$parent/$free"
    }

    override fun deleteDocument(id: String) {
        if ('/' !in id || !file(id).deleteRecursively()) throw FileNotFoundException("$id can't be deleted")
        changed(id.substringBeforeLast('/'))
    }

    override fun renameDocument(id: String, name: String): String {
        val parent = id.substringBeforeLast('/', "")
        if (parent.isEmpty()) throw FileNotFoundException("$id keeps its name")
        val to = below(file(parent), name)
        if (to.exists() || !file(id).renameTo(to)) throw FileNotFoundException("$id can't be renamed")
        changed(parent)
        return "$parent/$name"
    }

    companion object {
        private const val ROOT = "root"
        private const val TITLE = BuildConfig.APP_NAME + " files"

        /** What a file manager calls them, and where they are in a folder of saves: "User folder" in backend/DESIGN.md. */
        private val FOLDERS = linkedMapOf("plugins" to ("Plugins" to "user/sdmc/luma/plugins"), "textures" to ("Saved textures" to "emulation/dump/textures"))

        private val ROOT_COLUMNS = arrayOf(Root.COLUMN_ROOT_ID, Root.COLUMN_FLAGS, Root.COLUMN_TITLE, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_ICON)
        private val DOCUMENT_COLUMNS = arrayOf(
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
            Document.COLUMN_FLAGS, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED,
        )

        private fun folder(context: Context, place: String): File {
            val key = place.substringAfter('@', "")
            val path = FOLDERS[place.substringBefore('@')]?.second
            if (path == null || key.isNotEmpty() && !GameKey.isKey(key)) throw FileNotFoundException("There is no $place")
            return File(GameKey.dataDir(context, key), path)
        }

        /** [path] in [folder]. Fails for one that leads out of it, by its dots or by a link. */
        internal fun below(folder: File, path: String): File {
            val file = File(folder, path)
            val inside = try {
                file.canonicalFile.startsWith(folder.canonicalFile)
            } catch (e: IOException) {
                false
            }
            if (!inside || path.split('/').any { it == "." || it == ".." }) throw FileNotFoundException("There is no $path")
            return file
        }

        fun open(act: Activity) {
            Sheet(act).setTitle("Plugin and texture folders")
                .setMessage(
                    "File managers show these folders as \"$TITLE\" in their list of places.\n\n" +
                        "Plugins: put a .3gx file into a folder named after the game's title ID, or call it default.3gx to use it with every game.\n\n" +
                        "Saved textures: what \"Save the game's textures\" wrote, in a folder for each game.",
                )
                .setPositiveButton("Open") { _, _ ->
                    val root = DocumentsContract.buildRootUri("${act.packageName}.files", ROOT)
                    try {
                        act.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(root, Root.MIME_TYPE_ITEM))
                    } catch (e: RuntimeException) { // none that opens places, or one that is not let in
                        say(act, "No file manager here opens it directly. Open yours and look for \"$TITLE\".")
                    }
                }
                .setNegativeButton("Close", null).show()
        }
    }
}
