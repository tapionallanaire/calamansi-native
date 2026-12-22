package org.calamansi.native3ds

import android.view.MotionEvent
import kotlin.math.abs

/**
 * A swipe inward from the left or right edge of a screen, which opens a menu. A touch that starts
 * at an edge is held back until it is a swipe or not, and then still reaches the game: as a [Touch.TAP] when it was
 * short, or from [Touch.GAME] on when it moves another way or stays put ([stillThere]).
 */
class EdgeSwipe(density: Float, private val open: (fromLeft: Boolean) -> Unit) {
    enum class Touch { GAME, HELD, TAP }

    private val edge = EDGE_DP * density
    private val travel = 64 * density
    private val slop = 12 * density
    private var tracking = false
    private var fired = false
    private var startX = 0f
    private var startY = 0f
    private var inward = 1

    /** The furthest the finger went in. */
    private var reached = 0f

    fun onTouch(action: Int, x: Float, y: Float, width: Int): Touch = when (action) {
        MotionEvent.ACTION_DOWN -> {
            tracking = x <= edge || x >= width - edge
            fired = false
            startX = x
            startY = y
            inward = if (x <= edge) 1 else -1
            reached = 0f
            if (tracking) Touch.HELD else Touch.GAME
        }
        MotionEvent.ACTION_MOVE -> {
            val dx = (x - startX) * inward
            val dy = abs(y - startY)
            reached = maxOf(reached, dx)
            when {
                !tracking -> Touch.GAME
                fired -> Touch.HELD
                dx >= travel && dx > dy -> fire()
                dx < -slop || (dy > slop && dy > dx) -> { tracking = false; Touch.GAME }
                else -> Touch.HELD
            }
        }
        // the system's own back gesture took the touch: that was this swipe
        MotionEvent.ACTION_CANCEL -> when {
            !tracking -> Touch.GAME
            fired -> { tracking = false; Touch.HELD }
            else -> fire().also { tracking = false }
        }
        MotionEvent.ACTION_UP -> {
            val held = tracking
            tracking = false
            if (!held) Touch.GAME else if (fired) Touch.HELD else Touch.TAP
        }
        else -> if (tracking) Touch.HELD else Touch.GAME
    }

    /** Asked [HOLD_MS] after a held-back touch began: true when the finger rests there, and the game gets it now. */
    fun stillThere(): Boolean {
        if (!tracking || fired || reached > slop) return false
        tracking = false
        return true
    }

    private fun fire(): Touch {
        fired = true
        open(inward > 0)
        return Touch.HELD
    }

    companion object {
        const val HOLD_MS = 150L
        const val EDGE_DP = 24
    }
}
