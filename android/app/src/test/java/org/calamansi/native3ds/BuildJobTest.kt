package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BuildJobTest {
    @Test
    fun clockSaysHowLongAndHowMuchLonger() {
        assertEquals("0:05 so far", BuildJob.clock(5_400, 0))
        assertEquals("3:12 so far", BuildJob.clock(192_000, -1_000))
        assertEquals("3:12 so far, less than a minute left", BuildJob.clock(192_000, 59_000))
        assertEquals("61:00 so far, about 4 min left", BuildJob.clock(3_660_000, 250_000))
    }

    @Test
    fun aBuildThatDoesNotFitIsRefusedWithBothNumbers() {
        assertNull(BuildJob.spaceProblem(BuildJob.WORK_BYTES))
        val problem = BuildJob.spaceProblem(300_000_000)!!
        assertTrue(problem, "1.1 GB" in problem && "0.3 GB" in problem)
    }
}
