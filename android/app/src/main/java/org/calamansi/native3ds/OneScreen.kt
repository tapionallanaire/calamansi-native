package org.calamansi.native3ds

import android.content.Context
import android.content.SharedPreferences
import android.view.MotionEvent
import android.widget.TextView

/**
 * The one-screen layout's settings for one title, and the touches on it: the top screen fills the display and
 * the touch screen comes over it by hand, or by itself in the Pokemon games it follows (ctr_runtime::one_screen).
 */
class OneScreen(private val prefs: SharedPreferences, private val titleId: String) {

    companion object {
        /** Popup heights offered, in percent of the top screen's. */
        val SIZES = listOf(50, 60, 75, 90, 100)

        /** In the order ctr_runtime::one_screen reads them. */
        val PLACES = listOf("Bottom", "Bottom left", "Bottom right", "Top left", "Top right")

        /** The entry after [current]; the first one when [current] is none of them. */
        fun next(values: List<Int>, current: Int): Int = values[(values.indexOf(current) + 1) % values.size]
    }

    var enabled = prefs.getBoolean("one_screen_$titleId", false)
        private set
    var size = prefs.getInt("popup_size", 75).coerceIn(50, 100)
        private set
    var place = prefs.getInt("popup_place", 0).coerceIn(PLACES.indices)
        private set

    /** The on-screen button that shows or hides the touch screen, for a device with no gamepad. */
    fun button(ctx: Context, onClick: () -> Unit): TextView = CalamansiTheme.pillButton(
        ctx, "Touch", 0xA80A120D.toInt(), CalamansiTheme.TEXT_PRIMARY, CalamansiTheme.STROKE, 99,
    ) { onClick() }.apply {
        // the gamepad's focus stays with the game
        isFocusable = false
        contentDescription = "Show or hide the 3DS touch screen"
    }

    fun toggleEnabled() {
        enabled = !enabled
        prefs.edit().putBoolean("one_screen_$titleId", enabled).apply()
        apply()
    }

    fun nextSize() {
        size = next(SIZES, size)
        prefs.edit().putInt("popup_size", size).apply()
        apply()
    }

    fun nextPlace() {
        place = next(PLACES.indices.toList(), place)
        prefs.edit().putInt("popup_place", place).apply()
        apply()
    }

    /** Hands the settings to the running session. */
    fun apply() = NativeBridge.nativeSetOneScreen(enabled, size, place)

    /**
     * The 3DS touch screen's pixel under the first finger that is on it, or null where none is. Only a
     * finger that goes down with no other one on the display can send the touch screen away.
     */
    fun touch(viewW: Int, viewH: Int, ev: MotionEvent): Pair<Int, Int>? {
        val action = ev.actionMasked
        if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) return null
        val lifted = if (action == MotionEvent.ACTION_POINTER_UP) ev.actionIndex else -1
        for (i in 0 until ev.pointerCount) {
            if (i == lifted) continue
            val at = NativeBridge.nativeOneScreenTouch(ev.getX(i), ev.getY(i), viewW, viewH, action == MotionEvent.ACTION_DOWN)
            if (at >= 0) return (at shr 16) to (at and 0xFFFF)
        }
        return null
    }
}
