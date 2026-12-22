package org.calamansi.native3ds

import android.content.Context
import android.content.SharedPreferences

/**
 * The app's settings, as last written by either process (the launcher's or the game's). A process keeps its own copy in
 * memory and writes all of it, so whoever lives beside the other must ask here each time instead of keeping the object:
 * asking reads the file again when the other process changed it.
 */
@Suppress("DEPRECATION") // MODE_MULTI_PROCESS: exactly that re-read, which nothing replaces for a few plain settings
fun appPrefs(context: Context): SharedPreferences =
    context.getSharedPreferences("calamansi_native_prefs", Context.MODE_MULTI_PROCESS)
