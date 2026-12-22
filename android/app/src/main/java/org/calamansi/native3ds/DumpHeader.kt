package org.calamansi.native3ds

import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Reads the title ID from a 3DS dump header (plaintext in both encrypted and decrypted dumps). */
object DumpHeader {
    /** A CIA's title, a game's or an update's or DLC's, and where its first content (a game's program) begins. */
    class Cia(val titleId: String, val contentOffset: Long) {
        val isGame get() = titleId.startsWith("00040000")
    }

    fun cia(f: File): Cia? = try {
        RandomAccessFile(f, "r").use { r ->
            val head = ByteArray(0x20)
            if (r.length() < 0x2020) return null
            r.readFully(head)
            val sizes = ByteBuffer.wrap(head).order(ByteOrder.LITTLE_ENDIAN)
            if (sizes.getInt(0) != 0x2020) return null
            fun after(at: Long, size: Int) = (at + (size.toLong() and 0xFFFFFFFFL) + 63) / 64 * 64
            val tmd = after(after(0x2040, sizes.getInt(0x08)), sizes.getInt(0x0C))
            if (tmd + 0x300 > r.length()) return null
            r.seek(tmd)
            // the signature before the TMD's header goes by its type
            val header = tmd + when (r.readInt() and 0xFFFF) {
                0, 3 -> 0x240
                1, 4 -> 0x140
                2, 5 -> 0x80
                else -> return null
            }
            r.seek(header + 0x4C)
            Cia("%016X".format(r.readLong()), after(tmd, sizes.getInt(0x10)))
        }
    } catch (_: IOException) {
        null
    }

    /** NCSD (.3ds/.cci) media ID at 0x108, NCCH (.cxi) program ID at 0x118, a CIA's TMD; null if none. */
    fun titleId(f: File): String? = try {
        RandomAccessFile(f, "r").use { r ->
            val head = ByteArray(0x120)
            if (r.length() < head.size) return null
            r.readFully(head)
            titleId(head) ?: cia(f)?.titleId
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
