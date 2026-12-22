package org.calamansi.native3ds.setup

import org.calamansi.native3ds.setup.Step.ACCESS
import org.calamansi.native3ds.setup.Step.DONE
import org.calamansi.native3ds.setup.Step.FOLDERS
import org.calamansi.native3ds.setup.Step.KEYS
import org.calamansi.native3ds.setup.Step.WELCOME
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SetupStepsTest {
    @Test
    fun asksOnlyWhoIsNew() {
        assertTrue(SetupSteps.wanted(mapOf("settings_version" to 1), hasBuilds = false))
        assertTrue("closed half way", SetupSteps.wanted(mapOf("setup_step" to "FOLDERS", "dump_X" to "/r"), hasBuilds = false))
        assertFalse(SetupSteps.wanted(mapOf("setup_done" to true), hasBuilds = false))
        assertFalse("used before there was a Setup", SetupSteps.wanted(mapOf("dump_X" to "/r"), hasBuilds = false))
        assertFalse(SetupSteps.wanted(mapOf("last_played_X" to 1L), hasBuilds = false))
        assertFalse(SetupSteps.wanted(emptyMap<String, Any>(), hasBuilds = true))
    }

    @Test
    fun skipsWhatThisDeviceDoesNotNeed() {
        val all = SetupSteps.of(access = true, keys = true)
        assertEquals(listOf(WELCOME, ACCESS, FOLDERS, KEYS, DONE), all)
        val short = SetupSteps.of(access = false, keys = false)
        assertEquals(FOLDERS, SetupSteps.move(short, WELCOME, 1))
        assertEquals(DONE, SetupSteps.move(short, FOLDERS, 1))
        assertEquals("the question went away while it was open", DONE, SetupSteps.move(short, KEYS, 1))
        assertEquals(WELCOME, SetupSteps.move(short, WELCOME, -1))
        assertEquals(FOLDERS, SetupSteps.move(all, KEYS, -1))
    }
}
