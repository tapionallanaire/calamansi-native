package org.calamansi.native3ds

import android.content.Context
import android.content.SharedPreferences
import android.view.ViewGroup
import org.json.JSONObject

/** The side panel's rows for the sticks, motion and on-screen controls, each stepping through its choices. */
class ControlsTab(
    private val context: Context,
    private val prefs: SharedPreferences,
    private val host: SidePanel.Host,
    private val into: ViewGroup,
    private val header: (String) -> Unit,
    private val rebuild: () -> Unit,
) {
    private val titleId = host.titleId()
    private val settings = InputSettings.load(prefs, titleId)

    /** The row that decides which games the tab's settings are for. */
    fun scope() {
        if (titleId.isBlank()) return
        val own = Controls.ownScope(prefs, titleId)
        row("Controls Apply To", "Buttons, sticks and motion", if (own) "THIS GAME" else "ALL GAMES") {
            Controls.setOwnScope(prefs, titleId, !own)
        }
    }

    fun buttons() {
        row("Swap A/B and X/Y", "Exchanges what the face buttons do", "SWAP") { Controls.swapFaceButtons(prefs, titleId) }
        row("Reset Controls", "Buttons, sticks and motion back to their defaults", "RESET") { Controls.reset(prefs, titleId) }
    }

    fun sticks() {
        header("Sticks")
        val zones = listOf(0f, 0.05f, 0.08f, 0.12f, 0.15f, 0.2f, 0.25f, 0.3f, 0.4f, 0.5f)
        step("Dead Zone", "Small movement around the centre that is ignored", zones, settings.deadZone, ::percent) {
            settings.copy(deadZone = it)
        }
        flag("Left Stick", "Moves the Circle Pad or presses the D-Pad", settings.leftStickDpad, "D-PAD", "CIRCLE PAD") {
            settings.copy(leftStickDpad = it)
        }
        val cursor = settings.rightStickCursor
        flag("Right Stick", "C-Stick, or a cursor on the touch screen that 3DS ZR taps with", cursor, "CURSOR", "C-STICK") {
            settings.copy(rightStickCursor = it)
        }
        if (cursor) {
            val speeds = listOf(0.5f, 0.75f, 1f, 1.5f, 2f, 3f, 4f, 5f)
            step("Cursor Speed", "", speeds, settings.cursorSpeed, ::times) { settings.copy(cursorSpeed = it) }
        }
    }

    fun motion() {
        header("Motion")
        val names = listOf("AUTO", "GYROSCOPE", "OFF")
        step(
            "Device Motion",
            "Auto uses the gyroscope in games tested with it, and a tilt from the accelerometer in the others",
            names.indices.toList(),
            settings.motion,
            { names[it] },
        ) { settings.copy(motion = it) }
        val strengths = listOf(0.25f, 0.5f, 0.75f, 1f, 1.25f, 1.5f, 2f, 3f, 5f)
        if (usesGyroscope()) {
            step("Gyroscope Sensitivity", "", strengths, settings.gyroSensitivity, ::times) { settings.copy(gyroSensitivity = it) }
            onOff("Invert Pitch", settings.invertPitch) { settings.copy(invertPitch = it) }
            onOff("Invert Yaw", settings.invertYaw) { settings.copy(invertYaw = it) }
            onOff("Invert Roll", settings.invertRoll) { settings.copy(invertRoll = it) }
            row("Recalibrate Gyroscope", "Then hold the handheld still for a second", "START") { host.recalibrateMotion() }
        }
        val gate = AppAction.MOTION_GATE.label
        val modes = listOf("OFF", "HELD", "ALWAYS")
        step("Tilt With Right Stick", "Held: while the \"$gate\" button is down", modes.indices.toList(), settings.stickMotion, { modes[it] }) {
            settings.copy(stickMotion = it)
        }
        if (settings.stickMotion != InputSettings.STICK_MOTION_OFF) {
            step("Tilt Strength", "", strengths, settings.stickMotionSensitivity, ::times) { settings.copy(stickMotionSensitivity = it) }
            onOff("Reverse Left/Right Tilt", settings.reverseTiltX) { settings.copy(reverseTiltX = it) }
            onOff("Reverse Up/Down Tilt", settings.reverseTiltY) { settings.copy(reverseTiltY = it) }
        }
    }

    fun touchControls() {
        header("On-Screen Controls")
        val names = listOf("AUTO", "ON", "OFF")
        val mode = prefs.getInt(TouchLayout.KEY_MODE, TouchLayout.MODE_AUTO).coerceIn(names.indices)
        row("Buttons & Sticks", "Auto shows them while no controller is connected", names[mode]) {
            prefs.edit().putInt(TouchLayout.KEY_MODE, (mode + 1) % names.size).apply()
        }
        into.addView(
            CalamansiTheme.settingRow(context, "Edit Layout", "Move, size, hide, opacity and vibration", "EDIT") {
                host.editTouchControls()
            },
        )
        val pause = prefs.getBoolean(KEY_PAUSE_BUTTON, false)
        row("Pause Button", "A button in the top right corner", if (pause) "ON" else "OFF") {
            prefs.edit().putBoolean(KEY_PAUSE_BUTTON, !pause).apply()
        }
    }

    private fun usesGyroscope(): Boolean = when (settings.motion) {
        InputSettings.MOTION_GYROSCOPE -> true
        InputSettings.MOTION_OFF -> false
        else -> profileUsesGyroscope(host.readStats())
    }

    private fun <T> step(title: String, note: String, choices: List<T>, now: T, name: (T) -> String, change: (T) -> InputSettings) {
        row(title, note, name(now)) { change(next(choices, now)).save(prefs, titleId) }
    }

    private fun flag(title: String, note: String, now: Boolean, on: String, off: String, change: (Boolean) -> InputSettings) {
        row(title, note, if (now) on else off) { change(!now).save(prefs, titleId) }
    }

    private fun onOff(title: String, now: Boolean, change: (Boolean) -> InputSettings) = flag(title, "", now, "ON", "OFF", change)

    private fun row(title: String, note: String, badge: String, change: () -> Unit) {
        into.addView(
            CalamansiTheme.settingRow(context, title, note, badge) {
                change()
                host.controlsChanged()
                rebuild()
            },
        )
    }

    companion object {
        const val KEY_PAUSE_BUTTON = "pause_button"

        /** The choice after [now], and round again; the first when [now] is none of them. */
        fun <T> next(choices: List<T>, now: T): T = choices[(choices.indexOf(now) + 1) % choices.size]

        private fun percent(value: Float) = "${Math.round(value * 100)}%"
        private fun times(value: Float) = "${if (value % 1f == 0f) value.toInt().toString() else value.toString()}×"

        /** Whether `CALAMANSI_DEVICE_MOTION` is on for the running game. */
        fun profileUsesGyroscope(stats: JSONObject?): Boolean {
            val switches = stats?.optJSONArray("active_switches") ?: return false
            return (0 until switches.length()).mapNotNull(switches::optJSONObject)
                .any { it.optString("key") == "CALAMANSI_DEVICE_MOTION" && it.optString("value") != "0" }
        }
    }
}
