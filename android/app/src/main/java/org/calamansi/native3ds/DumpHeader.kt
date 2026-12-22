package org.calamansi.native3ds

import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Reads the title ID from a 3DS dump header (plaintext in both encrypted and decrypted dumps). */
object DumpHeader {
    /**
     * A CIA's title, a game's or an update's or DLC's, where its first content (a game's program) begins, and whether that
     * is [encrypted] with the console's keys.
     */
    class Cia(val titleId: String, val contentOffset: Long, val encrypted: Boolean) {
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
            val id = "%016X".format(r.readLong())
            // the first content's record comes after the TMD's header and its table of hashes
            val type = header + 0xC4 + 0x900 + 6
            r.seek(type)
            Cia(id, after(tmd, sizes.getInt(0x10)), type + 2 <= r.length() && r.readShort().toInt() and 1 != 0)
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

    /**
     * The ID of the extra data the game keeps beside its save, as 16 hex digits; "" when it has none, null when the dump
     * can't say (encrypted or unreadable). It need not follow from the title ID: every Fire Emblem Fates uses 0x1794.
     */
    fun extdataId(f: File): String? = try {
        RandomAccessFile(f, "r").use { r ->
            fun read(at: Long, size: Int) = ByteArray(size).also { r.seek(at); r.readFully(it) }
            fun le(b: ByteArray, at: Int, size: Int) = (size - 1 downTo 0).fold(0L) { v, i -> (v shl 8) or (b[at + i].toLong() and 0xFF) }
            fun magic(b: ByteArray) = String(b, 0x100, 4, Charsets.US_ASCII)
            var base = 0L
            var head = read(0, 0x200)
            if (magic(head) == "NCSD") {
                base = le(head, 0x120, 4) * 0x200
                head = read(base, 0x200)
            }
            if (magic(head) != "NCCH" || head[0x18F].toInt() and 4 == 0 || le(head, 0x180, 4) < 0x400) return null
            // The extended header's storage info: the extra data ID, what else may be opened, then the attributes.
            val storage = read(base + 0x200 + 0x230, 0x20)
            var id = le(storage, 0, 8)
            if (storage[0x1F].toInt() and 2 != 0) {
                // Six 20-bit IDs instead, other games' among them: this game's own is its title's unique ID.
                val unique = le(head, 0x118, 8) shr 8 and 0xFFFFF
                val ids = listOf(0, 0x10).flatMap { at -> listOf(0, 20, 40).map { le(storage, at, 8) shr it and 0xFFFFF } }
                id = if (unique in ids) unique else 0
            }
            if (id == 0L) "" else "%016X".format(id)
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
