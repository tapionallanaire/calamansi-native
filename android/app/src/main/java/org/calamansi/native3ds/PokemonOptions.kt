package org.calamansi.native3ds

import android.content.Context
import android.content.SharedPreferences
import android.view.View
import org.json.JSONObject

/**
 * The player's choices for the Gen 6 and Gen 7 Pokemon games, kept per game: native 60 fps and Start skipping
 * cutscenes. The code behind them is compiled into the game's library (`titles/<title id>/overrides`).
 */
object PokemonOptions {
    private const val PROFILE_DEFAULT = -1

    /** Hands a game's choices to the native side. Before every session: they are the process's, not the game's. */
    fun apply(prefs: SharedPreferences, titleId: String) {
        NativeBridge.nativeSetPokemonOptions(
            prefs.getInt("native60_$titleId", PROFILE_DEFAULT),
            prefs.getBoolean("start_skip_$titleId", false),
        )
    }

    /** The rows for the running game, none when its library has none of this. */
    fun rows(ctx: Context, prefs: SharedPreferences, titleId: String, stats: JSONObject?, changed: () -> Unit): List<View> {
        val native60 = native60Switch(stats) ?: return emptyList()
        val running = native60.optString("value") != "0"
        val wanted = when (prefs.getInt("native60_$titleId", PROFILE_DEFAULT)) {
            PROFILE_DEFAULT -> running
            else -> prefs.getInt("native60_$titleId", 0) != 0
        }
        val rows = mutableListOf<View>(
            CalamansiTheme.settingRow(
                ctx,
                "60 FPS",
                if (wanted == running) "Draws an in-between picture at normal game speed • more GPU load"
                else "Applies the next time the game starts",
                if (wanted) "ON" else "OFF",
            ) {
                prefs.edit().putInt("native60_$titleId", if (wanted) 0 else 1).apply()
                apply(prefs, titleId)
                changed()
            },
        )
        if (native60.optString("key") == "GEN7_NATIVE60") {
            val skip = prefs.getBoolean("start_skip_$titleId", false)
            rows += CalamansiTheme.settingRow(
                ctx,
                "Skip Cutscenes with Start",
                "Save first: a skipped story scene may leave things undone",
                if (skip) "ON" else "OFF",
            ) {
                prefs.edit().putBoolean("start_skip_$titleId", !skip).apply()
                apply(prefs, titleId)
                changed()
            }
        }
        return rows
    }

    private fun native60Switch(stats: JSONObject?): JSONObject? {
        val switches = stats?.optJSONArray("active_switches") ?: return null
        return (0 until switches.length()).mapNotNull(switches::optJSONObject)
            .firstOrNull { it.optString("key").endsWith("_NATIVE60") }
    }
}
