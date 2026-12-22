package org.calamansi.native3ds

import java.nio.ByteOrder
import java.nio.ByteBuffer
import java.io.File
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

    /** A CIA says in its TMD whether it is a game or its update, and where its first content is. */
    @Test
    fun readsACia() {
        val bytes = ByteBuffer.allocate(0x4000).order(ByteOrder.LITTLE_ENDIAN)
        bytes.putInt(0, 0x2020).putInt(0x08, 0xA00).putInt(0x0C, 0x350).putInt(0x10, 0xB34)
        val tmd = 0x2040 + 0xA00 + 0x380
        bytes.order(ByteOrder.BIG_ENDIAN).putInt(tmd, 0x10004).putLong(tmd + 0x140 + 0x4C, 0x0004000000030800L)
        val file = File.createTempFile("dump", ".cia")
        try {
            file.writeBytes(bytes.array())
            val cia = DumpHeader.cia(file)!!
            assertEquals("0004000000030800", DumpHeader.titleId(file))
            assertEquals((tmd + 0xB40).toLong(), cia.contentOffset)
            assertEquals(true, cia.isGame)
            assertEquals(false, cia.encrypted)
            bytes.putShort(tmd + 0x140 + 0x9C4 + 6, 1)
            file.writeBytes(bytes.array())
            assertEquals(true, DumpHeader.cia(file)!!.encrypted)
            bytes.putLong(tmd + 0x140 + 0x4C, 0x0004000E00030800L)
            file.writeBytes(bytes.array())
            assertEquals(false, DumpHeader.cia(file)!!.isGame)
        } finally {
            file.delete()
        }
    }
}
