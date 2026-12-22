package org.calamansi.native3ds

import android.content.SharedPreferences
import kotlin.math.roundToInt

/** The groups of on-screen controls, each with its size at scale 1, in dp. */
enum class TouchPart(val widthDp: Int, val heightDp: Int, val label: String) {
    CIRCLE_PAD(140, 140, "Circle Pad"),
    DPAD(150, 150, "D-pad"),
    FACE(160, 160, "A, B, X and Y"),
    C_STICK(92, 92, "C-Stick"),
    L(78, 44, "L"),
    ZL(78, 44, "ZL"),
    R(78, 44, "R"),
    ZR(78, 44, "ZR"),
    START_SELECT(140, 42, "Select and Start"),

    /** The app's own. */
    APP(150, 42, "Menu, swap screens and pause"),
    FAST_FORWARD(78, 44, "Fast forward"),
}

/** Where a group sits: its centre as a share of the window (held upright, of the space under the screens), and its size. */
data class TouchPlace(val x: Float, val y: Float, val scale: Float)

/** How the on-screen controls are arranged for one way of holding the phone, and how they look. Shared by all games. */
data class TouchLayout(
    /** A preset's name, or [CUSTOM]. */
    val name: String,
    val places: Map<TouchPart, TouchPlace>,
    val hidden: Set<TouchPart> = emptySet(),
    val opacityPercent: Int = 80,
    val haptics: Boolean = true,
) {
    fun save(prefs: SharedPreferences, upright: Boolean) {
        val way = way(upright)
        prefs.edit()
            .putString("touch_preset_$way", name)
            .putString("touch_places_$way", if (name == CUSTOM) encode(places) else null)
            .putString("touch_hidden_$way", hidden.joinToString(",") { it.name })
            .putInt("touch_opacity", opacityPercent)
            .putBoolean("touch_haptics", haptics)
            .apply()
    }

    companion object {
        const val CUSTOM = "Custom"
        const val MIN_SCALE = 0.6f
        const val MAX_SCALE = 1.8f
        val OPACITIES = listOf(100, 80, 60, 40, 25)

        const val KEY_MODE = "touch_controls"

        /** Shown while no controller is connected. */
        const val MODE_AUTO = 0
        const val MODE_ON = 1
        const val MODE_OFF = 2

        private val SIDEWAYS = linkedMapOf(
            "Standard" to mapOf(
                TouchPart.L to TouchPlace(.06f, .07f, 1f),
                TouchPart.ZL to TouchPlace(.17f, .07f, 1f),
                TouchPart.R to TouchPlace(.94f, .07f, 1f),
                TouchPart.ZR to TouchPlace(.83f, .07f, 1f),
                TouchPart.CIRCLE_PAD to TouchPlace(.11f, .34f, 1f),
                TouchPart.DPAD to TouchPlace(.11f, .72f, .95f),
                TouchPart.C_STICK to TouchPlace(.79f, .27f, .9f),
                TouchPart.FACE to TouchPlace(.88f, .6f, 1f),
                TouchPart.START_SELECT to TouchPlace(.88f, .94f, .85f),
                TouchPart.APP to TouchPlace(.27f, .94f, .85f),
                TouchPart.FAST_FORWARD to TouchPlace(.72f, .07f, .85f),
            ),
            "Small" to mapOf(
                TouchPart.L to TouchPlace(.05f, .06f, .8f),
                TouchPart.ZL to TouchPlace(.14f, .06f, .8f),
                TouchPart.R to TouchPlace(.95f, .06f, .8f),
                TouchPart.ZR to TouchPlace(.86f, .06f, .8f),
                TouchPart.CIRCLE_PAD to TouchPlace(.09f, .44f, .8f),
                TouchPart.DPAD to TouchPlace(.09f, .79f, .8f),
                TouchPart.C_STICK to TouchPlace(.82f, .36f, .7f),
                TouchPart.FACE to TouchPlace(.91f, .66f, .8f),
                TouchPart.START_SELECT to TouchPlace(.91f, .95f, .7f),
                TouchPart.APP to TouchPlace(.27f, .95f, .7f),
                TouchPart.FAST_FORWARD to TouchPlace(.77f, .06f, .7f),
            ),
        )
        private val UPRIGHT = linkedMapOf(
            "Upright" to mapOf(
                TouchPart.L to TouchPlace(.1f, .065f, .7f),
                TouchPart.ZL to TouchPlace(.29f, .065f, .7f),
                TouchPart.R to TouchPlace(.9f, .065f, .7f),
                TouchPart.ZR to TouchPlace(.71f, .065f, .7f),
                TouchPart.CIRCLE_PAD to TouchPlace(.2f, .3f, .75f),
                TouchPart.DPAD to TouchPlace(.2f, .68f, .75f),
                TouchPart.C_STICK to TouchPlace(.79f, .68f, .8f),
                TouchPart.FACE to TouchPlace(.78f, .33f, .75f),
                TouchPart.START_SELECT to TouchPlace(.72f, .945f, .7f),
                TouchPart.APP to TouchPlace(.25f, .945f, .7f),
                TouchPart.FAST_FORWARD to TouchPlace(.5f, .6f, .7f),
            ),
        )

        fun presets(upright: Boolean): Map<String, Map<TouchPart, TouchPlace>> = if (upright) UPRIGHT else SIDEWAYS

        private fun way(upright: Boolean) = if (upright) "upright" else "sideways"

        fun load(prefs: SharedPreferences, upright: Boolean): TouchLayout {
            val way = way(upright)
            val presets = presets(upright)
            val saved = prefs.getString("touch_preset_$way", null)
            val name = if (saved == CUSTOM || saved in presets) saved!! else presets.keys.first()
            return TouchLayout(
                name,
                presets[name] ?: (presets.values.first() + decode(prefs.getString("touch_places_$way", null))),
                prefs.getString("touch_hidden_$way", null).orEmpty().split(',')
                    .mapNotNull { hidden -> TouchPart.entries.firstOrNull { it.name == hidden } }.toSet(),
                prefs.getInt("touch_opacity", 80).coerceIn(OPACITIES.last(), OPACITIES.first()),
                prefs.getBoolean("touch_haptics", true),
            )
        }

        fun encode(places: Map<TouchPart, TouchPlace>): String =
            places.entries.joinToString(";") { (part, p) -> "${part.name}=${p.x},${p.y},${p.scale}" }

        /** The groups [saved] places; one it does not name, or not with three numbers, is left out. */
        fun decode(saved: String?): Map<TouchPart, TouchPlace> = saved.orEmpty().split(';').mapNotNull { entry ->
            val part = TouchPart.entries.firstOrNull { it.name == entry.substringBefore('=') } ?: return@mapNotNull null
            val n = entry.substringAfter('=', "").split(',').mapNotNull { it.toFloatOrNull()?.takeIf(Float::isFinite) }
            if (n.size != 3) return@mapNotNull null
            part to TouchPlace(n[0].coerceIn(0f, 1f), n[1].coerceIn(0f, 1f), n[2].coerceIn(MIN_SCALE, MAX_SCALE))
        }.toMap()

        /**
         * The part of a window the groups go in, as its top and height: all of it sideways. Upright, what the two
         * screens stacked at the top (400 by 480) leave under them, at least two fifths of the window.
         */
        fun area(width: Int, height: Int): Pair<Int, Int> {
            if (height <= width) return 0 to height
            val top = minOf(width * 1.2f, height * 0.6f).roundToInt()
            return top to height - top
        }

        /** A group's left, top, width and height in a window's pixels, always inside it. */
        fun frame(part: TouchPart, place: TouchPlace, width: Int, height: Int, density: Float): IntArray {
            val w = (part.widthDp * place.scale * density).roundToInt()
            val h = (part.heightDp * place.scale * density).roundToInt()
            val (top, tall) = area(width, height)
            return intArrayOf(
                (place.x * width - w / 2f).roundToInt().coerceIn(0, maxOf(0, width - w)),
                (top + place.y * tall - h / 2f).roundToInt().coerceIn(0, maxOf(0, height - h)),
                w,
                h,
            )
        }
    }
}
