package org.calamansi.native3ds.game

import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way

/** The areas of a game's page: what is in each, which of them a game has, and what the page's one big button does. */
internal object GameAreas {
    class Area(val name: String, val icon: String, /** What its tile says while nothing in it is set. */ val about: String)

    val ALL: List<Area> = listOf(
        Area(SettingsTable.AREA_GRAPHICS, "picture", "Resolution, speed and enhancements"),
        Area(SettingsTable.AREA_SCREENS, "display", "Where the two screens go"),
        Area(SettingsTable.AREA_MODS, "mods", "Updates, DLC, mods and textures"),
        Area(SettingsTable.AREA_SAVES, "saves", "Copies of your save"),
        Area(SettingsTable.AREA_OPTIONS, "language", "Language, region and console"),
        Area(SettingsTable.AREA_CONTROLS, "controller", "Buttons, sticks and motion"),
        Area(SettingsTable.AREA_LOCAL, "users", "Play with others nearby"),
        Area(SettingsTable.AREA_BUILD, "build", "The game made for this device"),
        Area(SettingsTable.AREA_EMULATION, "cpu", "How the game is played"),
        Area(SettingsTable.AREA_FILES, "folder", "The game's file and its space"),
        Area(SettingsTable.AREA_HELP, "question", "Reset, and a report to send"),
    )

    fun area(name: String): Area = ALL.first { it.name == name }

    /** Rows for all games that a game's page has too. */
    private val EXTRA = mapOf(
        SettingsTable.AREA_SAVES to listOf("save_sync", "save_folder"),
        SettingsTable.AREA_FILES to listOf("storage"),
        SettingsTable.AREA_HELP to listOf("save_log"),
    )

    /** Areas with something of their own beside the table's rows: they are there for every game, the build for one that can have it. */
    private val ALWAYS = setOf(SettingsTable.AREA_BUILD, SettingsTable.AREA_HELP)

    /** The rows of an area, by their group. */
    fun groups(area: String, tid: String): Map<String, List<Row>> {
        val groups = LinkedHashMap(SettingsTable.area(area))
        for (row in EXTRA[area].orEmpty().map { SettingsTable[it] }) {
            // a ROM hack's saves are not part of Save Sync
            if (row.id != "save_sync" || !GameKey.isHack(tid)) groups[row.group] = groups[row.group].orEmpty() + row
        }
        return groups
    }

    /** The areas a game has: those with a row that [has] says is of use. */
    fun shown(tid: String, builds: Boolean = true, has: (Row) -> Boolean): List<Area> = ALL.filter { area ->
        if (area.name == SettingsTable.AREA_BUILD && !builds) false else area.name in ALWAYS || groups(area.name, tid).values.any { it.any(has) }
    }

    /** The area L1 and R1 lead to; it stays at the ends. */
    fun step(shown: List<Area>, now: String, by: Int): String {
        val at = shown.indexOfFirst { it.name == now }
        return if (at < 0) now else shown[(at + by).coerceIn(shown.indices)].name
    }

    /** What the big button does. */
    enum class Main(val label: String) {
        PLAY("Play"),
        PICK("Choose file"),
        BUILD("Build"),
        REBUILD("Build again"),
        WATCH("See the build"),
    }

    fun main(way: Way, building: Boolean, built: Boolean, outdated: Boolean, hasDump: Boolean, locked: Boolean = false): Main = when {
        building -> Main.WATCH
        locked -> Main.PICK
        way == Way.EMULATION -> if (hasDump) Main.PLAY else Main.PICK
        built && !outdated -> Main.PLAY
        !hasDump -> Main.PICK
        built || outdated -> Main.REBUILD
        else -> Main.BUILD
    }

    /** How the game will run, in one line under its name. [why] is the reason of the part that chose the way. */
    fun line(main: Main, way: Way, why: String, locked: Boolean = false): String = when {
        main == Main.WATCH -> "Being built for this device."
        way == Way.EMULATION || locked -> why
        main == Main.PLAY -> "Runs natively."
        main == Main.PICK -> "Its game file was not found."
        main == Main.REBUILD -> "The build is out of date."
        else -> "Not built yet."
    }
}
