// SPDX-License-Identifier: GPL-2.0-or-later

package org.calamansi.native3ds.saves

import android.database.Cursor
import android.database.MatrixCursor
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.util.Log
import android.widget.Toast
import org.calamansi.native3ds.BuildConfig
import org.calamansi.native3ds.R
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.sync.copySave
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.text.DateFormat
import java.util.Date

/**
 * Lists every game's in-game saves in the system file picker, so save editors can open and write them in place.
 * Document IDs are "TITLE", "TITLE/save/...", "TITLE/extra/..." and "TITLE/backups/TIME/save|extra/...",
 * where TITLE is a [GameKey].
 *
 * Reading is always allowed. Writing takes the save lock (so it is refused while a game runs), backs the saves up first
 * (the newest 3 are listed, read-only) and goes to a copy, which takes the save's place when the editor closes the file:
 * an editor that crashes halfway leaves the save as it was. Files can't be made, renamed or deleted here.
 */
class SavesProvider : DocumentsProvider() {
    /** Of the game a document ID is in. */
    private fun vault(id: String) = SaveTransfer.vault(context!!, id.substringBefore('/'))

    override fun onCreate() = true

    override fun queryRoots(projection: Array<String>?): Cursor = MatrixCursor(projection ?: ROOT_COLUMNS).apply {
        newRow().add(Root.COLUMN_ROOT_ID, ROOT).add(Root.COLUMN_FLAGS, Root.FLAG_LOCAL_ONLY).add(Root.COLUMN_TITLE, TITLE)
            .add(Root.COLUMN_DOCUMENT_ID, ROOT).add(Root.COLUMN_ICON, R.mipmap.ic_launcher)
    }

    override fun queryDocument(id: String, projection: Array<String>?): Cursor =
        MatrixCursor(projection ?: DOCUMENT_COLUMNS).also { add(it, id) }

    override fun queryChildDocuments(parent: String, projection: Array<String>?, sortOrder: String?): Cursor {
        val result = MatrixCursor(projection ?: DOCUMENT_COLUMNS)
        children(parent).forEach { add(result, it) }
        return result
    }

    private fun children(parent: String): List<String> = notFound {
        if (parent == ROOT) {
            val games = File(context!!.filesDir, "data/user/savedata").listFiles().orEmpty()
                .filter { it.isDirectory && SaveUnits.HEX16.matches(it.name) }.map { it.name }
            val hacks = RomHacks.installed(context!!)
                .filter { File(SaveTransfer.vault(context!!, it).user, "savedata/${GameKey.programId(it)}").isDirectory }
            return@notFound (games + hacks).sorted()
        }
        val vault = vault(parent)
        val doc = SaveDocument.parse(vault, units(parent), parent)
        when {
            doc.file != null -> doc.file.listFiles().orEmpty().map { "$parent/${it.name}" }
            doc.isBackupList -> vault.backups(doc.title).map { "$parent/${it.name}" }
            else -> listOf(SaveDocument.SAVE, SaveDocument.EXTRA, SaveDocument.BACKUPS).map { "$parent/$it" }.filter { child ->
                val kid = runCatching { SaveDocument.parse(vault, units(child), child) }.getOrNull()
                kid != null && (kid.file?.isDirectory == true || (kid.isBackupList && !doc.isBackup && vault.backups(kid.title).isNotEmpty()))
            }
        }
    }

    private fun units(id: String) = SaveTransfer.units(context!!, id.substringBefore('/').also {
        if (!GameKey.isKey(it)) throw FileNotFoundException("Not a save: $id")
    })

    private fun add(to: MatrixCursor, id: String) = notFound {
        if (id == ROOT) return@notFound row(to, id, TITLE, null, false)
        val doc = SaveDocument.parse(vault(id), units(id), id)
        if (doc.file != null && !doc.file.exists()) throw FileNotFoundException("Not a save: $id")
        val last = id.substringAfterLast('/')
        val name = when {
            doc.isTitle && GameKey.isHack(id) -> "${RomHacks.name(context!!, id)} ($id)"
            doc.isTitle -> CalamansiNativeSaveSync.lookupTitleName(doc.title)?.let { "$it (${doc.title})" } ?: doc.title
            doc.isBackupList -> "Backups (newest 3, read-only)"
            doc.isBackupRoot -> DateFormat.getDateTimeInstance().format(Date(last.toLong()))
            doc.isArchive -> if (last == SaveDocument.SAVE) "Save" else "Extra data"
            else -> last
        }
        row(to, id, name, doc.file, !doc.isBackup)
    }

    private fun row(to: MatrixCursor, id: String, name: String, file: File?, writable: Boolean) {
        val plain = file?.isFile == true
        to.newRow().add(Document.COLUMN_DOCUMENT_ID, id).add(Document.COLUMN_DISPLAY_NAME, name)
            .add(Document.COLUMN_MIME_TYPE, if (plain) "application/octet-stream" else Document.MIME_TYPE_DIR)
            .add(Document.COLUMN_FLAGS, if (plain && writable) Document.FLAG_SUPPORTS_WRITE else 0)
            .add(Document.COLUMN_SIZE, if (plain) file!!.length() else null)
            .add(Document.COLUMN_LAST_MODIFIED, file?.lastModified())
    }

    override fun openDocument(id: String, mode: String, signal: CancellationSignal?): ParcelFileDescriptor = notFound {
        val units = units(id)
        val vault = vault(id)
        val access = ParcelFileDescriptor.parseMode(mode)
        val asked = SaveDocument.parse(vault, units, id)
        if (access == ParcelFileDescriptor.MODE_READ_ONLY) {
            return@notFound ParcelFileDescriptor.open(asked.file?.takeIf { it.isFile } ?: throw FileNotFoundException("Not a save file"), access)
        }
        if (asked.isBackup) throw FileNotFoundException("Backups are read-only")
        val guard = vault.lock(waitMs = 1_000)
        try {
            val live = asked.file?.takeIf { it.isFile } ?: throw FileNotFoundException("Not a save file")
            vault.backup(units)
            val stage = vault.stage()
            val edited = File(stage, "edited")
            copySave(live, edited)
            ParcelFileDescriptor.open(edited, access, Handler(Looper.getMainLooper())) { failure ->
                // Runs once the editor has closed the file, or died with it open.
                try {
                    if (failure != null) throw failure
                    vault.putEdited(edited, live)
                } catch (e: Exception) {
                    Log.w("SavesProvider", "edit of $id", e)
                    Toast.makeText(context, "The edited save wasn't kept, and the old one is unchanged: ${e.message}", Toast.LENGTH_LONG).show()
                } finally {
                    stage.deleteRecursively()
                    guard.close()
                }
            }
        } catch (e: Throwable) {
            guard.close()
            throw e
        }
    }

    /** The picker only expects this one; its text is what an editor can show. */
    private inline fun <T> notFound(work: () -> T): T = try {
        work()
    } catch (e: FileNotFoundException) {
        throw e
    } catch (e: IOException) {
        throw FileNotFoundException(e.message).apply { initCause(e) }
    }

    private companion object {
        const val ROOT = "saves"
        const val TITLE = BuildConfig.APP_NAME + " saves"
        val ROOT_COLUMNS = arrayOf(Root.COLUMN_ROOT_ID, Root.COLUMN_FLAGS, Root.COLUMN_TITLE, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_ICON)
        val DOCUMENT_COLUMNS = arrayOf(
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
            Document.COLUMN_FLAGS, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED,
        )
    }
}

/** What a document ID names. [file] is null for the folders that only exist in the listing. */
internal class SaveDocument private constructor(val title: String, private val path: List<String>, val file: File?) {
    val isTitle get() = path.isEmpty()
    val isBackup get() = path.firstOrNull() == BACKUPS
    val isBackupList get() = isBackup && path.size == 1
    val isBackupRoot get() = isBackup && path.size == 2
    val isArchive get() = path.size == if (isBackup) 3 else 1

    companion object {
        const val SAVE = "save"
        const val EXTRA = "extra"
        const val BACKUPS = "backups"

        /** Fails for anything outside the saves of [units], links included. */
        fun parse(vault: SaveVault, units: SaveUnits, id: String): SaveDocument {
            val parts = id.split('/')
            if (GameKey.programId(parts[0]) != units.title) throw FileNotFoundException("Not a save: $id")
            val path = parts.drop(1)
            var root = vault.user
            var rest = path
            if (path.firstOrNull() == BACKUPS) {
                rest = path.drop(2)
                if (path.size > 1) root = vault.backups(units.title).firstOrNull { it.name == path[1] } ?: throw FileNotFoundException("No such backup")
            }
            if (rest.isEmpty()) return SaveDocument(units.title, path, null)
            val archive = when (rest[0]) {
                SAVE -> units.save
                EXTRA -> units.extra
                else -> null
            } ?: throw FileNotFoundException("Not a save: $id")
            val inside = rest.drop(1).joinToString("/")
            if (rest.size > 1 && inside.isEmpty()) throw FileNotFoundException("Not a save: $id")
            val file = SaveVault.below(File(root, archive), inside)
            return SaveDocument(units.title, path, file)
        }
    }
}
