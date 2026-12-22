package org.calamansi.native3ds.game

import org.calamansi.native3ds.SmdhIconExtractor
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class GameAreasTest {
    private val tid = "0004000000179800"

    @Test
    fun everyAreaOfTheTableHasATile() = assertEquals(SettingsTable.AREAS, GameAreas.ALL.map { it.name })

    @Test
    fun aGameShowsOnlyAreasWithSomethingInThem() {
        assertEquals(listOf(SettingsTable.AREA_BUILD, SettingsTable.AREA_HELP), GameAreas.shown(tid) { false }.map { it.name })
        val one = GameAreas.shown(tid) { it.id == "save_sync" }.map { it.name }
        assertEquals(listOf(SettingsTable.AREA_SAVES, SettingsTable.AREA_BUILD, SettingsTable.AREA_HELP), one)
    }

    @Test
    fun aRomHackHasNoSaveSync() {
        fun rows(of: String) = GameAreas.groups(SettingsTable.AREA_SAVES, of).values.flatten().map { it.id }
        assertTrue("save_sync" in rows(tid))
        assertFalse("save_sync" in rows("$tid-penumbramoon"))
        assertTrue("export_saves" in rows("$tid-penumbramoon"))
    }

    @Test
    fun theShouldersStepThroughTheShownAreasAndStopAtTheEnds() {
        val shown = GameAreas.ALL.filter { it.name != SettingsTable.AREA_SCREENS }
        assertEquals(SettingsTable.AREA_MODS, GameAreas.step(shown, SettingsTable.AREA_GRAPHICS, 1))
        assertEquals(SettingsTable.AREA_GRAPHICS, GameAreas.step(shown, SettingsTable.AREA_GRAPHICS, -1))
        assertEquals(SettingsTable.AREA_HELP, GameAreas.step(shown, SettingsTable.AREA_HELP, 1))
        // one that is gone by now stays where it is
        assertEquals(SettingsTable.AREA_SCREENS, GameAreas.step(shown, SettingsTable.AREA_SCREENS, 1))
    }

    @Test
    fun theBigButtonDoesWhatTheGameNeedsNext() {
        fun main(way: Way = Way.NATIVE, building: Boolean = false, built: Boolean = false, outdated: Boolean = false, dump: Boolean = true) =
            GameAreas.main(way, building, built, outdated, dump)
        assertEquals(GameAreas.Main.BUILD, main())
        assertEquals(GameAreas.Main.PICK, main(dump = false))
        assertEquals(GameAreas.Main.WATCH, main(building = true, built = true))
        // a built game needs its own file no more
        assertEquals(GameAreas.Main.PLAY, main(built = true, dump = false))
        assertEquals(GameAreas.Main.REBUILD, main(outdated = true))
        assertEquals(GameAreas.Main.PICK, main(outdated = true, dump = false))
        assertEquals(GameAreas.Main.PLAY, main(Way.EMULATION))
        assertEquals(GameAreas.Main.PICK, main(Way.EMULATION, dump = false))
    }

    @Test
    fun theLineSaysHowTheGameRuns() {
        assertEquals("Not built yet.", GameAreas.line(GameAreas.Main.BUILD, Way.NATIVE, "Runs natively."))
        assertEquals("You chose emulation for this game.", GameAreas.line(GameAreas.Main.PLAY, Way.EMULATION, "You chose emulation for this game."))
    }

    @Test
    fun aPickedFileOnTheStorageHasAPath() {
        assertEquals("/storage/emulated/0/Roms/Game: One.3ds", Picks.path("primary:Roms/Game: One.3ds"))
        assertEquals("/storage/EB7E-7C48/Game.cia", Picks.path("EB7E-7C48:Game.cia"))
        assertEquals("/storage/emulated/0/Download/a.zip", Picks.path("raw:/storage/emulated/0/Download/a.zip"))
        assertNull(Picks.path("msf"))
    }

    @Test
    fun thePublisherIsTheEnglishOne() {
        val smdh = ByteArray(0x36C0)
        fun put(language: Int, name: String) = name.toByteArray(Charsets.UTF_16LE).copyInto(smdh, 0x8 + 0x200 * language + 0x180)
        put(0, "任天堂")
        put(1, "Nintendo")
        assertEquals("Nintendo", SmdhIconExtractor.publisher(smdh))
        assertNull(SmdhIconExtractor.publisher(ByteArray(0x36C0)))
    }

    @Test
    fun timesReadAsAPlayerSaysThem() {
        assertEquals("45 s", Words.duration(45))
        assertEquals("12 min", Words.duration(12 * 60 + 5))
        assertEquals("3 h", Words.duration(3 * 3600))
        assertEquals("3 h 20 min", Words.duration(3 * 3600 + 20 * 60))
    }
}
