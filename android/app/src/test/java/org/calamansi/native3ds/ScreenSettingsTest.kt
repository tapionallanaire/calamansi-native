package org.calamansi.native3ds

import org.calamansi.native3ds.ScreenSettings.Companion.DEPTH
import org.calamansi.native3ds.ScreenSettings.Companion.LAYOUT
import org.calamansi.native3ds.ScreenSettings.Companion.STEREO
import org.calamansi.native3ds.ScreenSettings.Companion.TOP_WIDTH
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ScreenSettingsTest {
    @Test
    fun badValuesFallBackAndWholeNumbersMatch() {
        val s = ScreenSettings.from(mapOf("layout" to "spiral", "top_width" to 560, "slider_3d" to 1, "stereo" to null))
        assertEquals("large_top", s[LAYOUT])
        assertEquals(560.0, s[TOP_WIDTH])
        assertEquals(1.0, s[DEPTH])
        assertEquals("off", s[STEREO])
        for (option in ScreenSettings.ALL) assertTrue(option.key, option.initial in option.values)
    }

    @Test
    fun whatIsNotAListIsReadToo() {
        fun of(vararg stored: Pair<String, Any?>) = org.json.JSONObject(ScreenSettings.from(mapOf(*stored)).with(LAYOUT, "custom").toJson())
        val start = of("screen_gap" to -3, "second_opacity" to "thin", "custom" to "1,2")
        assertEquals("left out, so the native side's defaults count", emptyList<String>(), listOf("screen_gap", "second_opacity", "custom").filter(start::has))
        val chosen = "0,0,5000,5000;5000,0,5000,5000|0,0,5000,5000;5000,0,5000,5000"
        val own = of("screen_gap" to 24, "second_opacity" to 60, "custom" to chosen)
        assertEquals(listOf(24, 60, chosen), listOf("screen_gap", "second_opacity", "custom").map(own::get))
    }
}
