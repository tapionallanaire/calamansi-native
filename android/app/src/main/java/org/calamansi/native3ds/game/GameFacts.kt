package org.calamansi.native3ds.game

import android.content.Context
import android.text.format.DateUtils
import org.calamansi.native3ds.GameFiles
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.Sizes
import org.calamansi.native3ds.SmdhIconExtractor
import org.calamansi.native3ds.StateFiles
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.ContentBridge
import org.calamansi.native3ds.content.ContentSheet
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.ModManager
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.ui.Seams
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** What the page knows of a game at once. */
internal data class GameFacts(
    val tid: String,
    val name: String,
    /** The code on the game's label, such as CTR-P-EKJA. */
    val product: String,
    /** The game file the player has, "" for none that is there. */
    val dump: String,
    val built: Boolean,
    /** Why a game that was built has to be built again before it starts, "" when it doesn't. */
    val outdated: String,
    val buildSeconds: Int,
    val lastPlayed: Long,
    /** In milliseconds, null while nobody counts. */
    val playTime: Long?,
    /** Its file is encrypted and nothing here can open it. */
    val locked: Boolean = false,
) {
    companion object {
        private val titles: Map<String, JSONObject> by lazy {
            val all = runCatching { JSONArray(NativeBridge.nativeGetSupportedTitlesJson()) }.getOrDefault(JSONArray())
            (0 until all.length()).map(all::getJSONObject).associateBy { it.getString("title_id_hex").uppercase() }
        }

        fun buildDir(context: Context, tid: String) = File(context.filesDir, "builds/$tid")

        /** The game's name; its ID when the app knows no game by it. */
        fun name(context: Context, tid: String): String =
            if (GameKey.isHack(tid)) RomHacks.name(context, tid) else known(tid)?.ifEmpty { null } ?: Library.find(tid)?.name ?: tid

        /** The name of a game the app has a profile for. */
        fun known(tid: String): String? = titles[tid]?.optString("name")

        private fun manifest(context: Context, tid: String) = NativeBridge.nativeGetBuildManifestJson(buildDir(context, tid).path)
            .let { text -> runCatching { JSONObject(text) }.getOrNull() }

        fun built(context: Context, tid: String): Boolean = File(manifest(context, tid)?.optString("library_path").orEmpty()).isFile

        fun dump(context: Context, tid: String): String = dump(context, tid, manifest(context, tid))

        private fun dump(context: Context, tid: String, manifest: JSONObject?): String {
            val prefs = appPrefs(context)
            // a ROM hack is made from its original's file
            return sequenceOf(prefs.getString("dump_$tid", null), prefs.getString("dump_${GameKey.programId(tid)}", null), manifest?.optString("dump_path"))
                .firstOrNull { !it.isNullOrBlank() && File(it).isFile } ?: Library.find(tid)?.playPath.orEmpty()
        }

        fun of(context: Context, tid: String): GameFacts {
            val manifest = manifest(context, tid)
            return GameFacts(
                tid = tid,
                name = name(context, tid),
                product = titles[GameKey.programId(tid)]?.optString("product_code").orEmpty(),
                dump = dump(context, tid, manifest),
                built = File(manifest?.optString("library_path").orEmpty()).isFile,
                outdated = manifest?.optString("outdated").orEmpty(),
                buildSeconds = manifest?.optDouble("build_secs", 0.0)?.toInt() ?: 0,
                lastPlayed = appPrefs(context).getLong("last_played_$tid", 0L),
                playTime = Seams.inGame.playTime(context, tid),
                locked = Library.find(tid)?.locked == true,
            )
        }

        fun content(context: Context, facts: GameFacts) =
            ContentSheet.Game(facts.tid, facts.name, facts.product, facts.dump, buildDir(context, facts.tid))
    }
}

/** A saved moment, which only [way] can load. */
internal class Moment(val way: Way, val files: StateFiles, val slot: Int)

/** What takes reading many files, so the page shows it a moment later. */
internal data class GameHolds(
    val publisher: String?,
    /** The version of the game's update, null without one. */
    val update: String?,
    val dlc: Int,
    val mods: Int,
    val modsOn: Int,
    /** Its update or a mod changed the game's code after it was built. */
    val rebuild: Boolean,
    /** Why its update, DLC or mods can't be used as they are. */
    val problem: String?,
    val textures: String?,
    val sizes: List<Pair<String, Long>>,
    val moments: Int,
) {
    val bytes: Long get() = sizes.sumOf { it.second }

    companion object {
        /** Off the main thread. */
        fun of(context: Context, facts: GameFacts): GameHolds {
            val tid = facts.tid
            val status = runCatching { ContentBridge.status(context, tid, GameFacts.buildDir(context, tid)) }.getOrNull()
            val mods = runCatching { ModManager.list(GameKey.modsDir(context, tid)) }.getOrDefault(emptyList())
            val textures = runCatching { TexturePackManager.inspect(context, tid) }.getOrNull()
            return GameHolds(
                publisher = File(facts.dump).takeIf { it.isFile }?.let(SmdhIconExtractor::publisher),
                update = status?.update?.version,
                dlc = status?.dlc?.size ?: 0,
                mods = mods.size,
                modsOn = mods.count { it.enabled },
                rebuild = facts.built && status?.rebuild == true,
                problem = status?.error,
                textures = textures?.let { if (it.enabled) it.packName else "${it.packName}, off" },
                sizes = runCatching { sizes(context, tid) }.getOrDefault(emptyList()),
                moments = moments(context, tid).size,
            )
        }

        /** What the game takes here besides its own file and its saves. */
        private fun sizes(context: Context, tid: String): List<Pair<String, Long>> {
            // a pack on the memory card has a link in its place
            val pack = listOf(TexturePackManager.activeDir(context, tid), TexturePackManager.disabledDir(context, tid)).firstOrNull { it.exists() }
            val mods = GameFiles.size(GameKey.modsDir(context, tid)) - if (pack == null || GameFiles.isLink(pack)) 0 else GameFiles.size(pack)
            return listOf(
                "Build" to GameFiles.size(GameFacts.buildDir(context, tid)),
                "Textures" to (pack?.let { GameFiles.size(it.canonicalFile) } ?: 0),
                "Update, DLC and mods" to mods + GameFiles.size(GameKey.contentDir(context, tid)),
            ).filter { it.second > 0 }
        }

        /** Of both ways of playing. */
        fun moments(context: Context, tid: String): List<Moment> = Way.entries.flatMap { way ->
            val files = StateFiles.of(GameKey.dataDir(context, tid), tid, way)
            (listOf(StateFiles.QUICK) + StateFiles.NUMBERED).filter { files.slot(it).exists }.map { Moment(way, files, it) }
        }
    }
}

/** The page's numbers in words. */
internal object Words {
    fun duration(seconds: Long): String {
        val minutes = seconds / 60
        return when {
            seconds < 60 -> "$seconds s"
            minutes < 60 -> "$minutes min"
            minutes % 60 == 0L -> "${minutes / 60} h"
            else -> "${minutes / 60} h ${minutes % 60} min"
        }
    }

    fun played(facts: GameFacts, now: Long = System.currentTimeMillis()): String {
        val last = if (facts.lastPlayed > 0) DateUtils.getRelativeTimeSpanString(facts.lastPlayed, now, DateUtils.MINUTE_IN_MILLIS).toString() else null
        val time = facts.playTime?.takeIf { it >= 60_000 }?.let { "Played ${duration(it / 1000)}" }
        return listOfNotNull(time, last?.let { if (time == null) "Last played $it" else "last $it" }).joinToString(", ").ifEmpty { "Not played yet" }
    }

    fun sizes(of: List<Pair<String, Long>>): String = of.joinToString(", ") { (what, bytes) -> "$what ${Sizes.text(bytes)}" }
}
