package org.calamansi.native3ds.settings

import org.calamansi.native3ds.AppAction
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.ScreenSettings
import org.calamansi.native3ds.SettingsTransfer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class OldKeysTest {
    private val a = "00040000000A0500"
    private val b = "00040000001B5000"
    private val c = "$a-star"

    private fun converted(vararg stored: Pair<String, Any?>): Map<String, Any?> = HashMap<String, Any?>(stored.toMap()).also { OldKeys.convert(memoryPrefs(it)) }
    private fun store(kept: Map<String, Any?>) = SettingsStore(memoryPrefs(HashMap(kept)), memoryPrefs()) { emptyMap() }

    @Test
    fun sharpAndPixelsBecomeAnUpscaler() {
        val now = converted("aa_$a" to 3, "aa_$b" to 4, "aa_$c" to 2)
        assertEquals(listOf(3, 4, 2), listOf(a, b, c).map { store(now).pictureMode(it) })
        assertEquals(listOf(1, 2, 0), listOf(a, b, c).map { store(now).value("upscaler", it) })
        assertEquals(listOf(0, 0, 2), listOf(a, b, c).map { store(now).value("aa", it) })
    }

    @Test
    fun oneScreenBecomesALayout() {
        val side = ScreenSettings.from(emptyMap()).with(ScreenSettings.LAYOUT, "side_by_side").toJson()
        val now = store(converted("one_screen_$a" to true, "one_screen_$b" to false, "one_screen_$c" to true, "screens_$c" to side, "popup_size" to 60, "popup_place" to 3))
        assertEquals(listOf("one_screen", "large_top", "side_by_side"), listOf(a, b, c).map { now.value("layout", it) })
        assertEquals(listOf(65, "top_left"), listOf("popup_size", "popup_place").map { now.value(it, a) })
        assertEquals(65, store(converted("popup_size" to 60, "screens" to "{}")).value("popup_size"))
    }

    @Test
    fun screensOfAGameKeepWhatThePlayerChose() {
        val chosen = ScreenSettings.from(emptyMap()).with(ScreenSettings.STRETCH, true).with(ScreenSettings.TOP_WIDTH, 426.67)
        val now = converted("screens_$a" to chosen.toJson(), "screens_$b" to ScreenSettings.from(emptyMap()).toJson(), "screens_$c" to "not json")
        assertEquals(chosen.toJson(), store(now).screens(a).toJson())
        assertTrue("nothing was chosen", "screens_$b" !in now)
        assertEquals("not json", now["screens_$c"])
    }

    @Test
    fun theFastForwardKeyIsAShortcut() {
        val button = 99 // KEYCODE_BUTTON_X
        for (stored in listOf(mapOf("fast_forward_key" to button), mapOf("fast_forward_key" to button, "controls_map" to "96:0", "controls_map_$a" to "97:0"))) {
            val now = converted(*stored.toList().toTypedArray())
            assertTrue("fast_forward_key" !in now)
            for ((key, map) in now.filterKeys { it.startsWith("controls_map") }) assertEquals(key, AppAction.FAST_FORWARD.target, Controls.parse(map as String)!![button])
            assertEquals(stored.keys.count { it.startsWith("controls_map") }.coerceAtLeast(1), now.keys.count { it.startsWith("controls_map") })
        }
        val bound = "96:0,107:${AppAction.FAST_FORWARD.target}"
        assertEquals("a shortcut that is there stays", bound, converted("fast_forward_key" to button, "controls_map" to bound)["controls_map"])
        assertEquals(setOf(OldKeys.VERSION_KEY), converted("fast_forward_key" to 0).keys)
    }

    @Test
    fun oneNameIsKeptWhenThereWasOne() {
        assertEquals("Robin", converted("wireless_nickname" to "Robin")["console_name"])
        assertTrue("wireless_nickname" !in converted("wireless_nickname" to "Marth", "console_name" to "Marth"))
        val two = converted("wireless_nickname" to "Robin", "console_name" to "Marth")
        assertEquals(listOf("Marth", "Robin"), listOf("name", "nickname").map { store(two).value(it) })
    }

    @Test
    fun theRestStaysAndItHappensOnce() {
        val stored = mapOf(
            "scale_$a" to 3, "swap_$a" to true, "hud_mode" to 0, "custom_driver_path" to "/x.zip", "last_played_$a" to 5L, "wireless_console_id" to -7L,
            "controls_own_$a" to true, "touch_opacity" to 60, "enhancements_$a" to "", "a key of nobody" to "x",
        )
        assertEquals(stored + (OldKeys.VERSION_KEY to OldKeys.VERSION), converted(*stored.toList().toTypedArray()))
        val later = mapOf("aa_$a" to 3, OldKeys.VERSION_KEY to OldKeys.VERSION)
        assertEquals(later, converted(*later.toList().toTypedArray()))
    }

    /** What the app before this one could hold goes in a file and comes back, with every setting as it was. */
    @Test
    fun aSettingsFileOfTheLastVersionIsRead() {
        val old = mapOf("aa_$a" to 4, "scale_$a" to 3, "screens_$a" to ScreenSettings.from(emptyMap()).with(ScreenSettings.LAYOUT, "stacked").toJson(), "speed_limit_$a" to 150)
        val file = org.json.JSONObject().put("format", "calamansi-native-settings").put("version", 1).put("settings", org.json.JSONObject(old)).toString()
        val here = HashMap<String, Any?>(mapOf("upscaler_$a" to 1, "aa_$b" to 1))
        SettingsTransfer.import(memoryPrefs(here), file)
        val now = store(here)
        assertEquals(listOf(4, 3, "stacked", 150), listOf(now.pictureMode(a), now.value("scale", a), now.value("layout", a), now.value("speed_limit", a)))
        assertEquals("another game is left alone", 1, now.pictureMode(b))
    }

    @Test
    fun everySharedSettingGoesThroughAFile() {
        val from = HashMap<String, Any?>()
        val store = SettingsStore(memoryPrefs(from), memoryPrefs()) { emptyMap() }
        store.setPictureMode(a, false, 3)
        for ((id, value) in mapOf("scale" to 4, "dock_mode" to 2, "textures" to false, "half_bottom" to true, "layout" to "stacked", "fg" to 2, "cutout" to true, "region" to 1, "screen_gap" to 16)) {
            val row = SettingsTable[id]
            if (row.scope != Scope.GAME) store.set(row, null, false, value)
            if (row.scope != Scope.APP) store.set(row, a, false, value)
            if (row.docked) store.set(row, a, true, value)
        }
        store.set(SettingsTable["cpu_clock_percentage"], a, false, 200)
        store.set(SettingsTable["network_token"], null, false, "secret")
        val shared = from - "emu_network_token"
        assertEquals("a token stays on its device", shared, SettingsTransfer.shared(from))
        val to = HashMap<String, Any?>()
        SettingsTransfer.import(memoryPrefs(to), SettingsTransfer.export(memoryPrefs(from)))
        assertEquals(shared, to)
        assertEquals(shared.keys.filter { it.endsWith(a) }.toSet(), SettingsTransfer.resettable(from.keys, a).toSet())
    }
}
