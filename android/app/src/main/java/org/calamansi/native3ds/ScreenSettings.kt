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

    class Option(val key: String, val initial: Any, vararg val values: Any)

    operator fun get(option: Option): Any = chosen[option.key] ?: option.initial

    fun with(option: Option, value: Any): ScreenSettings = from(chosen + (option.key to value))

    /** The Activity orientation asked for. */
    fun requestedOrientation(): Int = when (get(ORIENTATION)) {
        "portrait" -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
        "auto" -> ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
        else -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
    }

    fun toJson(): String = JSONObject(chosen).toString()

    companion object {
        private val LAYOUTS = arrayOf<Any>(
            "large_top", "side_by_side", "stacked", "picture_in_picture", "one_screen", "top_only", "bottom_only", "large_both", "custom",
        )
        private val PLACES = arrayOf<Any>("bottom", "bottom_left", "bottom_right", "top_left", "top_right")

        val LAYOUT = Option("layout", "large_top", *LAYOUTS)
        val PORTRAIT_LAYOUT = Option("portrait_layout", "stacked", *LAYOUTS)
        val POPUP_SIZE = Option("popup_size", 75, 50, 65, 75, 85, 100)
        val POPUP_PLACE = Option("popup_place", "bottom", *PLACES)
        val PIP_SIZE = Option("pip_size", 35, 25, 35, 45, 60)
        val PIP_PLACE = Option("pip_place", "bottom_right", *PLACES)
        val LARGE_SIZE = Option("large_size", 50, 25, 35, 50, 65, 80, 100)
        val LARGE_PLACE = Option("large_place", "bottom_right", *PLACES)
        val SECOND_SHOWS = Option("second_shows", "other", "other", "top", "bottom", "both")
        val TV_TOUCH = Option("tv_touch", "device", "device", "tv")
        val ORIENTATION = Option("orientation", "landscape", "landscape", "portrait", "auto")
        val TOP_WIDTH = Option("top_width", 400.0, 400.0, 426.67, 560.0)
        val STRETCH = Option("stretch", false, false, true)
        val SECOND_STRETCH = Option("second_stretch", false, false, true)
        val INTEGER_SCALE = Option("integer_scale", false, false, true)
        val STEREO = Option("stereo", "off", "off", "anaglyph", "side_by_side", "half_side_by_side", "interlaced")
        val DEPTH = Option("slider_3d", 0.5, 0.25, 0.5, 0.75, 1.0)
        val STEREO_SWAP = Option("stereo_swap", false, false, true)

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

        /** Every option from [stored], its default standing in for a value that is not one of its choices, and what [FREE] has. */
        fun from(stored: Map<String, Any?>): ScreenSettings = ScreenSettings(
            ALL.associate { option ->
                option.key to (option.values.firstOrNull { same(it, stored[option.key]) } ?: option.initial)
            } + FREE.mapNotNull { (key, read) -> read(stored[key])?.let { key to it } },
        )

        fun prefKey(titleId: String) = "screens_$titleId"

        // JSON gives a whole Double back as an Int
        private fun same(a: Any, b: Any?): Boolean =
            if (a is Number && b is Number) a.toDouble() == b.toDouble() else a == b
    }
}
