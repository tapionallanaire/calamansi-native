package org.calamansi.native3ds

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ControlsTest {
    @Test
    fun thorLayoutsSwapFaceButtons() {
        val xbox = Controls.thorDefaults(nintendo = false)
        val nintendo = Controls.thorDefaults(nintendo = true)
        assertEquals(0, xbox[KeyEvent.KEYCODE_BUTTON_B]) // right face button -> 3DS A
        assertEquals(0, nintendo[KeyEvent.KEYCODE_BUTTON_A])
        assertEquals(10, xbox[KeyEvent.KEYCODE_BUTTON_Y]) // top face button -> 3DS X
        assertEquals(10, nintendo[KeyEvent.KEYCODE_BUTTON_X])
        assertEquals(xbox.size, nintendo.size)
    }

    @Test
    fun encodeParseRoundTripAndBadInput() {
        val map = Controls.thorDefaults(nintendo = true)
        assertEquals(map, Controls.parse(Controls.encode(map)))
        assertEquals(mapOf(96 to 0), Controls.parse("96:0,bad,1:"))
        assertNull(Controls.parse(null))
    }

    @Test
    fun reboundMovesKeyAndDropsOldOwners() {
        val map = Controls.thorDefaults(nintendo = false) + (KeyEvent.KEYCODE_DPAD_UP to 6) // as load() returns
        // Put 3DS A on L1: L1 loses 3DS L, BUTTON_B loses 3DS A.
        val out = Controls.rebound(map, bit = 0, keyCode = KeyEvent.KEYCODE_BUTTON_L1)
        assertEquals(0, out[KeyEvent.KEYCODE_BUTTON_L1])
        assertNull(out[KeyEvent.KEYCODE_BUTTON_B])
        assertEquals(KeyEvent.KEYCODE_BUTTON_L1, Controls.keyFor(out, 0))
        assertNull(Controls.keyFor(out, 9))
        assertNull(out[KeyEvent.KEYCODE_DPAD_UP]) // fixed keys are never stored
    }

    @Test
    fun clearingAndSwappingFaceButtonsKeepTheRest() {
        val map = Controls.thorDefaults(nintendo = false) + (KeyEvent.KEYCODE_DPAD_UP to 6)
        val cleared = Controls.cleared(map, 0)
        assertNull(Controls.keyFor(cleared, 0))
        assertEquals(Controls.thorDefaults(nintendo = false).size - 1, cleared.size)
        assertEquals(Controls.thorDefaults(nintendo = true), Controls.faceSwapped(map))
        assertEquals(emptyMap<Int, Int>(), Controls.parse(Controls.encode(emptyMap())))
    }
}
