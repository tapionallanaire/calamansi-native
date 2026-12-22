package org.calamansi.native3ds.content

import android.content.Context
import org.json.JSONObject
import java.io.File
import java.io.IOException

/** A game's update, DLC and ROM hack identity, kept by `ctr_runtime::content`. */
object ContentBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    data class Added(val name: String, val version: String)

    data class Status(
        val update: Added?,
        val dlc: List<Added>,
        /** The native code was made for another update or other mods. */
        val rebuild: Boolean,
        /** Why the game can't start as it is. */
        val error: String?,
    )

    fun status(context: Context, key: String, buildDir: File): Status {
        val json = JSONObject(nativeStatus(data(context, key), id(key), buildDir.absolutePath))
        val content = json.optJSONObject("content")
        fun added(o: JSONObject) = Added(o.getString("name"), o.getString("version_name"))
        val dlc = content?.optJSONArray("dlc")
        return Status(
            update = content?.optJSONObject("update")?.let(::added),
            dlc = (0 until (dlc?.length() ?: 0)).map { added(dlc!!.getJSONObject(it)) },
            rebuild = json.optBoolean("rebuild"),
            error = if (json.isNull("error")) null else json.optString("error"),
        )
    }

    fun add(context: Context, key: String, file: File, name: String) {
        answer(nativeAdd(data(context, key), id(key), file.absolutePath, name, keysFile(context).absolutePath))
    }

    fun removeUpdate(context: Context, key: String) {
        answer(nativeRemove(data(context, key), id(key), -1))
    }

    fun removeDlc(context: Context, key: String, index: Int) {
        answer(nativeRemove(data(context, key), id(key), index))
    }

    fun setHack(context: Context, key: String, name: String, old3ds: Boolean, needsUpdate: Int) {
        answer(nativeSetHack(data(context, key), id(key), name, old3ds, needsUpdate))
    }

    /** The file to play for a dump: a .cia still encrypted is decrypted into the app's storage first. */
    fun gameFile(context: Context, key: String, dump: File): File {
        if (!dump.name.endsWith(".cia", ignoreCase = true)) return dump
        val kept = File(GameKey.contentDir(context, key), "game.cia")
        return File(answer(nativeGameFile(dump.absolutePath, kept.absolutePath, keysFile(context).absolutePath)).getString("path"))
    }

    fun romFiles(dump: File): List<String> {
        val files = answer(nativeRomFiles(dump.absolutePath)).getJSONArray("files")
        return List(files.length()) { files.getString(it) }
    }

    /** The player's own aes_keys.txt, copied here when they pick it. The app has no keys of its own. */
    fun keysFile(context: Context) = File(context.noBackupFilesDir, "aes_keys.txt")

    private fun data(context: Context, key: String) = GameKey.dataDir(context, key).absolutePath
    private fun id(key: String) = GameKey.programId(key).toLong(16)

    private fun answer(json: String): JSONObject {
        val answer = JSONObject(json)
        val error = answer.optString("error")
        if (error.isNotEmpty()) throw IOException(error)
        return answer
    }

    private external fun nativeStatus(dataDir: String, titleId: Long, buildDir: String): String
    private external fun nativeAdd(dataDir: String, titleId: Long, file: String, name: String, keys: String): String
    private external fun nativeRemove(dataDir: String, titleId: Long, dlcIndex: Int): String
    private external fun nativeSetHack(dataDir: String, titleId: Long, name: String, old3ds: Boolean, needsUpdate: Int): String
    private external fun nativeGameFile(file: String, kept: String, keys: String): String
    private external fun nativeRomFiles(dump: String): String
}
