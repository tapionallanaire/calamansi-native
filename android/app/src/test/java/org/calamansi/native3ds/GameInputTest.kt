package org.calamansi.native3ds

import android.view.KeyEvent
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GameInputTest {
    private val actions = mutableListOf<Pair<AppAction, Boolean>>()
    private val input = GameInput { action, down -> actions += action to down }

    private val a = KeyEvent.KEYCODE_BUTTON_A
    private val b = KeyEvent.KEYCODE_BUTTON_B
    private val r2 = KeyEvent.KEYCODE_BUTTON_R2
    private val zr = 1 shl 15
    private val map = mapOf(a to 0, b to 0, r2 to 15, KeyEvent.KEYCODE_DPAD_UP to 6)

    private fun buttons(frames: Int) = List(frames) { input.step().buttons }
    private fun trigger(value: Float, live: Boolean = true) = input.axes(PadAxes(rightTrigger = value), live)

    @Test
    fun aTapBetweenTwoFramesShowsAndAFastSecondTapStaysASecondTap() {
        input.configure(map, InputSettings())
        input.keyDown(a, 0)
        input.keyUp(a)
        assertEquals(listOf(1, 1, 1, 0), buttons(4))
        input.keyDown(a, 0)
        input.keyUp(a)
        assertEquals(listOf(1), buttons(1))
        input.keyDown(a, 0)
        input.keyUp(a)
        assertEquals(listOf(0, 1, 1, 1, 0), buttons(5))
        // the hat and the triggers too
        input.axes(PadAxes(hatY = 1f, rightTrigger = 1f), true)
        input.axes(PadAxes(), true)
        assertEquals(listOf(zr or (1 shl 6), zr or (1 shl 6), zr or (1 shl 6), 0), buttons(4))
    }

    @Test
    fun aTriggerThatSendsKeyAndAxisPressesOnce() {
        input.configure(mapOf(r2 to AppAction.PAUSE.target), InputSettings())
        trigger(0.6f)
        input.keyDown(r2, 0)
        trigger(0.4f) // still held: it lets go lower than it takes hold
        input.keyUp(r2)
        assertEquals(listOf(AppAction.PAUSE to true), actions)
        trigger(0.2f)
        assertEquals(listOf(AppAction.PAUSE to true, AppAction.PAUSE to false), actions)
    }

    @Test
    fun twoKeysOnOneButtonLetGoSeparatelyAndAReleaseUndoesItsOwnPress() {
        input.configure(map, InputSettings())
        input.keyDown(a, 0)
        input.keyDown(b, 0)
        input.keyUp(a)
        assertEquals(1, buttons(5).last())
        input.configure(mapOf(b to 1), InputSettings()) // rebound while held
        assertEquals(1, input.step().buttons)
        assertTrue(input.keyUp(b))
        assertEquals(0, input.step().buttons)
        assertFalse(input.keyUp(a))
    }

    @Test
    fun whatWasHeldAtAReleaseOfEverythingNeedsANewPress() {
        input.configure(map, InputSettings())
        input.keyDown(a, 0)
        input.axes(PadAxes(leftX = 1f, rightTrigger = 1f), true)
        input.releaseAll()
        assertEquals(0, input.step().buttons)
        assertEquals(0f, input.step().stickX)
        input.keyDown(a, 3) // the held key repeats
        trigger(1f)
        input.keyDown(r2, 0) // the trigger's key, late in the same press
        assertEquals(0, input.step().buttons)
        trigger(0f, live = false) // seen let go while a menu was open
        trigger(1f)
        input.keyDown(a, 0)
        assertEquals(zr or 1, input.step().buttons)
    }

    @Test
    fun aDpadLetGoOfUnseenPressesAgainOnceTheWindowIsBack() {
        input.configure(map, InputSettings())
        input.axes(PadAxes(hatY = 1f), true)
        input.releaseAll()
        input.focusBack()
        input.axes(PadAxes(hatY = 1f), true)
        assertEquals(1 shl 6, input.step().buttons)
    }

    @Test
    fun whatAMenuOrAPauseTookDoesNotReachTheGame() {
        input.configure(map, InputSettings())
        input.axes(PadAxes(hatY = 1f, rightTrigger = 1f), false) // pressed in the menu, held as it closes
        input.axes(PadAxes(hatY = 1f, rightTrigger = 1f), true)
        assertEquals(0, input.step().buttons)
        input.axes(PadAxes(), true)
        input.keyDown(a, 0)
        input.keyUp(a)
        input.dropTaps()
        assertEquals(0, input.step().buttons)
    }

    @Test
    fun releasingEverythingEndsAHeldAction() {
        input.configure(emptyMap(), InputSettings())
        input.touchButton(AppAction.FAST_FORWARD.target, true)
        input.releaseAll()
        input.touchButton(AppAction.FAST_FORWARD.target, false)
        assertEquals(listOf(AppAction.FAST_FORWARD to true, AppAction.FAST_FORWARD to false), actions)
    }

    @Test
    fun theDeadZoneIsRoundAndLeavesNoJump() {
        assertArrayEquals(floatArrayOf(0f, 0f), GameInput.pastDeadZone(0.08f, 0.08f, 0.12f), 0f)
        assertArrayEquals(floatArrayOf(0.01f, 0f), GameInput.pastDeadZone(0.1288f, 0f, 0.12f), 0.001f)
        assertArrayEquals(floatArrayOf(0f, -1f), GameInput.pastDeadZone(0f, -1f, 0.12f), 0.001f)
        assertArrayEquals(floatArrayOf(0f, 0f), GameInput.pastDeadZone(Float.NaN, 1f, 0.12f), 0f)
    }

    @Test
    fun sticksCanBeTheDpadTheCursorAndTheTilt() {
        val settings = InputSettings(deadZone = 0f, leftStickDpad = true, rightStickCursor = true)
        input.configure(map + (b to AppAction.MOTION_GATE.target), settings.copy(stickMotion = InputSettings.STICK_MOTION_HELD, reverseTiltX = true))
        input.axes(PadAxes(leftX = -1f, rightX = 1f, rightTrigger = 1f), true)
        var f = input.step()
        assertEquals(1 shl 5, f.buttons) // left, and ZR went to the cursor
        assertEquals(listOf(0f, 0f, 0f, 0f), listOf(f.stickX, f.stickY, f.cstickX, f.cstickY))
        assertEquals(listOf(164, 120, true, false), listOf(f.cursorX, f.cursorY, f.tap, f.stickMotion))
        input.keyDown(b, 0)
        f = input.step()
        assertEquals(listOf(-1f, true, 164), listOf(f.tiltX, f.stickMotion, f.cursorX))
        input.axes(PadAxes(rightY = 1f), true)
        assertEquals(-1f, input.step().tiltY)
        input.keyUp(b)
        assertEquals(116, input.step().cursorY)
    }

    @Test
    fun aComboPressesItsButtonsTogether() {
        val lr = (1 shl 9) or (1 shl 8)
        input.configure(Controls.withCombo(mapOf(b to AppAction.COMBO.target), setOf(9, 8)), InputSettings())
        input.keyDown(b, 0)
        assertEquals(lr, buttons(5).last())
        input.keyUp(b)
        assertEquals(0, input.step().buttons)
        input.keyDown(b, 0) // a tap shorter than a frame shows too
        input.keyUp(b)
        assertEquals(lr, buttons(1).last())
    }

    @Test
    fun theDpadTakesTheStickItIsSwappedWith() {
        input.configure(map, InputSettings(deadZone = 0f, leftStickDpad = true))
        input.keyDown(KeyEvent.KEYCODE_DPAD_UP, 0)
        input.step().let { assertEquals(listOf(0, 0f, 1f), listOf(it.buttons, it.stickX, it.stickY)) }
        input.keyUp(KeyEvent.KEYCODE_DPAD_UP)
        assertEquals(0, buttons(5).last())
        assertEquals(0f, input.step().stickY)
    }

    @Test
    fun onScreenControlsActLikeTheirButtons() {
        input.configure(emptyMap(), InputSettings())
        input.touchButton(0, true)
        input.touchStick(0, floatArrayOf(0.05f, 1f))
        input.step().let { assertEquals(listOf(1, 0.05f, 1f), listOf(it.buttons, it.stickX, it.stickY)) }
        input.touchButton(0, false)
        input.touchStick(0, null)
        assertEquals(0, buttons(3).last())
        assertEquals(0f, input.step().stickY)
    }

    @Test
    fun aWindowDropsWhatWasPressedBeforeIt() {
        val presses = KeyPresses()
        assertFalse(presses.accepts(KeyEvent.ACTION_DOWN, a, 4))
        assertFalse(presses.accepts(KeyEvent.ACTION_UP, a, 0))
        assertTrue(presses.accepts(KeyEvent.ACTION_DOWN, a, 0))
        assertTrue(presses.accepts(KeyEvent.ACTION_DOWN, a, 1))
        assertTrue(presses.accepts(KeyEvent.ACTION_UP, a, 0))
        assertFalse(presses.accepts(KeyEvent.ACTION_UP, a, 0))
    }
}
