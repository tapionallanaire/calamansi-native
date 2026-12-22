package org.calamansi.native3ds

import android.content.pm.ActivityInfo
import org.calamansi.native3ds.screens.CustomLayout
import org.json.JSONObject

/**
 * How a game's two screens are laid out and shown, one choice of [Option.values] per [Option].
 * [toJson] is what `ctr_runtime::screens::ScreenSettings` reads; [org.calamansi.native3ds.settings.SettingsStore.screens]
 * gives a game's.
 */
class ScreenSettings private constructor(private val chosen: Map<String, Any>) {

    class Option(val key: String, val label: String, val help: String, val initial: Any, vararg val values: Pair<Any, String>)

    operator fun get(option: Option): Any = chosen[option.key] ?: option.initial

    fun name(option: Option): String = option.values.first { same(it.first, get(option)) }.second

    fun with(option: Option, value: Any): ScreenSettings = from(chosen + (option.key to value))

    /** The next of [offered], or the first when the current choice is not among them. */
    fun next(option: Option, offered: List<Any> = option.values.map { it.first }): ScreenSettings =
        with(option, offered[(offered.indexOfFirst { same(it, get(option)) } + 1) % offered.size])

    /** The Activity orientation asked for. */
    fun requestedOrientation(): Int = when (get(ORIENTATION)) {
        "portrait" -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        "auto" -> ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
        else -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
    }

    fun toJson(): String = JSONObject(chosen).toString()

    companion object {
        private val LAYOUTS = arrayOf<Pair<Any, String>>(
            "large_top" to "LARGE TOP",
            "side_by_side" to "SIDE BY SIDE",
            "stacked" to "STACKED",
            "picture_in_picture" to "PICTURE IN PICTURE",
            "one_screen" to "ONE SCREEN",
            "top_only" to "TOP ONLY",
            "bottom_only" to "BOTTOM ONLY",
            "large_both" to "LARGE WITH BOTH",
            "custom" to "CUSTOM",
        )
        private val PLACES = arrayOf<Pair<Any, String>>(
            "bottom" to "BOTTOM",
            "bottom_left" to "BOTTOM LEFT",
            "bottom_right" to "BOTTOM RIGHT",
            "top_left" to "TOP LEFT",
            "top_right" to "TOP RIGHT",
        )
        private val OFF_ON = arrayOf<Pair<Any, String>>(false to "OFF", true to "ON")

        private fun percent(vararg values: Int) = values.map { (it as Any) to "$it%" }.toTypedArray()

        val LAYOUT = Option("layout", "Screen Layout", "How the two screens share this display", "large_top", *LAYOUTS)
        val PORTRAIT_LAYOUT =
            Option("portrait_layout", "Upright Screen Layout", "Used while the device is held upright", "stacked", *LAYOUTS)
        val POPUP_SIZE = Option(
            "popup_size", "Touch Screen Size", "Its height, as a share of the top screen's", 75, *percent(50, 65, 75, 85, 100),
        )
        val POPUP_PLACE = Option("popup_place", "Touch Screen Place", "Where it opens over the top screen", "bottom", *PLACES)
        val PIP_SIZE = Option(
            "pip_size", "Small Screen Size", "Its height, as a share of the top screen's", 35, *percent(25, 35, 45, 60),
        )
        val PIP_PLACE = Option("pip_place", "Small Screen Place", "Where it sits over the top screen", "bottom_right", *PLACES)
        val LARGE_SIZE = Option(
            "large_size", "Small Screen Size", "Its height, as a share of the large screen's", 50, *percent(25, 35, 50, 65, 80, 100),
        )
        val LARGE_PLACE = Option("large_place", "Small Screen Place", "Which side of the large screen it is on", "bottom_right", *PLACES)
        val SECOND_SHOWS = Option(
            "second_shows", "Second Screen", "What the device's other screen shows", "other",
            "other" to "THE OTHER SCREEN", "top" to "TOP SCREEN", "bottom" to "BOTTOM SCREEN", "both" to "BOTH",
        )
        val TV_TOUCH = Option(
            "tv_touch", "Touch Screen on a TV", "Where the touch screen is while the game is on a TV", "device",
            "device" to "ON THIS DEVICE", "tv" to "ON THE TV TOO",
        )
        val ORIENTATION = Option(
            "orientation", "Orientation", "Auto turns the game with the device", "landscape",
            "landscape" to "LANDSCAPE", "portrait" to "PORTRAIT", "auto" to "AUTO",
        )
        val TOP_WIDTH = Option(
            "top_width", "Top Screen Shape", "Original widens by itself with the game's 16:9 enhancement; wide shapes stretch other games", 400.0,
            400.0 to "ORIGINAL 5:3", 426.67 to "WIDE 16:9", 560.0 to "WIDE 21:9",
        )
        val STRETCH = Option("stretch", "Fill This Display", "Stretches the picture over the black borders", false, *OFF_ON)
        val SECOND_STRETCH =
            Option("second_stretch", "Fill Second Display", "Stretches the picture on the other display", false, *OFF_ON)
        val INTEGER_SCALE = Option(
            "integer_scale", "Whole-Pixel Scaling", "Only whole multiples of the 3DS's pixels, with wider borders", false, *OFF_ON,
        )
        val STEREO = Option(
            "stereo", "Stereoscopic 3D", "Draws the top screen for each eye, which costs GPU time", "off",
            "off" to "OFF", "anaglyph" to "RED / CYAN", "side_by_side" to "SIDE BY SIDE",
            "half_side_by_side" to "HALF SIDE BY SIDE", "interlaced" to "ROWS",
        )
        val DEPTH = Option("slider_3d", "3D Depth", "The 3DS's 3D slider", 0.5, 0.25 to "25%", 0.5 to "50%", 0.75 to "75%", 1.0 to "100%")
        val STEREO_SWAP = Option("stereo_swap", "Swap 3D Eyes", "For cross-eyed viewing or reversed glasses", false, *OFF_ON)

        val ALL = listOf(
            LAYOUT, PORTRAIT_LAYOUT, POPUP_SIZE, POPUP_PLACE, PIP_SIZE, PIP_PLACE, LARGE_SIZE, LARGE_PLACE, ORIENTATION, TOP_WIDTH,
            STRETCH, SECOND_STRETCH, INTEGER_SCALE, STEREO, DEPTH, STEREO_SWAP, SECOND_SHOWS, TV_TOUCH,
        )

        /** What is no choice from a list, each with how it is read: null, which leaves it out, for the default and what it can't be. */
        private val FREE = mapOf<String, (Any?) -> Any?>(
            "screen_gap" to { value -> (value as? Number)?.toInt()?.takeIf { it in 1..480 } },
            "second_opacity" to { value -> (value as? Number)?.toInt()?.takeIf { it in 0..99 } },
            "custom" to { value -> CustomLayout.read(value as? String).takeIf { it != CustomLayout.START }?.encode() },
        )

        /** The layouts that suit a window taller than it is wide. */
        private val UPRIGHT = listOf<Any>("stacked", "picture_in_picture", "top_only", "bottom_only")

        /**
         * The rows the side panel shows, with the choices each goes through: only what has an effect with
         * this many displays, held this way.
         */
        fun rows(settings: ScreenSettings, dual: Boolean, upright: Boolean): List<Pair<Option, List<Any>>> {
            val shown = mutableListOf<Option>()
            val layout = if (upright) PORTRAIT_LAYOUT else LAYOUT
            if (!dual) {
                shown += layout
                when (settings[layout]) {
                    "one_screen" -> shown += listOf(POPUP_SIZE, POPUP_PLACE)
                    "picture_in_picture" -> shown += listOf(PIP_SIZE, PIP_PLACE)
                    "large_top" -> shown += listOf(LARGE_SIZE, LARGE_PLACE)
                }
                shown += ORIENTATION
            }
            shown += listOf(TOP_WIDTH, STRETCH)
            if (dual) shown += SECOND_STRETCH
            shown += listOf(INTEGER_SCALE, STEREO)
            if (settings[STEREO] != "off") shown += listOf(DEPTH, STEREO_SWAP)
            return shown.map { it to if (it === PORTRAIT_LAYOUT) UPRIGHT else it.values.map { v -> v.first } }
        }

        /** Every option from [stored], its default standing in for a value that is not one of its choices, and what [FREE] has. */
        fun from(stored: Map<String, Any?>): ScreenSettings = ScreenSettings(
            ALL.associate { option ->
                option.key to (option.values.firstOrNull { same(it.first, stored[option.key]) }?.first ?: option.initial)
            } + FREE.mapNotNull { (key, read) -> read(stored[key])?.let { key to it } },
        )

        fun prefKey(titleId: String) = "screens_$titleId"

        // JSON gives a whole Double back as an Int
        private fun same(a: Any, b: Any?): Boolean =
            if (a is Number && b is Number) a.toDouble() == b.toDouble() else a == b
    }
}
