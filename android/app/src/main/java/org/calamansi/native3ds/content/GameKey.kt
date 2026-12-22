package org.calamansi.native3ds.content

import android.content.Context
import java.io.File
import java.util.Locale

/**
 * What a game's native code, saves, settings and mods are filed under: its title ID, or for a ROM hack its original's
 * title ID and the hack's short name (`0004000000179800-vow`), so that both can be installed.
 */
object GameKey {
    private val form = Regex("([0-9A-Fa-f]{16})(?:-([a-z0-9]{1,24}))?")

    fun isKey(key: String) = form.matches(key)

    fun normalize(key: String): String = key.substringBefore('-').uppercase(Locale.ROOT) +
        key.substringAfter('-', "").let { if (it.isEmpty()) "" else "-" + it.lowercase(Locale.ROOT) }

    fun programId(key: String): String = key.substringBefore('-').uppercase(Locale.ROOT)

    fun isHack(key: String) = '-' in key

    fun hack(programId: String, name: String): String {
        val short = name.lowercase(Locale.ROOT).filter { it in 'a'..'z' || it in '0'..'9' }.take(24)
        require(short.isNotEmpty()) { "The name needs a letter or a digit." }
        return "${programId(programId)}-$short"
    }

    fun hacksDir(context: Context) = File(context.filesDir, "hacks")

    /** The engine's data folder: every game shares one, a hack has its own, with its own saves. */
    fun dataDir(context: Context, key: String): File =
        if (isHack(key)) File(hacksDir(context), normalize(key)) else File(context.filesDir, "data")

    fun modsDir(context: Context, key: String) = File(dataDir(context, key), "mods/${programId(key)}")

    fun contentDir(context: Context, key: String) = File(dataDir(context, key), "content/${programId(key)}")
}
