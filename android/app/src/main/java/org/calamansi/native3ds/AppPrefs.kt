package org.calamansi.native3ds

import android.content.Context
import android.content.SharedPreferences
import org.calamansi.native3ds.settings.OldKeys

@Volatile private var converted = false

/**
 * The app's settings, as last written by either process (the launcher's or the game's). A process keeps its own copy in
 * memory and writes all of it, so whoever lives beside the other must ask here each time instead of keeping the object:
 * asking reads the file again when the other process changed it.
 *
 * For a setting of the table use [org.calamansi.native3ds.settings.SettingsStore], which knows about the values for all
 * games, the tested defaults and Docked.
 */
@Suppress("DEPRECATION") // MODE_MULTI_PROCESS: exactly that re-read, which nothing replaces for a few plain settings
fun appPrefs(context: Context): SharedPreferences =
    context.getSharedPreferences("calamansi_native_prefs", Context.MODE_MULTI_PROCESS).also {
        if (!converted) synchronized(OldKeys) {
            if (!converted) OldKeys.convert(it)
            converted = true
        }
    }
