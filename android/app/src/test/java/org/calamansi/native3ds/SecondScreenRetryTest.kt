package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SecondScreenRetryTest {
    @Test
    fun triesFiveTimesFurtherApartThenWaitsForAReset() {
        val retry = SecondScreenRetry()
        assertEquals(listOf(1000L, 2000L, 4000L, 8000L, 16000L), List(5) { retry.failed() })
        assertFalse(retry.givenUp())
        assertEquals(-1L, retry.failed())
        assertTrue(retry.givenUp())
        retry.reset()
        assertFalse(retry.givenUp())
        assertEquals(1000L, retry.failed())
    }
}
