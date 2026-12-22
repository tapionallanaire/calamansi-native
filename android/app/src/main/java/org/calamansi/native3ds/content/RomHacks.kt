package org.calamansi.native3ds.content

import android.content.Context
import org.json.JSONObject
import java.io.File
import java.util.Locale

/**
 * ROM hacks that keep their original's title ID and so need a game of their own here, made from the player's copy of
 * the original and the hack's files. One with a title ID of its own (Pokémon X Legacy) is a game like any other.
 */
object RomHacks {
    class Known(
        val baseId: String,
        val key: String,
        val name: String,
        /** Breaks as a New 3DS. */
        val old3ds: Boolean = false,
        /** The remaster version of the update it is made for, 0 for the game as released. */
        val needsUpdate: Int = 0,
    )

    private val known = listOf(
        Known("0004000000179800", "vow", "Fire Emblem Fates: V.O.W. Edition", old3ds = true),
        Known("000400000011C400", "rutileruby", "Pokémon Rutile Ruby"),
        Known("000400000011C400", "ruthlessruby", "Pokémon Ruthless Ruby"),
        Known("000400000011C500", "starsapphire", "Pokémon Star Sapphire"),
        Known("00040000001B5000", "supernovasun", "Pokémon Supernova Sun", needsUpdate = 2),
        Known("00040000001B5000", "photonicsun", "Pokémon Photonic Sun", needsUpdate = 2),
        Known("00040000001B5100", "penumbramoon", "Pokémon Penumbra Moon", needsUpdate = 2),
    )

    fun knownFor(programId: String) = known.filter { it.baseId == programId.uppercase(Locale.ROOT) }

    /** The keys of the hacks set up here. */
    fun installed(context: Context): List<String> =
        GameKey.hacksDir(context).list().orEmpty().filter { GameKey.isKey(it) && GameKey.isHack(it) && File(GameKey.contentDir(context, it), "content.json").isFile }.sorted()

    private fun <T> read(context: Context, key: String, default: T, get: (JSONObject) -> T): T = runCatching {
        get(JSONObject(File(GameKey.contentDir(context, key), "content.json").readText()).getJSONObject("hack"))
    }.getOrDefault(default)

    fun name(context: Context, key: String): String = read(context, key, key) { it.getString("name") }

    /** Whether [key] is a hack that runs as an Old 3DS unless the player says otherwise. */
    fun old3ds(context: Context, key: String): Boolean = GameKey.isHack(key) && read(context, key, false) { it.optBoolean("old3ds") }

    fun add(context: Context, hack: Known): String = "${hack.baseId}-${hack.key}".also {
        ContentBridge.setHack(context, it, hack.name, hack.old3ds, hack.needsUpdate)
    }

    /** A hack the app doesn't know: nothing is said about its update, so any or none is taken. */
    fun add(context: Context, programId: String, name: String): String = GameKey.hack(programId, name).also {
        require(it !in installed(context)) { "There is a ROM hack of that name already." }
        ContentBridge.setHack(context, it, name.trim(), false, -1)
    }

    /** Its files, its saves and its native code. The original stays as it is. */
    fun remove(context: Context, key: String) {
        require(GameKey.isHack(key))
        GameKey.dataDir(context, key).deleteRecursively()
        File(context.filesDir, "builds/${GameKey.normalize(key)}").deleteRecursively()
    }
}
