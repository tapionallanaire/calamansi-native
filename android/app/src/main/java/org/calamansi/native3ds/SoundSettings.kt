package org.calamansi.native3ds

import android.content.SharedPreferences

/** Volume, mute and low-latency output, the same for every game and changed while one runs. */
object SoundSettings {
    /** Sends the saved choices to the running game. */
    fun apply(prefs: SharedPreferences) {
        val volume = if (prefs.getBoolean("audio_muted", false)) 0 else prefs.getInt("audio_volume", 100).coerceIn(0, 100)
        NativeBridge.nativeSetSound(volume, prefs.getBoolean("audio_low_latency", false))
    }
}
