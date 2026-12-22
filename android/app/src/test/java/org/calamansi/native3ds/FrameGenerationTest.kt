package org.calamansi.native3ds

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.IOException

class FrameGenerationTest {
    @Test
    fun fourTimesTakesTheFastModeOfThePanelsOwnSize() {
        val modes = listOf(Triple(1, 1L, 60.0f), Triple(2, 1L, 120.0f), Triple(3, 2L, 119.0f), Triple(4, 1L, 90f))
        assertEquals(2, FrameGeneration.nearestMode(modes, 1L, FrameGeneration.panelRate(4)))
        assertEquals(1, FrameGeneration.nearestMode(modes, 1L, FrameGeneration.panelRate(2)))
        assertEquals(1, FrameGeneration.nearestMode(modes.take(1), 1L, FrameGeneration.panelRate(4)))
        assertEquals(null, FrameGeneration.nearestMode(modes, 9L, 60f))
    }

    @Test
    fun aFileOverTheLimitIsRefused() {
        val bytes = ByteArray(200_000) { it.toByte() }
        val out = ByteArrayOutputStream()
        FrameGeneration.copyAtMost(bytes.inputStream(), out, bytes.size.toLong())
        assertArrayEquals(bytes, out.toByteArray())
        assertThrows(IOException::class.java) {
            FrameGeneration.copyAtMost(bytes.inputStream(), ByteArrayOutputStream(), bytes.size - 1L)
        }
    }

    @Test
    fun aCameraPictureTurnsWithTheScreen() {
        assertEquals(90, PhoneCapture.turn(sensor = 90, screen = 0, front = false))
        assertEquals(0, PhoneCapture.turn(sensor = 90, screen = 90, front = false))
        assertEquals(180, PhoneCapture.turn(sensor = 90, screen = 270, front = false))
        assertEquals(0, PhoneCapture.turn(sensor = 270, screen = 90, front = true))
    }
}
