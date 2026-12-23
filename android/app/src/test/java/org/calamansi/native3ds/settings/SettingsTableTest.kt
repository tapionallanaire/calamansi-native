package org.calamansi.native3ds.settings

import org.calamansi.native3ds.ui.Seams
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsTableTest {
    /** The keys a row keeps its own value under: no two rows may share one. */
    private fun kept(row: Row): List<String> = when (val place = row.place) {
        is Place.Pref -> listOfNotNull(place.app.takeIf { row.scope != Scope.GAME }, "${place.key}_<tid>".takeIf { row.scope != Scope.APP })
        is Place.Screens -> listOf("screens.${place.field}")
        is Place.Controls -> listOf(place.key)
        is Place.Sticks -> if (place.field != null) listOf("controls_sticks.${place.field}") else row.options.map { "controls_sticks.${it.value}" }
        is Place.MonthDay -> listOf(place.month, place.day)
        is Place.Merged -> listOf(place.old) // it shares the other key, that is what it is for
        is Place.Ui -> if (place.key != null) listOf("ui.${place.key}") else row.options.map { "ui.${it.value}" }
        Place.Nowhere -> emptyList()
    }

    /** Everything a row stands for, by the names the design has. */
    private fun names(row: Row): Set<String> = (kept(row).flatMap { listOf(it, it.substringAfter('.')) } + row.covers + row.emulation.orEmpty() + when (val place = row.place) {
        is Place.Merged -> listOf(place.key)
        is Place.Screens -> listOf("screens")
        is Place.Sticks -> listOf("controls_sticks")
        else -> emptyList()
    }).map { it.removeSuffix("_<tid>").removePrefix("emu_") }.toSet()

    @Test
    fun everyRowOfTheDesignIsThere() {
        val design = javaClass.getResource("/spec_keys.tsv")!!.readText().lines().filter { it.isNotBlank() && !it.startsWith("#") }.map { it.split('\t') }
        assertEquals(196, design.size)
        val missing = design.mapNotNull { (group, name, keys) ->
            // one name may be in two groups; the headset's place is two rows, one for each way it moves
            val rows = SettingsTable.rows.filter { it.name == name || name == "Headset picture place" && it.id == "cardboard_y_shift" }
            val section = group.substringBefore(" > ").removeSuffix(" only")
            val has = rows.flatMap(::names).toSet()
            when {
                rows.none { it.section == section || it.section == SettingsTable.IN_GAME && section == "In-game menu" } -> "$group > $name: no row"
                else -> keys.split(',').filter { it.isNotEmpty() && it.removeSuffix("_<tid>") !in has }.takeIf { it.isNotEmpty() }?.let { "$name: $it" }
            }
        }
        // the rows below keep nothing in the old key any more, or are the files the player picks from
        assertEquals(emptyList<String>(), missing - setOf("Game folder: [dump_<tid>]", "Upscaler: [aa_<tid>]"))
        assertEquals("a row the design does not have", emptySet<String>(), SettingsTable.rows.map { it.name }.toSet() - design.map { it[1] }.toSet() - "Headset picture height")
    }

    @Test
    fun everyRowIsWhole() {
        assertEquals(SettingsTable.rows.size, SettingsTable.rows.map { it.id }.toSet().size)
        for (row in SettingsTable.rows) {
            assertTrue(row.id, row.name.isNotBlank() && row.help.isNotBlank() && row.icon.isNotBlank())
            assertTrue("${row.id}: help is a sentence", row.help.endsWith("."))
            assertTrue("${row.id}: nobody can use it", row.native != Use.No || row.emulation != null)
            assertTrue("${row.id}: ${row.default} is not one of its values", row.takes(row.default))
            assertTrue(row.id, row.dockedDefault == null || row.docked && row.takes(row.dockedDefault))
            assertTrue("${row.id}: a value with no place", row.place != Place.Nowhere || row.control is Control.Opens)
            assertTrue("${row.id}: ${row.area}", row.area == null || row.area in SettingsTable.AREAS)
            assertTrue("${row.id}: ${row.tab}", row.tab == null || row.tab in SettingsTable.TABS)
            assertTrue("${row.id}: for a game and on no page of one", row.scope != Scope.GAME || row.area != null || row.tab != null || row.section == SettingsTable.IN_GAME)
            assertEquals("${row.id}: comes back other than it was kept", row.default, row.read(row.write(row.default)))
            for (id in row.onlyWith.keys) assertNotNull("${row.id} belongs to $id", SettingsTable.find(id))
            for ((id, values) in row.onlyWith) assertTrue("${row.id} waits for a value $id never has", values.all(SettingsTable[id]::takes))
            for (option in row.options.filter { row.control is Control.Choice }) assertTrue("${row.id}: ${option.name}", row.same(option))
        }
    }

    private fun Row.same(option: Option) = Row.same(option.value, read(write(option.value)))

    @Test
    fun noKeyIsKeptByTwoRows() {
        val twice = SettingsTable.rows.flatMap { row -> kept(row).map { it to row.id } }.groupBy({ it.first }, { it.second }).filterValues { it.size > 1 }
        assertEquals(emptyMap<String, List<String>>(), twice)
    }

    /** A page or button with nothing behind it would be dead: these are hidden, and each of them has to be known here. */
    @Test
    fun everyRowDoesSomethingOrIsHidden() {
        fun waits(row: Row) = row.native is Use.Needs && !Seams.ready(row.id)
        assertEquals("only the rows of the backend may show with it", emptySet<String>(), Seams.emulation.features())
        assertEquals(setOf("hide_images", "route", "game_route"), SettingsTable.rows.filter(::waits).map { it.id }.toSet())
        val dead = SettingsTable.rows.filter { it.control is Control.Opens && it.native != Use.No && Seams.action(it.id) == null }.map { it.id }
        assertEquals(emptyList<String>(), dead)
    }

    /** Settings has a row under one of its sections, a game's page under one of its areas; what is in neither belongs to the running game. */
    @Test
    fun everyRowIsShownOnceOnEachPage() {
        val settings = SettingsTable.SECTIONS.flatMap { SettingsTable.section(it).values.flatten() }.map { it.id }
        val page = SettingsTable.AREAS.flatMap { SettingsTable.area(it).values.flatten() }.map { it.id }
        assertEquals(settings.toSet().size, settings.size)
        assertEquals(page.toSet().size, page.size)
        val rest = SettingsTable.rows.map { it.id } - settings.toSet() - page.toSet()
        val inGame = SettingsTable.rows.filter { it.section == SettingsTable.IN_GAME }.map { it.id }.toSet()
        assertEquals(setOf("centre_motion"), rest.toSet() - inGame)
        // the running game's menus look their rows up by name
        val menus = java.io.File("$SOURCES/ingame").listFiles()!!.joinToString("\n") { it.readText() }
        assertEquals(emptyList<String>(), rest.filter { "\"$it\"" !in menus && SettingsTable[it].native != Use.No })
    }

    /** A value that no code outside the settings asks for would change nothing. */
    @Test
    fun everyValueOfNativePlayIsRead() {
        val own = setOf("SettingsTable.kt", "OldKeys.kt", "SettingsTransfer.kt", "DebugReceiver.kt", "EmulationSettings.kt", "SettingsPage.kt", "GamePage.kt", "GameAreas.kt")
        val code = java.io.File(SOURCES).walk().filter { it.isFile && it.name !in own }.flatMap { it.readLines() }
            .filterNot { line -> line.trim().let { it.startsWith("*") || it.startsWith("//") } }.joinToString("\n")
        fun read(key: String) = "\"$key\"" in code || "\"${key}_" in code
        val unread = SettingsTable.rows.filter { it.native != Use.No && it.control !is Control.Opens }.flatMap { row ->
            val keys = when (val place = row.place) {
                is Place.Pref -> listOf(place.key)
                is Place.Screens -> listOf(place.field)
                is Place.Controls -> listOf(place.key)
                is Place.Sticks -> place.field?.let(::listOf) ?: row.options.map { "${it.value}" }
                is Place.MonthDay -> listOf(place.month, place.day)
                is Place.Merged -> listOf(place.key)
                is Place.Ui -> place.key?.let(::listOf) ?: row.options.map { "${it.value}" }
                Place.Nowhere -> emptyList()
            }
            keys.filter { !read(it) && !read(row.id) }.map { "${row.id}: $it" }
        }
        assertEquals(listOf("hide_images: hide_images"), unread)
    }

    /** The pictures of the rows are drawn for this app: a name that is none would leave an empty tile. */
    @Test
    fun everyRowHasItsPicture() {
        val drawables = java.io.File("src/main/res/drawable").list()!!.toSet() + java.io.File("src/main/res").listFiles()!!.filter { it.name.startsWith("drawable-") }.flatMap { it.list()!!.toList() }
        assertEquals(emptyList<String>(), SettingsTable.rows.map { "pi_${it.icon}.xml" }.filter { it !in drawables })
    }

    private companion object {
        const val SOURCES = "src/main/java/org/calamansi/native3ds"
    }
}
