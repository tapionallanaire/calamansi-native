package org.calamansi.native3ds.home

import java.io.File
import java.text.Normalizer
import java.util.Locale

/** A game of the player's: found in a game folder, picked by hand or built. */
data class Game(
    /** The title ID, or a ROM hack's own key ([org.calamansi.native3ds.content.GameKey]). */
    val tid: String,
    val name: String,
    val productCode: String = "",
    /** The original's name for a ROM hack, "" for any other game. */
    val hackOf: String = "",
    /** Whether the app has a profile for it: only then it can be built for native play. */
    val profile: Boolean = true,
    /** The file it is built from, "" for none. */
    val dumpPath: String = "",
    /** Every copy found in the game folders. */
    val dumps: List<String> = emptyList(),
    /** The file emulation starts, "" for none. */
    val playPath: String = "",
    /** [playPath] is a .cia, which has to be installed first. */
    val packed: Boolean = false,
    /** There are only encrypted copies, which emulation can't play. */
    val encrypted: Boolean = false,
    /** Its update or its mods are not those the build was made with, or [codeMod] is. */
    val changed: Boolean = false,
    /** The mod that changes the game's code since the build was made, "" for none. */
    val codeMod: String = "",
    val isBuilt: Boolean = false,
    /** Why a game that was built has to be built again before it starts, "" when it doesn't. */
    val outdated: String = "",
    val libBytes: Long = 0,
    val generatedFiles: Int = 0,
    val vertexShaders: Int = 0,
    val buildSecs: Double = 0.0,
    val lastPlayedMs: Long = 0,
    val dumpBytes: Long = 0,
) {
    val hasDump: Boolean get() = dumpPath.isNotBlank() && File(dumpPath).isFile

    /** There is no way to play it as it is. An encrypted .cia can still be built with the player's keys. */
    val locked: Boolean get() = encrypted && !isBuilt && !(profile && dumpPath.endsWith(".cia", ignoreCase = true))

    /** What it takes on this device: its file and its build. */
    val bytes: Long get() = dumpBytes + libBytes
}

/** The tabs over the list. One shows when it holds a game. */
enum class Tab { ALL, BUILDING, READY, NOT_BUILT, EMULATION }

/**
 * Which games show, and in which order. [building] holds the games being built or waiting for it, [now] the one being
 * built, [emulated] those that start in emulation.
 */
class Shelf(private val games: List<Game>, private val building: Set<String>, private val now: String?, private val emulated: Set<String> = emptySet()) {
    fun tabOf(game: Game): Tab = when {
        game.tid in building -> Tab.BUILDING
        game.tid in emulated -> Tab.EMULATION
        game.isBuilt -> Tab.READY
        game.profile -> Tab.NOT_BUILT
        else -> Tab.EMULATION
    }

    /** The tabs with their number of games; empty when all games are in one state, where a tab would change nothing. */
    val tabs: List<Pair<Tab, Int>> = games.groupingBy(::tabOf).eachCount().let { counts ->
        if (counts.size < 2) emptyList() else listOf(Tab.ALL to games.size) + Tab.entries.mapNotNull { t -> counts[t]?.let { t to it } }
    }

    /** [wanted], or All once the tab holds no game any more. */
    fun tab(wanted: Tab): Tab = if (tabs.any { it.first == wanted }) wanted else Tab.ALL

    /** The tab before or after [from], round the ends. */
    fun step(from: Tab, by: Int): Tab =
        if (tabs.isEmpty()) Tab.ALL else tabs[(tabs.indexOfFirst { it.first == tab(from) } + by).mod(tabs.size)].first

    fun shown(tab: Tab, sort: String, find: String): List<Game> =
        games.filter { (tab(tab) == Tab.ALL || tabOf(it) == tab(tab)) && matches(it, find) }.sortedWith(order(sort))

    private fun order(sort: String): Comparator<Game> = when (sort) {
        "name" -> compareBy { plain(it.name) }
        "size" -> compareByDescending<Game> { it.bytes }.thenBy { plain(it.name) }
        // the game being built, those that can be played, those to build, those that can't be; the last played first
        else -> compareBy<Game>(
            { if (it.tid == now) 0 else if (it.isBuilt || it.tid in emulated) 1 else if (it.profile) 2 else 3 },
            { -it.lastPlayedMs },
            { plain(it.name) },
        )
    }

    companion object {
        private val marks = Regex("\\p{Mn}+")

        /** Without case and accents: "pokemon" finds "Pokémon". */
        fun plain(s: String): String = marks.replace(Normalizer.normalize(s, Normalizer.Form.NFD), "").lowercase(Locale.ROOT)

        fun matches(game: Game, find: String): Boolean {
            val words = plain(find).split(' ').filter { it.isNotEmpty() }
            val text = plain("${game.name} ${game.tid} ${game.productCode}")
            return words.all { it in text }
        }
    }
}
