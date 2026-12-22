package org.calamansi.native3ds

import android.app.Activity
import android.content.SharedPreferences
import android.view.Gravity
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.TextView

/** Volume, mute and low-latency output, the same for every game and changed while one runs. */
object SoundSettings {
    private const val VOLUME = "audio_volume"
    private const val MUTED = "audio_muted"
    private const val LOW_LATENCY = "audio_low_latency"
    private const val STEP = 10

    private fun volume(prefs: SharedPreferences) = prefs.getInt(VOLUME, 100).coerceIn(0, 100)

    /** Sends the saved choices to the running game. */
    fun apply(prefs: SharedPreferences) {
        val volume = if (prefs.getBoolean(MUTED, false)) 0 else volume(prefs)
        NativeBridge.nativeSetSound(volume, prefs.getBoolean(LOW_LATENCY, false))
    }

    /** Adds the side panel's rows; [rebuild] redraws them after a switch. */
    fun addRows(act: Activity, prefs: SharedPreferences, into: LinearLayout, rebuild: () -> Unit) {
        into.addView(volumeRow(act, prefs))
        fun switchRow(key: String, title: String, note: String) {
            val on = prefs.getBoolean(key, false)
            into.addView(
                CalamansiTheme.settingRow(act, title, note, if (on) "ON" else "OFF") {
                    prefs.edit().putBoolean(key, !on).apply()
                    apply(prefs)
                    rebuild()
                },
            )
        }
        switchRow(MUTED, "Mute", "Silences the game and keeps the volume")
        switchRow(LOW_LATENCY, "Low-Latency Output", "Shortens the sound delay; may crackle when a game runs slow")
    }

    private fun volumeRow(act: Activity, prefs: SharedPreferences): LinearLayout {
        val row = CalamansiTheme.settingRow(act, "Volume", "Applies to every game")
        val value = TextView(act).apply {
            text = "${volume(prefs)}%"
            setTextColor(CalamansiTheme.LIME_BRIGHT)
            textSize = 14f
            gravity = Gravity.CENTER
            minWidth = CalamansiTheme.dp(act, 52)
        }
        fun button(label: String, description: String, change: Int) = CalamansiTheme.pillButton(
            act,
            label,
            CalamansiTheme.SURFACE_PRESSED,
            CalamansiTheme.TEXT_PRIMARY,
            CalamansiTheme.STROKE,
            10,
        ) {
            val next = (volume(prefs) + change).coerceIn(0, 100)
            prefs.edit().putInt(VOLUME, next).apply()
            value.text = "$next%"
            apply(prefs)
        }.apply {
            contentDescription = description
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        row.addView(button("−", "Quieter", -STEP))
        row.addView(value)
        row.addView(button("+", "Louder", STEP))
        return row
    }
}
