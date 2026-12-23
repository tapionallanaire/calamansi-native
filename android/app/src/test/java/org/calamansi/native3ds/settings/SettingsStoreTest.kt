package org.calamansi.native3ds.settings

import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.InputSettings
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.ScreenSettings
import org.calamansi.native3ds.ui.Seams
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsStoreTest {
    private val game = "00040000000A0500"
    private val other = "$game-star"
    private val kept = HashMap<String, Any?>()
    private val prefs = memoryPrefs(kept)
    private val ui = HashMap<String, Any?>()
    private var tested = emptyMap<String, String>()
    private val store = SettingsStore(prefs, memoryPrefs(ui)) { tested }

    /** Two values of a row other than [not]. */
    private fun others(row: Row, not: Any): List<Any> = when (val control = row.control) {
        Control.Toggle -> listOf(not != true)
        is Control.Choice -> row.options.filter { it.picked && !Row.same(it.value, not) }.map { it.value }
        is Control.Several -> listOf(setOf(control.options.first().value), emptySet<Any>()).filter { it != not }
        is Control.Slider -> listOf(control.range.first, control.range.last).filter { it != not }
        is Control.Number -> listOf(control.range.last)
        is Control.Text -> listOf("Marth", "Chrom")
        Control.Birthday -> listOf(229)
        Control.Moment -> listOf(1L)
        is Control.Opens -> emptyList()
    }

    @Test
    fun aValueOfEachLevelComesBackInTheRightOrder() {
        for (row in SettingsTable.rows.filter { it.control !is Control.Opens }) {
            kept.clear()
            ui.clear()
            fun now(docked: Boolean = false) = store.value(row, game, docked)
            assertEquals(row.id, row.default, now())
            if (row.scope != Scope.GAME) {
                val value = others(row, row.default).first()
                store.set(row, null, false, value)
                assertTrue("${row.id} for all games", Row.same(value, now()))
                assertTrue(row.id, Row.same(value, store.value(row)))
                // the look of the app keeps an off for each choice, so none is a value too
                if (row.place !is Place.Ui) assertEquals(row.id, Origin.APP_WIDE, store.origin(row, game, false))
            }
            if (row.scope != Scope.APP) {
                val before = now()
                val value = others(row, before).first()
                store.set(row, game, false, value)
                assertTrue("${row.id} for the game", Row.same(value, now()))
                assertEquals(row.id, Origin.OWN, store.origin(row, game, false))
                assertTrue("${row.id} is another game's too", row.id == "controls_own" || Row.same(before, store.value(row, other)))
                assertTrue("${row.id} above it", Row.same(before, store.inherited(row, game, false)) || row.place is Place.Sticks || row.place is Place.Controls)
                store.set(row, game, false, null)
                assertTrue("${row.id} taken back", Row.same(before, now()))
            }
        }
    }

    @Test
    fun dockedComesFirstAndFallsBackToHandheld() {
        for (row in SettingsTable.rows.filter { it.docked && it.control !is Control.Opens }) {
            kept.clear()
            val (all, own) = others(row, row.default).let { it.first() to it.last() }
            store.set(row, null, false, all)
            store.set(row, game, false, own)
            assertTrue(row.id, Row.same(row.dockedDefault ?: own, store.value(row, game, true)))
            store.set(row, null, true, all)
            assertTrue("${row.id} docked, for all games", Row.same(all, store.value(row, game, true)))
            assertTrue("${row.id} handheld stays", Row.same(own, store.value(row, game, false)))
            store.set(row, game, true, row.default)
            assertTrue("${row.id} docked, for the game", Row.same(row.default, store.value(row, game, true)))
            store.set(row, game, true, null)
            store.set(row, null, true, null)
            assertTrue(row.id, Row.same(row.dockedDefault ?: own, store.value(row, game, true)))
        }
        assertTrue(kept.keys.none { it.startsWith(SettingsStore.DOCKED) })
    }

    @Test
    fun aTestedDefaultIsBetweenThePlayerAndTheTable() {
        tested = mapOf("CALAMANSI_RES_SCALE" to "3", "CALAMANSI_SWAP_SCREENS" to "1", "CALAMANSI_NEW_3DS" to "0", "CALAMANSI_FRAME_CAP" to "nonsense")
        assertEquals(3, store.value("scale", game))
        assertEquals(Origin.TESTED, store.origin(SettingsTable["scale"], game, false))
        assertEquals(2, store.value("scale"))
        assertEquals(60, store.value("frame_cap", game))
        assertTrue(store.on("swap", game))
        assertFalse(store.on("new3ds", game))
        store.set(SettingsTable["scale"], null, false, 4)
        assertEquals(4, store.value("scale", game))
    }

    @Test
    fun theProfilesAreRead() {
        val titles = """[{"title_id_hex":"$game","default_res_scale":3,"default_anti_aliasing":1,"default_swap_screen":true,"default_texture_packs":false,
            "new_3ds":null,"env_overrides":[["CALAMANSI_FRAME_CAP","30"]],"overrides":["native60.c"]}]"""
        assertEquals(
            mapOf(
                "CALAMANSI_RES_SCALE" to "3", "CALAMANSI_AA" to "1", "CALAMANSI_SWAP_SCREENS" to "1", "CALAMANSI_TEXTURE_PACKS" to "0",
                "CALAMANSI_FRAME_CAP" to "30", "override:native60.c" to "1",
            ),
            TestedDefaults.read(titles)[game],
        )
    }

    @Test
    fun smoothingAndTheUpscalerAreApart() {
        val aa = SettingsTable["aa"]
        val upscaler = SettingsTable["upscaler"]
        for (mode in (0..4) + listOf(6, 7, 11, 12, 16, 21, 22, 27)) {
            store.setPictureMode(game, false, mode)
            assertEquals(mode, store.pictureMode(game))
        }
        store.set(aa, game, false, 2)
        store.set(upscaler, game, false, 1)
        assertEquals("both are kept", listOf(2, 1, 12), listOf(store.value(aa, game), store.value(upscaler, game), store.pictureMode(game)))
        kept.clear()
        store.set(upscaler, null, false, 1)
        store.set(aa, game, false, 1)
        assertEquals("one from the game, one from all games", 11, store.pictureMode(game))
        assertEquals("the other games have no smoothing", 3, store.pictureMode(other))
        kept.clear()
        tested = mapOf("CALAMANSI_AA" to "1")
        store.set(upscaler, null, false, 2)
        assertEquals("the profile's smoothing stays with the player's upscaler", 21, store.pictureMode(game))
        store.set(aa, game, false, 0)
        assertEquals("until the player turns it off", 4, store.pictureMode(game))
    }

    @Test
    fun nativePlayGetsAResolutionItHas() {
        store.set(SettingsTable["scale"], game, false, 10)
        assertEquals(8, store.nativeScale(game))
        store.set(SettingsTable["scale"], game, false, 0)
        assertEquals(4, store.nativeScale(game))
        store.set(SettingsTable["scale"], game, false, 1)
        assertEquals(1, store.nativeScale(game))
    }

    @Test
    fun screensKeepOnlyWhatChanged() {
        store.set(SettingsTable["popup_size"], null, false, 100)
        store.set(SettingsTable["layout"], game, false, "stacked")
        store.set(SettingsTable["slider_3d"], game, false, 75)
        assertEquals(listOf("stacked", 0.75, 100), listOf(ScreenSettings.LAYOUT, ScreenSettings.DEPTH, ScreenSettings.POPUP_SIZE).map { store.screens(game)[it] })
        assertEquals(setOf("layout", "slider_3d"), org.json.JSONObject(kept["screens_$game"] as String).keySet())
        store.set(SettingsTable["popup_size"], null, false, 50)
        assertEquals("still follows the one for all games", 50, store.value("popup_size", game))
        assertEquals("large_top", store.screens(game, docked = true)[ScreenSettings.LAYOUT])
    }

    @Test
    fun controlsOfAGameStartAsTheSharedOnes() {
        store.set(SettingsTable["right_cursor"], null, false, true)
        store.set(SettingsTable["dead_zone"], game, false, 0.3f)
        assertTrue(Controls.ownScope(prefs, game))
        assertTrue(store.on("right_cursor", game))
        assertEquals(0.3f, InputSettings.parse(kept["controls_sticks_$game"] as String).deadZone, 0.001f)
        store.set(SettingsTable["invert_motion"], game, false, setOf("invert_yaw"))
        assertEquals(setOf("invert_yaw"), store.value("invert_motion", game))
        assertEquals(emptySet<String>(), store.value("invert_motion"))
        store.set(SettingsTable["button_layout"], null, false, "Nintendo")
        assertEquals("Nintendo", store.value("button_layout"))
        assertEquals(Controls.thorDefaults(nintendo = true), Controls.parse(kept["controls_map"] as String))
        store.set(SettingsTable["controls_own"], game, false, false)
        assertFalse(Row.same(0.3f, store.value("dead_zone", game)))
    }

    @Test
    fun theNicknameIsTheConsolesName() {
        kept += mapOf("console_name" to "Marth", "wireless_nickname" to "Lucina")
        assertEquals(listOf("Marth", "Lucina"), listOf(store.value("name"), store.value("nickname")))
        store.set(SettingsTable["nickname"], null, false, "Robin")
        assertEquals(mapOf<String, Any?>("console_name" to "Robin"), kept)
    }

    @Test
    fun whatARowDoesNotTakeIsNotKept() {
        assertThrows(IllegalArgumentException::class.java) { store.set(SettingsTable["scale"], game, false, 7) }
        assertThrows(IllegalArgumentException::class.java) { store.set(SettingsTable["birthday"], null, false, 431) }
        assertThrows(IllegalArgumentException::class.java) { store.set(SettingsTable["warm_hold"], game, false, 1) }
        assertThrows(IllegalArgumentException::class.java) { store.set(SettingsTable["native60"], null, false, 1) }
        kept["scale_$game"] = "2"
        assertEquals("what is not a number is none", 2, store.value("scale", game))
        kept["screens_$game"] = "{broken"
        assertEquals("large_top", store.value("layout", game))
        assertEquals(PlayerOptions.DEFAULT_NAME, store.value("name"))
    }

    @Test
    fun aRowShowsOnlyWhereItDoesSomething() {
        fun shows(id: String, tid: String? = game, way: Way? = Way.NATIVE) = store.shows(SettingsTable[id], tid, false, way)
        assertFalse("no emulation row before the backend reads it", SettingsTable.rows.any { it.native == Use.No && store.shows(it, game, false, null) })
        assertFalse("no row before its part is there", SettingsTable.rows.any { it.native is Use.Needs && !Seams.ready(it.id) && store.shows(it, game, false, null) })
        assertTrue("a row whose part is there", store.shows(SettingsTable["home_view"], null, false, null))
        assertEquals("every row a part made ready", emptyList<String>(), Seams.inGame.ready.filterNot { store.usable(SettingsTable[it], game, Way.NATIVE) })
        assertTrue("a row whose part is there", shows("tv_play"))
        assertFalse(shows("fg_flow"))
        store.set(SettingsTable["fg"], game, false, 2)
        assertTrue(shows("fg_flow"))
        assertFalse(shows("native60"))
        tested = mapOf("override:native60.c" to "1")
        assertTrue(shows("native60"))
        assertFalse(shows("native60", tid = null, way = null))
        assertFalse("native play has no region for all games", shows("region", tid = null, way = null))
        assertTrue(shows("region"))
        assertFalse(shows("scale", way = Way.EMULATION))
    }
}
