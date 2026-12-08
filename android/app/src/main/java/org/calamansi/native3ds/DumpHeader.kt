package org.calamansi.native3ds

import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Reads the title ID from a 3DS dump header (plaintext in both encrypted and decrypted dumps). */
object DumpHeader {
    /** NCSD (.3ds/.cci) media ID at 0x108, NCCH (.cxi) program ID at 0x118; null if neither. */
    fun titleId(f: File): String? = try {
        RandomAccessFile(f, "r").use { r ->
            val head = ByteArray(0x120)
            if (r.length() < head.size) return null
            r.readFully(head)
            titleId(head)
        }
    } catch (_: IOException) {
        null
    }

    fun titleId(head: ByteArray): String? {
        val off = when (String(head, 0x100, 4, Charsets.US_ASCII)) {
            "NCSD" -> 0x108
            "NCCH" -> 0x118
            else -> return null
        }
        val id = ByteBuffer.wrap(head, off, 8).order(ByteOrder.LITTLE_ENDIAN).long
        return "%016X".format(id)
    }
}
