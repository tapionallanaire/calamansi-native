// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/screens/ScreenRole.java and Screens.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.screens

import kotlin.math.hypot
import kotlin.math.roundToInt

/** What a display is to the app. The rule is plain Kotlin, so it is tested without a display; [Displays] reads the facts. */
enum class ScreenRole(val words: String) {
    /** One of the device's own: a built-in one, or a small screen on a cable (a clip-on one). */
    DEVICE("device screen"),

    /** A TV or monitor, on a cable or wireless. Never the bottom screen; the game plays there when Settings say so. */
    TV("TV or monitor"),

    /** A private display (screen recording) or another app's virtual one (a cast, a remote desktop): left alone. */
    NONE("not used");

    companion object {
        /** `Display.TYPE_*`, which Android hides; the same since 4.2. [UNKNOWN]: it could not be read. */
        const val UNKNOWN = 0
        const val INTERNAL = 1
        const val EXTERNAL = 2
        const val WIFI = 3
        const val OVERLAY = 4
        const val VIRTUAL = 5

        /** Handhelds stop near 7 inches and monitors start near 13. */
        private const val CLIP_ON_MAX_INCHES = 9.0

        /** A 4K TV gets the picture enlarged by the display hardware, instead of the GPU drawing all of its pixels. */
        private const val TV_LINES = 1080

        /**
         * [maker]: a physical display that says who made it; wireless, simulated and virtual ones don't. [inches]: 0 when not
         * known. [emulator]: the Android emulator's extra display, which stands in for a second built-in screen.
         */
        fun of(type: Int, isPrivate: Boolean, maker: Boolean, inches: Double, emulator: Boolean): ScreenRole {
            val byCable = if (inches > 0 && inches <= CLIP_ON_MAX_INCHES) DEVICE else TV
            return when {
                isPrivate -> NONE
                type == INTERNAL -> DEVICE
                type == EXTERNAL -> byCable
                type == WIFI || type == OVERLAY -> TV
                type == VIRTUAL || !maker -> if (emulator) DEVICE else NONE
                else -> byCable
            }
        }

        /**
         * A second built-in display with the name and the size of the main one, either way round. The AYN Odin 2 lists one with
         * nothing attached, and nobody can see it. A real second screen differs in size.
         */
        fun copyOfMain(type: Int, name: String?, size: Pair<Int, Int>, mainName: String?, mainSize: Pair<Int, Int>): Boolean =
            (type == INTERNAL || type == UNKNOWN) && name != null && name == mainName && size.first > 0 && size.second > 0 &&
                (size == mainSize || size.second to size.first == mainSize)

        /** The diagonal; 0 when the dots per inch are not real (a monitor that does not say its size). */
        fun inches(width: Int, height: Int, xdpi: Float, ydpi: Float): Double =
            if (width <= 0 || height <= 0 || xdpi < 20 || ydpi < 20) 0.0 else hypot(width / xdpi.toDouble(), height / ydpi.toDouble())

        /** The size of the game's picture on a TV of this size: its shape, at most 1080 lines, and an even width. */
        fun tvPicture(width: Int, height: Int): Pair<Int, Int> {
            if (width <= 0 || height <= TV_LINES) return width to height
            val narrower = (width * TV_LINES.toDouble() / height).roundToInt()
            return narrower + (narrower and 1) to TV_LINES
        }
    }
}
