package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DumpHeaderTest {
    private fun header(magic: String, at: Int, id: Long) = ByteArray(0x120).also { h ->
        magic.toByteArray().copyInto(h, 0x100)
        for (i in 0 until 8) h[at + i] = (id ushr (8 * i)).toByte()
    }

    @Test
    fun readsNcsdAndNcchTitleIds() {
        assertEquals("000400000011C400", DumpHeader.titleId(header("NCSD", 0x108, 0x000400000011C400)))
        assertEquals("0004000000164800", DumpHeader.titleId(header("NCCH", 0x118, 0x0004000000164800)))
        assertNull(DumpHeader.titleId(ByteArray(0x120)))
    }
}
