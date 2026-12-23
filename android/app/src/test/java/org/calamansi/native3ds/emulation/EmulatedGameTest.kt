package org.calamansi.native3ds.emulation

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class EmulatedGameTest {
    private fun root(path: String) = File("../..", path).readText()
    private val kotlin = root("android/app/src/main/java/org/calamansi/native3ds/emulation/EmulatedGame.kt")

    /** The native side refuses a start with a name it does not know or one that is missing. */
    @Test
    fun theStartHasTheNamesOfTheNativeSide() {
        val struct = root("crates/ctr-android/src/emulated.rs").substringAfter("struct Start {").substringBefore("\n}")
        val wanted = Regex("""(?m)^    (\w+):""").findAll(struct).map { field -> Regex("_(.)").replace(field.groupValues[1]) { it.groupValues[1].uppercase() } }.toSet()
        val given = Regex("""\.put\("(\w+)",""").findAll(kotlin.substringAfter("return nativeStart(").substringBefore(".toString()")).map { it.groupValues[1] }.toSet()
        assertEquals(wanted, given)
    }

    @Test
    fun everyCallHasItsNativeSide() {
        val native = root("crates/ctr-android/src/emulation.rs")
        for (call in Regex("""external fun (\w+)""").findAll(kotlin)) {
            val name = call.groupValues[1]
            assertTrue(name, "Java_org_calamansi_native3ds_emulation_EmulatedGame_$name(" in native)
        }
    }

    @Test
    fun aPictureStillFillsTheCamera() {
        assertEquals(listOf(1, 1, 2, 4), listOf(320 to 240, 1279 to 960, 1280 to 960, 4000 to 3000).map { (width, height) -> EmulationAsks.sample(width, height) })
        assertEquals("Starting the game… 25 %", EmulationAsks.startingText(25))
    }
}
