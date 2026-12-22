package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

class BuildJobTest {
    @Test
    fun clockSaysHowLongAndHowMuchLonger() {
        assertEquals("0:05 so far", BuildJob.clock(5_400, 0))
        assertEquals("3:12 so far", BuildJob.clock(192_000, -1_000))
        assertEquals("3:12 so far, less than a minute left", BuildJob.clock(192_000, 59_000))
        assertEquals("61:00 so far, about 4 min left", BuildJob.clock(3_660_000, 250_000))
    }

    @Test
    fun leftoversOfAnyGameGoAndTheirBuildsStay() {
        val builds = Files.createTempDirectory("builds").toFile()
        try {
            for (game in listOf("A", "B")) {
                File(builds, "$game/.work/generated").mkdirs()
                File(builds, "$game/.work/generated/code.c").writeText("c")
                File(builds, "$game/code-cache").mkdirs()
                File(builds, "$game/manifest.json").writeText("{}")
            }
            BuildJob.removeLeftovers(builds)
            for (game in listOf("A", "B")) {
                assertEquals(setOf("code-cache", "manifest.json"), File(builds, game).list()!!.toSet())
            }
        } finally {
            builds.deleteRecursively()
        }
    }

    @Test
    fun aBuildThatDoesNotFitIsRefusedWithBothNumbers() {
        assertNull(BuildJob.spaceProblem(BuildJob.WORK_BYTES))
        val problem = BuildJob.spaceProblem(300_000_000)!!
        assertTrue(problem, "1.1 GB" in problem && "0.3 GB" in problem)
    }
}
