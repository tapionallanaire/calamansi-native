package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PaceControlsTest {
    @Test
    fun togglingGoesRoundAndHoldingLastsAsLongAsThePress() {
        val ff = FastForward()
        val levels = List(4) { ff.press(); ff.release(); ff.level }
        assertEquals(listOf(2, 3, 1, 2), levels)
        ff.configure(max = 2, hold = true)
        assertEquals(1, ff.level)
        ff.press()
        assertEquals(2, ff.level)
        ff.release()
        assertEquals(1, ff.level)
        ff.configure(max = 9, hold = false)
        assertEquals(3, ff.max)
    }

    @Test
    fun slowerStopsAtTheNormalSpeed() {
        val ff = FastForward()
        ff.press()
        ff.press()
        assertEquals(listOf(2, 1, 1), List(3) { ff.slower(); ff.level })
    }

    @Test
    fun frameTimeFollowsTheSpeedAndChoicesGoRound() {
        assertEquals(16_713_680L, PaceControls.frameNs(100))
        assertEquals(8_356_840L, PaceControls.frameNs(200))
        assertEquals(4_178_420L, PaceControls.frameNs(0))
        assertEquals(30, PaceControls.next(PaceControls.FRAME_CAPS, 60))
        assertEquals(60, PaceControls.next(PaceControls.FRAME_CAPS, 20))
        assertEquals(60, PaceControls.next(PaceControls.FRAME_CAPS, 45)) // a profile's own value
    }

    @Test
    fun deviceReadingsThatMakeNoSenseAreLeftOut() {
        assertEquals(61, DeviceStatus.degrees("61200\n"))
        assertEquals(42, DeviceStatus.degrees("42"))
        assertNull(DeviceStatus.degrees("-274000"))
        assertNull(DeviceStatus.degrees("n/a"))
        assertEquals(DeviceStatus.Companion.Zone.GPU, DeviceStatus.zone("gpuss-0"))
        assertEquals(DeviceStatus.Companion.Zone.CPU, DeviceStatus.zone("cpu-1-4"))
        assertNull(DeviceStatus.zone("battery"))
        assertTrue(DeviceStatus.readsMicroamps(-450_000))
        assertFalse(DeviceStatus.readsMicroamps(450))
        assertFalse(DeviceStatus.readsMicroamps(Int.MIN_VALUE))
    }

    @Test
    fun graphTargetsThirtyForAGameThatDrawsThirty() {
        assertEquals(33_333f, PerfGraphView.targetUs(IntArray(90) { 33_400 }), 0f)
        assertEquals(16_667f, PerfGraphView.targetUs(IntArray(90) { if (it == 5) 80_000 else 16_700 }), 0f)
        assertEquals(16_667f, PerfGraphView.targetUs(IntArray(0)), 0f)
    }
}
