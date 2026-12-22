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
import java.io.IOException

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
        // on the storage before the game runs: lost in its crash, the next start would copy the broken save over the good one
        fun note(text: String) {
            if (!prefs.edit().putString(WAYS + tid, text).commit()) throw IOException("The app's settings could not be written.")
        }

        val now = hash(File(vault.user, units.save)) ?: return null.also { note(way.name) } // the way that will make the save
        // the way that made the save, then the other one and the save as it was before that. All saves from before this was noted are native play's
        val noted = prefs.getString(WAYS + tid, null)?.split(' ') ?: listOf(Way.NATIVE.name)
        val first = way.name !in noted
        // the player took the other way back with Undo, which now has the save that way made: a new try gets its copy too
        val undone = noted.size == 3 && noted[1] == way.name && noted[2] == now
        if (!first && !undone) return null
        vault.replace(units) { copy ->
            for (path in units.paths) File(vault.user, path).let { if (it.exists()) copySave(it, File(copy, path)) }
        }
        if (!first) return null
        note("${noted[0]} ${way.name} $now")
        return "This is the first start ${if (way == Way.EMULATION) "with emulation" else "in native play"}, so your save was copied. Undo under Saves on the game's page brings the copy back."
    }
}
