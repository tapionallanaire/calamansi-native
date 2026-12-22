package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ShaderWarmupTest {
    @Test
    fun onlyAPressBegunAfterTheStartSkips() {
        val skip = FreshPress()
        assertEquals(listOf(false, false, false, true), listOf(true, true, false, true).map(skip::poll))
    }

    @Test
    fun aDriverLibraryIsAnArm64SharedObject() {
        val header = ByteArray(20)
        byteArrayOf(0x7f, 'E'.code.toByte(), 'L'.code.toByte(), 'F'.code.toByte(), 2, 1).copyInto(header)
        header[16] = 3
        header[18] = 183.toByte()
        assertTrue(isArm64Library(header))
        assertFalse(isArm64Library(header.copyOf().also { it[18] = 62 }))
        assertFalse(isArm64Library(header.copyOf(6)))
    }
}
