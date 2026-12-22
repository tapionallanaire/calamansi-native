package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class TouchLayoutTest {
    /** Width, height and density held sideways: a 20:9 and a 16:9 phone, and a 4:3 tablet. */
    private val windows = listOf(Triple(2400, 1080, 2.75f), Triple(1920, 1080, 2.625f), Triple(2048, 1536, 2f))

    @Test
    fun presetsKeepEveryGroupInTheWindowAndApart() {
        for ((long, short, density) in windows) for (upright in listOf(false, true)) {
            val (w, h) = if (upright) short to long else long to short
            for ((name, places) in TouchLayout.presets(upright)) {
                val frames = TouchPart.entries.map { it to TouchLayout.frame(it, places.getValue(it), w, h, density) }
                for ((i, one) in frames.withIndex()) {
                    val (part, f) = one
                    val where = "$name on ${w}x$h: $part"
                    assertTrue(where, f[0] >= 0 && f[1] >= 0 && f[0] + f[2] <= w && f[1] + f[3] <= h)
                    // under both screens, where the phone is tall enough for that
                    if (upright && long > short * 1.5f) assertTrue(where, f[1] >= TouchLayout.area(w, h).first)
                    for ((other, o) in frames.drop(i + 1)) {
                        val apart = f[0] >= o[0] + o[2] || o[0] >= f[0] + f[2] || f[1] >= o[1] + o[3] || o[1] >= f[1] + f[3]
                        assertTrue("$where over $other", apart)
                    }
                }
            }
        }
    }

    @Test
    fun savedPlacesReadBackAndBadOnesAreLeftOut() {
        val places = TouchLayout.presets(upright = false).values.first()
        assertEquals(places, TouchLayout.decode(TouchLayout.encode(places)))
        assertEquals(
            mapOf(TouchPart.L to TouchPlace(1f, 0f, TouchLayout.MAX_SCALE)),
            TouchLayout.decode("L=7,-1,9;R=1,2;ZL=a,b,c;NONE=1,1,1;;ZR"),
        )
    }
}
