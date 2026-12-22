package org.calamansi.native3ds

import android.content.SharedPreferences
import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.lang.reflect.Proxy

class ControlsTest {
    /** Preferences in memory, as far as [Controls] uses them. */
    private fun memoryPrefs(): SharedPreferences {
        val values = HashMap<String, Any?>()
        val loader = javaClass.classLoader
        val edit = Proxy.newProxyInstance(loader, arrayOf(SharedPreferences.Editor::class.java)) { self, method, args ->
            when (method.name) {
                "putString", "putBoolean" -> if (args[1] == null) values.remove(args[0]) else values[args[0] as String] = args[1]
                "remove" -> values.remove(args[0])
                "apply" -> return@newProxyInstance null
                else -> error(method.name)
            }
            self
        }
        return Proxy.newProxyInstance(loader, arrayOf(SharedPreferences::class.java)) { _, method, args ->
            when (method.name) {
                "edit" -> edit
                "contains" -> args[0] in values
                "getString", "getBoolean" -> values[args[0]] ?: args[1]
                else -> error(method.name)
            }
        } as SharedPreferences
    }

    @Test
    fun aGamesOwnControlsStartAsTheSharedOnesAndSurviveGoingBackToThose() {
        val prefs = memoryPrefs()
        Controls.rebind(prefs, "T", 0, KeyEvent.KEYCODE_BUTTON_L1)
        Controls.setOwnScope(prefs, "T", true)
        assertEquals(0, Controls.load(prefs, "T")[KeyEvent.KEYCODE_BUTTON_L1])
        Controls.rebind(prefs, "T", 1, KeyEvent.KEYCODE_BUTTON_L1)
        assertEquals(0, Controls.load(prefs, "other")[KeyEvent.KEYCODE_BUTTON_L1])
        Controls.setOwnScope(prefs, "T", false)
        assertEquals(0, Controls.load(prefs, "T")[KeyEvent.KEYCODE_BUTTON_L1])
        Controls.setOwnScope(prefs, "T", true)
        assertEquals(1, Controls.load(prefs, "T")[KeyEvent.KEYCODE_BUTTON_L1])
    }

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

    @Test
    fun aComboAndTheShortcutsOutliveEveryOtherChange() {
        val menu = KeyEvent.KEYCODE_BUTTON_THUMBR
        val map = Controls.withCombo(Controls.thorDefaults(nintendo = false), setOf(9, 8)) + (menu to AppAction.MENU.target)
        assertEquals(setOf(8, 9), Controls.combo(Controls.parse(Controls.encode(map))!!))
        val nintendo = Controls.relaid(map, Controls.thorDefaults(nintendo = true))
        assertEquals(0, nintendo[KeyEvent.KEYCODE_BUTTON_A])
        for (changed in listOf(nintendo, Controls.faceSwapped(map), Controls.rebound(map, 0, KeyEvent.KEYCODE_BUTTON_L1), Controls.cleared(map, 9))) {
            assertEquals(setOf(8, 9), Controls.combo(changed))
            assertEquals(menu, Controls.keyFor(changed, AppAction.MENU.target))
        }
        assertNull(Controls.keyFor(Controls.cleared(map, 9), 9)) // L has no key, and is still part of the combo
        assertEquals(emptySet<Int>(), Controls.combo(Controls.withCombo(map, emptySet())))
    }
}
