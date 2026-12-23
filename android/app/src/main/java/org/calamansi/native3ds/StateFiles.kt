package org.calamansi.native3ds

import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.emulationDir
import org.calamansi.native3ds.settings.Way
import java.io.File

/**
 * One title's save states as the app shows them: slot 0 is the quick state, 1 to 9 the numbered ones.
 * The native side (`ctr_runtime::states`) writes them under the same names, and moves a picture with its state.
 */
class StateFiles(saveRoot: File, val titleId: String) {
    private val dir = File(File(saveRoot, "states"), titleId.uppercase())

    /** One saved state and the picture of the game taken with it, which may be missing. */
    data class Entry(val state: File, val picture: File) {
        val exists: Boolean get() = state.isFile
    }

    fun slot(slot: Int) = Entry(File(dir, "$slot.state"), File(dir, "$slot.jpg"))

    /** What the last quick save wrote over. */
    fun previousQuick() = Entry(File(dir, "0.previous.state"), File(dir, "0.previous.jpg"))

    /** The picture for a save that has not happened yet; the save takes it. */
    fun newPicture(slot: Int) = File(dir, "$slot.new.jpg")

    /** The state first: a picture left behind is not shown, while a state left without one still loads. */
    fun delete(slot: Int): Boolean {
        val entry = slot(slot)
        val deleted = entry.state.delete()
        if (deleted) entry.picture.delete()
        return deleted
    }

    companion object {
        /** Those of one way of playing: the other can't load them. [saveRoot] is `GameKey.dataDir`. */
        fun of(saveRoot: File, titleId: String, way: Way) = when (way) {
            Way.NATIVE -> StateFiles(saveRoot, titleId)
            Way.EMULATION -> StateFiles(emulationDir(saveRoot), GameKey.programId(titleId))
        }

        const val QUICK = 0
        val NUMBERED = 1..9
    }
}
