package org.calamansi.native3ds

import android.content.SharedPreferences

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
}
