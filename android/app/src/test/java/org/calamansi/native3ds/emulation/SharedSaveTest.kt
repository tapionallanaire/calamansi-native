package org.calamansi.native3ds.emulation

import org.calamansi.native3ds.saves.SaveUnits
import org.calamansi.native3ds.saves.SaveVault
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.settings.memoryPrefs
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

private const val TID = "000400000011C400"

class SharedSaveTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val prefs = memoryPrefs()
    private val units = SaveUnits(TID, "00000000000011C4")
    private val vault by lazy { SaveVault(tmp.newFolder("files")) }
    private val save by lazy { File(vault.user, "savedata/$TID/main") }
    private val box by lazy { File(vault.user, "extdata/00000000000011C4/box") }

    private fun put(text: String) = listOf(save, box).forEach { it.parentFile!!.mkdirs(); it.writeText(text) }
    private fun start(way: Way) = vault.lock().use { SharedSave.beforeStart(prefs, vault, units, TID, way) }

    @Test
    fun theFirstStartInTheOtherWayCanBeUndone() {
        put("native")
        assertNull(start(Way.NATIVE))
        assertFalse(vault.hasPrevious(TID))

        assertNotNull(start(Way.EMULATION))
        assertEquals("native", save.readText())
        put("emulation broke it")

        // later starts keep the copy from before the first
        assertNull(start(Way.NATIVE))
        assertNull(start(Way.EMULATION))
        vault.lock().use { vault.undo(TID) }
        assertEquals("native" to "native", save.readText() to box.readText())

        // and so can the next try after Undo, however often the game was started
        repeat(2) { assertNull(start(Way.EMULATION)) }
        put("emulation broke it again")
        assertNull(start(Way.EMULATION))
        vault.lock().use { vault.undo(TID) }
        assertEquals("native" to "native", save.readText() to box.readText())
    }

    @Test
    fun aGameThatBeganInEmulationIsCopiedBeforeNativePlay() {
        assertNull("no save to copy", start(Way.EMULATION))
        put("emulation")
        assertNotNull(start(Way.NATIVE))
        put("native")
        vault.lock().use { vault.undo(TID) }
        assertEquals("emulation", save.readText())
    }

    @Test
    fun startsWithoutASaveDoNotCount() {
        for (way in listOf(Way.NATIVE, Way.EMULATION, Way.NATIVE)) assertNull(start(way))
        put("native")
        assertNull(start(Way.NATIVE))
        assertNotNull(start(Way.EMULATION))
    }
}
