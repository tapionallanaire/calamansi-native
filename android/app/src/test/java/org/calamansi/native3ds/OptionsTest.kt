package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class OptionsTest {
    private fun enhancement(name: String, on: Boolean, rate: Boolean = false) = Enhancement(name, "", on, rate)

    @Test
    fun onlyOneFrameRateIsOn() {
        val rows = listOf(enhancement("16:9", true), enhancement("No glow", false), enhancement("60 FPS", true, true), enhancement("Combat 60 fps", false, true))
        assertEquals("16:9\nCombat 60 fps", Enhancement.choose(rows, "Combat 60 fps", true))
        assertEquals("16:9\nNo glow\n60 FPS", Enhancement.choose(rows, "No glow", true))
        assertEquals("60 FPS", Enhancement.choose(rows, "16:9", false))
        assertEquals("16:9", Enhancement.chooseOwnRate(rows))
    }

    @Test
    fun aSummarySaysWhatItDoes() {
        fun summary(note: String) = Enhancement("", note, on = false, rate = false).summary
        assertEquals("Widens the scene", summary("Version 1.1.7 update only. Widens the scene. The clock moves."))
        assertEquals("Leaves out the glow", summary("Leaves out the glow. On battles only. More."))
    }

    @Test
    fun countriesHaveTheConsolesNumbers() {
        assertEquals("US", PlayerOptions.AMERICAS.toMap()[49]) // cfg.rs COUNTRY_UNITED_STATES
        assertEquals("GB", PlayerOptions.EUROPE_AND_AUSTRALIA.toMap()[110]) // COUNTRY_UNITED_KINGDOM
        assertEquals(52, PlayerOptions.AMERICAS.last().first)
        assertEquals(127, PlayerOptions.EUROPE_AND_AUSTRALIA.last().first)
    }

    @Test
    fun onlySettingsAreShared() {
        val tid = "00040000000A0500"
        val settings = mapOf(
            "scale_$tid" to 4, "swap_$tid" to true, "enhancements_$tid" to "16:9\nNo glow", "new3ds_$tid" to false,
            "language_$tid" to 3, "region_$tid" to 2, "controls_map" to "97:0,96:1", "controls_layout" to "Custom",
            "console_name" to "Marth", "console_birth_month" to 2, "console_birth_day" to 29, "console_country" to 49,
            "hud_mode" to 3, "speed_limit_$tid" to 0, "fg_$tid" to 4, "fg_flow_$tid" to 50, "controls_map_$tid" to "106:39", "touch_opacity" to 60,
            "screens_$tid-star" to "{\"layout\":\"side\"}", "scale_$tid-star" to 2,
        )
        val device = mapOf("custom_driver_path" to "/data/driver.zip", "dump_$tid" to "/sdcard/game.3ds", "last_played_$tid" to 5L, "console_mii" to "a.ffsd", "api_key" to "secret", "wireless_console_id" to 7L)
        assertEquals(settings, SettingsTransfer.shared(settings + device))
        SettingsTransfer.validate(settings)
        SettingsTransfer.validate(mapOf("enhancements_$tid" to ""))
    }

    @Test
    fun aResetKeepsTheControlsAndOtherGames() {
        val tid = "00040000000A0500"
        val kept = setOf("controls_map_$tid", "controls_own_$tid", "scale_$tid-star", "dump_$tid", "last_played_$tid", "hud_mode")
        val reset = setOf("scale_$tid", "speed_limit_$tid", "fg_$tid", "enhancements_$tid", "native60_$tid", "screens_$tid", "warm_hold_$tid")
        assertEquals(reset, SettingsTransfer.resettable(kept + reset, tid).toSet())
    }

    @Test
    fun oneBadEntryRefusesTheFile() {
        val tid = "00040000000A0500"
        val bad = listOf(
            mapOf("scale_$tid" to 7), mapOf("scale_$tid" to "4"), mapOf("scale_../x" to 2), mapOf("aa_$tid" to 1.5),
            mapOf("custom_driver_path" to "/x"), mapOf("api_key" to "x"), mapOf("controls_map" to "96:16"), mapOf("controls_map" to ""),
            mapOf("console_name" to "far too long a name"), mapOf("console_country" to 60), mapOf("console_language" to 12),
            mapOf("console_birth_month" to 2, "console_birth_day" to 30), mapOf("console_birth_day" to 3), mapOf("enhancements_$tid" to "a\n\nb"),
            mapOf("fg_$tid" to 3), mapOf("screens_$tid" to 1), mapOf("scale_$tid-../x" to 2), mapOf("controls_map_$tid" to "96:${AppAction.entries.maxOf { it.target } + 1}"),
        )
        for (settings in bad) {
            assertThrows(settings.toString(), IllegalArgumentException::class.java) { SettingsTransfer.validate(mapOf("aa_$tid" to 1) + settings) }
        }
    }
}
