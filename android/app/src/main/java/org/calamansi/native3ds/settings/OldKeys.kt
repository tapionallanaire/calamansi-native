package org.calamansi.native3ds.settings

import android.content.SharedPreferences
import org.calamansi.native3ds.AppAction
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.ScreenSettings
import org.calamansi.native3ds.content.GameKey
import org.json.JSONException
import org.json.JSONObject
import kotlin.math.abs

/** Settings kept by earlier versions of the app, moved once to where they are now. What a player chose is never dropped. */
object OldKeys {
    /** Which layout of the settings the file has. Of this device, never in the settings file. */
    const val VERSION_KEY = "settings_version"
    const val VERSION = 1

    /** Before the first read of the preferences in a process ([org.calamansi.native3ds.appPrefs]). */
    fun convert(prefs: SharedPreferences) {
        if (prefs.getInt(VERSION_KEY, 0) >= VERSION) return
        val edit = prefs.edit()
        for ((key, value) in changes(prefs.all)) {
            when (value) {
                null -> edit.remove(key)
                is Int -> edit.putInt(key, value)
                is Boolean -> edit.putBoolean(key, value)
                else -> edit.putString(key, value.toString())
            }
        }
        // in one write: either all of it is new, or the next start does it again
        edit.putInt(VERSION_KEY, VERSION).commit()
    }

    /** What changes in [stored], preferences of version 0; a null takes the key away. */
    fun changes(stored: Map<String, Any?>): Map<String, Any?> = LinkedHashMap<String, Any?>().apply {
        screens(stored)
        for ((key, value) in stored) {
            val tid = key.removePrefix("aa_")
            // Sharp and Pixels were anti-aliasing modes
            if (tid != key && GameKey.isKey(tid) && value in 3..4) {
                put(key, 0)
                put("upscaler_$tid", value as Int - 2)
            }
        }
        fastForward(stored)
        nickname(stored)
    }

    /**
     * The one-screen layout was a switch for each game, with a size and place for all. And a game that had one screen
     * setting had all of them written down: only those that are not the default were chosen.
     */
    private fun MutableMap<String, Any?>.screens(stored: Map<String, Any?>) {
        for ((key, value) in stored) {
            val tid = key.removePrefix("screens_")
            if (tid == key || value !is String) continue
            val json = parse(value) ?: continue
            for (option in ScreenSettings.ALL) if (Row.same(json.opt(option.key), option.initial)) json.remove(option.key)
            put(key, json.toString().takeIf { json.length() > 0 })
        }
        for ((key, value) in stored) {
            val tid = key.removePrefix("one_screen_")
            if (tid == key) continue
            put(key, null)
            val json = parse(this["screens_$tid"] as? String) ?: JSONObject()
            if (value == true && !json.has(ScreenSettings.LAYOUT.key)) put("screens_$tid", json.put(ScreenSettings.LAYOUT.key, "one_screen").toString())
        }
        val all = parse(stored["screens"] as? String) ?: JSONObject()
        (stored["popup_size"] as? Int)?.let { size ->
            put("popup_size", null)
            val nearest = ScreenSettings.POPUP_SIZE.values.map { it.first as Int }.minBy { abs(it - size) }
            if (!all.has(ScreenSettings.POPUP_SIZE.key)) all.put(ScreenSettings.POPUP_SIZE.key, nearest)
        }
        (stored["popup_place"] as? Int)?.let { place ->
            put("popup_place", null)
            // in the order the choices have always had
            val name = ScreenSettings.POPUP_PLACE.values.getOrNull(place)?.first
            if (name != null && !all.has(ScreenSettings.POPUP_PLACE.key)) all.put(ScreenSettings.POPUP_PLACE.key, name)
        }
        if (all.length() > 0) put("screens", all.toString())
    }

    /** The fast-forward button had a key of its own; it is one of the shortcuts, for each set of controls there is. */
    private fun MutableMap<String, Any?>.fastForward(stored: Map<String, Any?>) {
        val button = stored["fast_forward_key"] as? Int ?: return
        put("fast_forward_key", null)
        if (button == 0) return // KEYCODE_UNKNOWN: it was taken away again
        val maps = stored.filterKeys { it.startsWith("controls_map_") }.mapValues { Controls.parse(it.value as? String) } +
            ("controls_map" to (Controls.parse(stored["controls_map"] as? String) ?: Controls.thorDefaults(nintendo = false)))
        for ((key, map) in maps) {
            if (map == null || AppAction.FAST_FORWARD.target in map.values) continue
            // it came before whatever else the button did
            put(key, Controls.encode(Controls.rebound(map, AppAction.FAST_FORWARD.target, button)))
        }
    }

    /** One name for the console and for wireless play. Two that differ both stay until the player changes one. */
    private fun MutableMap<String, Any?>.nickname(stored: Map<String, Any?>) {
        val nickname = stored["wireless_nickname"] as? String ?: return
        val name = stored[PlayerOptions.NAME] as? String
        if (nickname.isNotBlank() && name != null && nickname != name) return
        put("wireless_nickname", null)
        if (nickname.isNotBlank()) put(PlayerOptions.NAME, nickname.take(PlayerOptions.MAX_NAME_LENGTH))
    }

    private fun parse(json: String?): JSONObject? = try {
        json?.let(::JSONObject)
    } catch (_: JSONException) {
        null
    }
}
