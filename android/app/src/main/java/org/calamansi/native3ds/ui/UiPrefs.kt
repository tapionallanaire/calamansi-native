package org.calamansi.native3ds.ui

import android.content.Context
import java.io.File

/** What the interface remembers: the theme, Glass, motion and haptics. The names are the ones the ported Java calls. */
object UiPrefs {
    private fun of(c: Context) = c.getSharedPreferences("calamansi_ui", Context.MODE_PRIVATE)

    /** The chosen theme's key (Themes.ALL) */
    @JvmStatic fun theme(c: Context): String = of(c).getString("theme", null) ?: Themes.CALAMANSI
    @JvmStatic fun theme(c: Context, key: String) { of(c).edit().putString("theme", key).commit() }

    /** The panels of every theme with a background as clear glass (the Theme page's Glass switch); off until the player or Lens turns it on */
    @JvmStatic fun glassPanels(c: Context): Boolean = of(c).getBoolean("glass_panels", false)
    @JvmStatic fun glassPanels(c: Context, on: Boolean) { of(c).edit().putBoolean("glass_panels", on).commit() }
    @JvmStatic fun glassPanelsSet(c: Context): Boolean = of(c).contains("glass_panels")

    /** Motion: Reduced. Call Motion.refresh after a change */
    @JvmStatic fun motionReduced(c: Context): Boolean = of(c).getBoolean("motion_reduced", false)
    @JvmStatic fun motionReduced(c: Context, on: Boolean) { of(c).edit().putBoolean("motion_reduced", on).apply() }

    /** Haptics off. Call Haptics.refresh after a change */
    @JvmStatic fun hapticsOff(c: Context): Boolean = of(c).getBoolean("haptics_off", false)
    @JvmStatic fun hapticsOff(c: Context, off: Boolean) { of(c).edit().putBoolean("haptics_off", off).apply() }

    /** The games' icons, <TITLE ID>.png (SmdhIconExtractor writes them) */
    @JvmStatic fun iconsDir(c: Context): File = File(c.filesDir, "icons")

    /** The title ID of the game played last (MainActivity notes each start as last_played_<title ID>), or null */
    @JvmStatic fun latestGame(c: Context): String? =
        c.getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE).all
            .filter { it.key.startsWith("last_played_") && it.value is Long }
            .maxByOrNull { it.value as Long }?.key?.removePrefix("last_played_")?.uppercase()
}
