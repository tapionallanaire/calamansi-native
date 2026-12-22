package org.calamansi.native3ds.emulation

import android.content.Context
import android.content.SharedPreferences
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.saves.SaveTransfer
import org.calamansi.native3ds.saves.SaveUnits
import org.calamansi.native3ds.saves.SaveVault
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.sync.copySave
import org.calamansi.native3ds.sync.hash
import java.io.File

/**
 * Both ways of playing keep a game's save in the same files, each with code of its own. So the save is copied before the
 * first start in a way it was not played in yet, and Undo on the game's Saves page brings the copy back.
 */
object SharedSave {
    private const val WAYS = "ways_"

    /**
     * Before a game starts [way], for the holder of the lock `SaveTransfer.openForGame` took. Returns what to tell the
     * player, null for nothing. When it throws, the save is untouched and must not be opened that way.
     */
    fun beforeStart(context: Context, tid: String, way: Way): String? =
        beforeStart(appPrefs(context), SaveTransfer.vault(context, tid), SaveTransfer.units(context, tid), tid, way)

    internal fun beforeStart(prefs: SharedPreferences, vault: SaveVault, units: SaveUnits, tid: String, way: Way): String? {
        val hasSave = hash(File(vault.user, units.save)) != null
        // saves from before this was noted were all made in native play
        val played = prefs.getString(WAYS + tid, null)?.split(' ') ?: if (hasSave) listOf(Way.NATIVE.name) else emptyList()
        if (way.name in played) return null
        if (hasSave) vault.replace(units) { copy ->
            for (path in units.paths) File(vault.user, path).let { if (it.exists()) copySave(it, File(copy, path)) }
        }
        prefs.edit().putString(WAYS + tid, (played + way.name).joinToString(" ")).apply()
        if (!hasSave) return null
        return "This is the first start ${if (way == Way.EMULATION) "with emulation" else "in native play"}, so your save was copied. Undo under Saves on the game's page brings the copy back."
    }
}
