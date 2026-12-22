package org.calamansi.native3ds

import android.content.SharedPreferences

/** How the sticks and the motion sensors act, for all games or for one ([Controls.ownScope]). */
data class InputSettings(
    val deadZone: Float = 0.12f,
    /** The left stick presses the D-pad instead of moving the Circle Pad. */
    val leftStickDpad: Boolean = false,
    /** The right stick moves a cursor over the touch screen, which 3DS ZR taps with. */
    val rightStickCursor: Boolean = false,
    val cursorSpeed: Float = 1f,
    val motion: Int = MOTION_AUTO,
    val gyroSensitivity: Float = 1f,
    val invertPitch: Boolean = false,
    val invertYaw: Boolean = false,
    val invertRoll: Boolean = false,
    val stickMotion: Int = STICK_MOTION_OFF,
    val stickMotionSensitivity: Float = 1f,
    val reverseTiltX: Boolean = false,
    val reverseTiltY: Boolean = false,
) {
    fun encode(): String = listOf(
        "dead_zone" to deadZone,
        "left_dpad" to flag(leftStickDpad),
        "right_cursor" to flag(rightStickCursor),
        "cursor_speed" to cursorSpeed,
        "motion" to motion,
        "gyro_sensitivity" to gyroSensitivity,
        "invert_pitch" to flag(invertPitch),
        "invert_yaw" to flag(invertYaw),
        "invert_roll" to flag(invertRoll),
        "stick_motion" to stickMotion,
        "stick_motion_sensitivity" to stickMotionSensitivity,
        "reverse_tilt_x" to flag(reverseTiltX),
        "reverse_tilt_y" to flag(reverseTiltY),
    ).joinToString(";") { (key, value) -> "$key=$value" }

    fun save(prefs: SharedPreferences, titleId: String) =
        prefs.edit().putString(Controls.scopedKey(prefs, titleId, KEY), encode()).apply()

    companion object {
        const val KEY = "controls_sticks"

        /** The game's profile picks between the gyroscope and the older tilt (`CALAMANSI_DEVICE_MOTION`). */
        const val MOTION_AUTO = 0
        const val MOTION_GYROSCOPE = 1
        const val MOTION_OFF = 2

        const val STICK_MOTION_OFF = 0
        const val STICK_MOTION_HELD = 1
        const val STICK_MOTION_ALWAYS = 2

        fun load(prefs: SharedPreferences, titleId: String): InputSettings =
            parse(prefs.getString(Controls.scopedKey(prefs, titleId, KEY), null))

        /** Reads what [encode] wrote; anything missing, unreadable or out of range is the default or the nearest limit. */
        fun parse(saved: String?): InputSettings {
            val values = saved.orEmpty().split(';').associate { it.substringBefore('=') to it.substringAfter('=', "") }
            val default = InputSettings()
            fun number(key: String, fallback: Float, min: Float, max: Float): Float =
                values[key]?.toFloatOrNull()?.takeIf { it.isFinite() }?.coerceIn(min, max) ?: fallback
            fun on(key: String) = values[key] == "1"
            fun choice(key: String) = values[key]?.toIntOrNull()?.takeIf { it in 0..2 } ?: 0
            return InputSettings(
                deadZone = number("dead_zone", default.deadZone, 0f, 0.9f),
                leftStickDpad = on("left_dpad"),
                rightStickCursor = on("right_cursor"),
                cursorSpeed = number("cursor_speed", default.cursorSpeed, 0.1f, 5f),
                motion = choice("motion"),
                gyroSensitivity = number("gyro_sensitivity", default.gyroSensitivity, 0f, 5f),
                invertPitch = on("invert_pitch"),
                invertYaw = on("invert_yaw"),
                invertRoll = on("invert_roll"),
                stickMotion = choice("stick_motion"),
                stickMotionSensitivity = number("stick_motion_sensitivity", default.stickMotionSensitivity, 0f, 5f),
                reverseTiltX = on("reverse_tilt_x"),
                reverseTiltY = on("reverse_tilt_y"),
            )
        }

        private fun flag(on: Boolean) = if (on) 1 else 0
    }
}
