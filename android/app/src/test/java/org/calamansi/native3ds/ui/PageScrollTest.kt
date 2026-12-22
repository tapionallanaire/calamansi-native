package org.calamansi.native3ds.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class PageScrollTest {
    /** A window of 1000 with 50 above and 100 below, and a page of 3000 in it. */
    private fun from(y: Int, top: Int, bottom: Int) = y + PageScroll.delta(y, 1000, 50, 100, 3000, top, bottom)

    @Test
    fun aRowIsKeptClearOfTheBars() {
        assertEquals("already in sight", 200, from(200, 400, 500))
        assertEquals("below: its bottom comes to stand above the bar", 300, from(0, 1100, 1200))
        assertEquals("above: its top comes to stand below the bar", 350, from(800, 400, 500))
        assertEquals("the last row, with the room under it", 2150, from(1500, 2950, 3050))
        assertEquals("the first row", 0, from(500, 50, 150))
        assertEquals("taller than the window: its top", 450, from(0, 500, 2500))
    }
}
