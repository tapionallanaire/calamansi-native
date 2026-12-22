package org.calamansi.native3ds.screens

import org.junit.Assert.assertEquals
import org.junit.Test

class CustomLayoutTest {
    @Test
    fun aLayoutComesBackAsItWasKeptAndABrokenOneStartsOver() {
        val kept = "0,0,5000,5000;5000,0,5000,5000|1,2,3000,4000;9500,0,500,10000"
        assertEquals(kept, CustomLayout.read(kept).encode())
        assertEquals("inside the display", Box(9500, 0, 500, 10_000), CustomLayout.read("0,0,5000,5000;5000,0,5000,5000|1,2,3000,4000;9999,9999,100,20000").upright[1])
        for (broken in listOf(null, "", "1,2,3", "0,0,1,1;0,0,1,1", "a,b,c,d;0,0,1,1|0,0,1,1;0,0,1,1")) assertEquals(CustomLayout.START, CustomLayout.read(broken))
        assertEquals(CustomLayout.START, CustomLayout.read(CustomLayout.START.encode()))
    }

    @Test
    fun aScreenStaysOnTheDisplayAndKeepsItsShape() {
        val box = Box(4000, 4000, 5000, 4000)
        assertEquals(Box(5000, 0, 5000, 4000), box.moved(9000, -9000))
        assertEquals("it moves in from the edge", Box(2000, 3600, 8000, 6400), box.sized(8000, 0.8))
        assertEquals("a tall one ends at the height of the display", 5000, box.sized(9000, 2.0).width)
        assertEquals("and never gets too small to see", Box(4000, 4000, 625, 500), box.sized(0, 0.8))
        assertEquals("the top screen of a 16:9 display in the start layout", Box(0, 1190, 7143, 7619), CustomLayout.START.sideways[0].fitted(16.0 / 9 * 0.6))
        assertEquals("the narrower way round", Box(4500, 4000, 4000, 4000), box.fitted(1.0))
    }
}
