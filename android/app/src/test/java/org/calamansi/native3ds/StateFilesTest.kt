package org.calamansi.native3ds

import org.calamansi.native3ds.settings.Way
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class StateFilesTest {
    /** A moment of one way must never show up in the other, also for a ROM hack, which has a folder of its own. */
    @Test
    fun eachWayHasItsOwn() {
        val tid = "0004000000123400"
        val (native, emulation) = Way.entries.map { StateFiles.of(temp.root, tid, it) }
        for ((files, other) in listOf(native to emulation, emulation to native)) {
            val state = files.slot(1).state
            state.parentFile!!.mkdirs()
            state.writeText("x")
            assertTrue(files.slot(1).exists && !other.slot(1).exists)
            assertTrue(files.delete(1))
        }
    }

    @get:Rule val temp = TemporaryFolder()

    /** The names `ctr_runtime::states` writes; its tests hold the same ones. */
    @Test
    fun slotsAreTheFilesTheNativeSideWrites() {
        val files = StateFiles(temp.root, "00040000001b5100")
        val dir = File(temp.root, "states/00040000001B5100")
        assertEquals(StateFiles.Entry(File(dir, "0.state"), File(dir, "0.jpg")), files.slot(StateFiles.QUICK))
        assertEquals(StateFiles.Entry(File(dir, "0.previous.state"), File(dir, "0.previous.jpg")), files.previousQuick())
        assertEquals(File(dir, "7.new.jpg"), files.newPicture(7))
    }

    @Test
    fun deletingASlotTakesItsPictureAndNoOther() {
        val files = StateFiles(temp.root, "00040000001B5100")
        for (slot in 1..2) {
            files.slot(slot).state.apply { parentFile?.mkdirs() }.writeText("state")
            files.slot(slot).picture.writeText("picture")
        }
        assertTrue(files.delete(1))
        assertFalse(files.slot(1).exists || files.slot(1).picture.exists())
        assertTrue(files.slot(2).exists && files.slot(2).picture.exists())
        assertFalse(files.delete(1))
    }
}
