package org.calamansi.native3ds

import android.view.MotionEvent.ACTION_CANCEL
import android.view.MotionEvent.ACTION_DOWN
import android.view.MotionEvent.ACTION_MOVE
import android.view.MotionEvent.ACTION_UP
import org.calamansi.native3ds.EdgeSwipe.Touch.GAME
import org.calamansi.native3ds.EdgeSwipe.Touch.HELD
import org.calamansi.native3ds.EdgeSwipe.Touch.TAP
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EdgeSwipeTest {
    private var opened = 0
    private var fromLeft: Boolean? = null
    private val swipe = EdgeSwipe(1f) { opened++; fromLeft = it }
    private fun touch(action: Int, x: Float, y: Float = 100f) = swipe.onTouch(action, x, y, 1000)

    @Test
    fun aSwipeInFromEitherEdgeOpensOnce() {
        assertEquals(listOf(HELD, HELD, HELD, HELD), listOf(touch(ACTION_DOWN, 995f), touch(ACTION_MOVE, 920f), touch(ACTION_MOVE, 800f), touch(ACTION_UP, 800f)))
        assertEquals(1, opened)
        assertEquals(false, fromLeft)
        touch(ACTION_DOWN, 3f)
        assertEquals(HELD, touch(ACTION_CANCEL, 20f)) // the system's own gesture
        assertEquals(2, opened)
        assertEquals(true, fromLeft)
    }

    @Test
    fun otherTouchesReachTheGame() {
        assertEquals(listOf(GAME, GAME, GAME), listOf(touch(ACTION_DOWN, 500f), touch(ACTION_MOVE, 900f), touch(ACTION_UP, 900f)))
        // at the edge: a tap, a drag along it, and a finger that rests
        assertEquals(listOf(HELD, TAP), listOf(touch(ACTION_DOWN, 5f), touch(ACTION_UP, 6f)))
        assertEquals(listOf(HELD, GAME, GAME), listOf(touch(ACTION_DOWN, 5f), touch(ACTION_MOVE, 8f, 140f), touch(ACTION_UP, 8f, 200f)))
        touch(ACTION_DOWN, 5f)
        assertTrue(swipe.stillThere())
        assertEquals(GAME, touch(ACTION_MOVE, 100f))
        assertEquals(0, opened)
        touch(ACTION_DOWN, 5f)
        touch(ACTION_MOVE, 40f)
        assertFalse(swipe.stillThere())
    }
}
