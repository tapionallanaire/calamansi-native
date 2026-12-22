// SPDX-License-Identifier: GPL-2.0-or-later
// A game's in-game saves to and from the player's files, and the saves' lock while a game runs. Everything here blocks:
// call it off the main thread. Each job throws with what to tell the player, or returns it.

package org.calamansi.native3ds.saves

import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.util.Log
import org.calamansi.native3ds.DumpHeader
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream

object SaveTransfer {
    private const val TAG = "SaveTransfer"
    private const val KEPT = "Your previous saves are kept: Undo brings them back."
    private const val EXTDATA = "extdata_"

    private fun prefs(context: Context) = context.getSharedPreferences("saves", Context.MODE_PRIVATE)

    /** Where a game's saves are; [title] is a [GameKey] here and below, and a ROM hack's saves are its own. */
    fun vault(context: Context, title: String): SaveVault = GameKey.dataDir(context, title).let { data ->
        if (GameKey.isHack(title)) SaveVault(data, File(data, "user")) else SaveVault(context.filesDir)
    }

    /** The parts of a game's save. The extra data ID comes from the game file, read once and then remembered. */
    fun units(context: Context, title: String): SaveUnits {
        val program = GameKey.programId(title)
        val known = prefs(context).getString(EXTDATA + program, null)
        val id = known ?: dumps(context, title).firstNotNullOfOrNull { DumpHeader.extdataId(it) }
            ?.also { prefs(context).edit().putString(EXTDATA + program, it).apply() }
        return SaveUnits(program, id?.ifEmpty { null })
    }

    private fun dumps(context: Context, title: String): List<File> = listOfNotNull(
        runCatching { JSONObject(File(context.filesDir, "builds/$title/manifest.json").readText()).getString("dump_path") }.getOrNull(),
        context.getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE).getString("dump_$title", null),
    ).map(::File).filter { it.isFile && DumpHeader.titleId(it) == GameKey.programId(title) }

    /** The extra data ID of each game it is known for, by title ID. */
    fun knownExtdata(context: Context): Map<String, String> = prefs(context).all.entries
        .filter { (key, value) -> key.startsWith(EXTDATA) && value is String && value.isNotEmpty() }
        .associate { (key, value) -> key.removePrefix(EXTDATA) to value as String }

    /**
     * Takes the saves for a game about to start, which finishes a restore or sync that was cut short, and brings in an
     * emulator's save on the first start. Close the guard once the game has let go of its files. The text is for the
     * player, if there is something to say.
     */
    fun openForGame(context: Context, title: String): Pair<SaveVault.Guard, String?> {
        val vault = vault(context, title)
        val guard = vault.lock(waitMs = 10_000)
        // a ROM hack never starts on the original's save
        if (!SaveUnits.HEX16.matches(title)) return guard to null
        val note = try {
            val units = units(context, title)
            if (AzaharSaves.importFirst(vault, units, Environment.getExternalStorageDirectory())) {
                replaced(context, title, units.paths)
                "Brought in this game's save from your other 3DS emulator."
            } else {
                null
            }
        } catch (e: Exception) {
            Log.w(TAG, "first import for $title", e)
            "Couldn't bring in this game's save from your other 3DS emulator: ${e.message} It is still there: try again from Saves on the game's page."
        }
        return guard to note
    }

    /** Tells the sync that these parts changed here. The saves themselves are done, so its trouble isn't theirs. */
    private fun replaced(context: Context, title: String, parts: List<String>) {
        // the synced folder has one place for a title ID, which is the original's
        if (GameKey.isHack(title)) return
        val vault = vault(context, title)
        runCatching { CalamansiNativeSaveSync.savesReplaced(context, parts.map { File(vault.user, it) }) }
            .onFailure { Log.w(TAG, "save sync after a restore", it) }
    }

    fun export(context: Context, title: String, to: Uri): String {
        val vault = vault(context, title)
        val units = units(context, title)
        var writing = false
        try {
            vault.lock().use {
                val stage = vault.stage()
                try {
                    // Made here first: the chosen file may be an earlier backup, so it is touched only once there is a new one.
                    val zip = File(stage, "export.zip")
                    zip.outputStream().use { SaveZip.export(vault.user, units, it) }
                    writing = true
                    val out = context.contentResolver.openOutputStream(to, "wt") ?: throw IOException("Cannot write the chosen file.")
                    out.use { zip.inputStream().use { input -> input.copyTo(it) } }
                } finally {
                    stage.deleteRecursively()
                }
            }
        } catch (e: Exception) {
            // Half a backup, or the empty file the picker made, must not lie around looking like one.
            runCatching {
                if (writing || nodes(context, to, to).first().size == 0L) DocumentsContract.deleteDocument(context.contentResolver, to)
            }
            throw e
        }
        return "Saves exported." + if (prefs(context).contains(EXTDATA + GameKey.programId(title))) "" else
            "\n\nOnly the main save is in it: without the game file this app can't tell which extra data is this game's."
    }

    fun restore(context: Context, title: String, from: Uri): String {
        val vault = vault(context, title)
        val units = units(context, title)
        var leftOut = false
        vault.lock().use {
            withCopy(context, vault, from, SaveBudget.MAX_BYTES) { zip ->
                replaced(context, title, vault.replace(units) { into -> leftOut = SaveZip.unpack(zip, units, into) })
            }
        }
        return "Saves restored. $KEPT" + if (!leftOut) "" else
            "\n\nThe backup's extra data was left out: without the game file this app can't tell whether it is this game's."
    }

    /** Copies a picked file next to the saves for as long as [use] needs it. */
    private fun <T> withCopy(context: Context, vault: SaveVault, from: Uri, limit: Long, use: (File) -> T): T {
        val stage = vault.stage()
        try {
            val copy = File(stage, "picked")
            open(context, from).use { input -> FileOutputStream(copy).use { SaveBudget(limit).copy(input, it, "The file", -1) } }
            return use(copy)
        } finally {
            stage.deleteRecursively()
        }
    }

    private fun open(context: Context, uri: Uri): InputStream =
        context.contentResolver.openInputStream(uri) ?: throw IOException("Cannot read the chosen file.")

    /** The slots a loose save file can go to, and which of them it looks like. */
    fun looseSlots(context: Context, title: String, from: Uri): Pair<List<String>, String?> {
        val vault = vault(context, title)
        vault.lock().use {
            val slots = LooseSave.slots(vault, units(context, title))
            if (slots.isEmpty()) throw IOException("This game has no save yet. Start the game and save once, then import the file over it.")
            return slots to withCopy(context, vault, from, LooseSave.MAX_BYTES) { LooseSave.suggest(slots, displayName(context, from), it) }
        }
    }

    fun importLoose(context: Context, title: String, slot: String, from: Uri): String {
        val vault = vault(context, title)
        val units = units(context, title)
        vault.lock().use {
            withCopy(context, vault, from, LooseSave.MAX_BYTES) { LooseSave.import(vault, units, slot, it) }
            replaced(context, title, listOf(units.save))
        }
        return "$slot was replaced. $KEPT"
    }

    fun installedEmulatorSaves(title: String) =
        AzaharSaves.installed(Environment.getExternalStorageDirectory(), GameKey.programId(title))

    /** The game's save in a folder the player picked; more than one is refused, since a guess could be the wrong one. */
    fun findEmulatorSave(context: Context, title: String, tree: Uri): AzaharSaves.Found {
        val program = GameKey.programId(title)
        val found = AzaharSaves.find(treeNode(context, tree), program)
        val path = "title/${program.take(8)}/${program.drop(8)}/data"
        return when (found.size) {
            0 -> throw IOException("No save for this game ($path) in that folder. Choose the emulator's own folder or its sdmc folder.")
            1 -> found[0]
            else -> throw IOException("That folder holds ${found.size} saves for this game (${found.joinToString { it.where }}). Choose the folder of the one you want.")
        }
    }

    fun importEmulatorSave(context: Context, title: String, found: AzaharSaves.Found): String {
        val vault = vault(context, title)
        val units = units(context, title)
        vault.lock().use {
            val note = AzaharSaves.import(vault, units, found)
            replaced(context, title, units.paths)
            return "Saves imported. $KEPT" + if (note == null) "" else "\n\n$note"
        }
    }

    /** Copies a running game's save aside. Only for the holder of the lock [openForGame] took. */
    fun backup(context: Context, title: String) {
        if (GameKey.isKey(title)) vault(context, title).backup(units(context, title))
    }

    fun undo(context: Context, title: String): String {
        val vault = vault(context, title)
        vault.lock().use { replaced(context, title, vault.undo(GameKey.programId(title))) }
        return "Earlier saves are back. Undo again to switch back."
    }

    // ---- picked files and folders ----

    private val COLUMNS = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE)

    private fun displayName(context: Context, uri: Uri): String =
        runCatching { nodes(context, uri, uri).first().name }.getOrDefault("")

    private fun treeNode(context: Context, tree: Uri): SaveNode =
        nodes(context, tree, DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))).firstOrNull()
            ?: throw IOException("Cannot read the chosen folder.")

    /** One node for each document [query] lists. A folder a provider fails to list is an error, never an empty folder. */
    private fun nodes(context: Context, tree: Uri, query: Uri): List<SaveNode> {
        val cursor = try {
            context.contentResolver.query(query, COLUMNS, null, null, null)
        } catch (e: RuntimeException) {
            throw IOException("Cannot read the chosen folder.", e)
        } ?: throw IOException("Cannot read the chosen folder.")
        return cursor.use { c ->
            if (c.extras?.getBoolean(DocumentsContract.EXTRA_LOADING) == true) throw IOException("The chosen folder is still loading. Try again in a moment.")
            c.extras?.getString(DocumentsContract.EXTRA_ERROR)?.let { throw IOException(it) }
            generateSequence { if (c.moveToNext()) c else null }.map {
                val id = it.getString(0)
                SaveNode(
                    it.getString(1).orEmpty(),
                    it.getString(2) == Document.MIME_TYPE_DIR,
                    if (it.isNull(3)) -1 else it.getLong(3),
                    { nodes(context, tree, DocumentsContract.buildChildDocumentsUriUsingTree(tree, id)) },
                    { open(context, DocumentsContract.buildDocumentUriUsingTree(tree, id)) },
                )
            }.toList()
        }
    }
}
