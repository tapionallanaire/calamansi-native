package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Test

class OneScreenTest {
    @Test
    fun cyclingGoesRoundAndRecoversFromAnUnknownValue() {
        assertEquals(90, OneScreen.next(OneScreen.SIZES, 75))
        assertEquals(50, OneScreen.next(OneScreen.SIZES, 100))
        assertEquals(50, OneScreen.next(OneScreen.SIZES, 73))
    }
}
