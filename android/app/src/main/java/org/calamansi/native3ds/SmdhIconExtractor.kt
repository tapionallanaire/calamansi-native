package org.calamansi.native3ds

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.LibraryBridge
import java.io.File
import java.io.FileOutputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap

/**
 * Pure-Kotlin 3DS SMDH icon extractor (.3ds / .cci / .cxi / .cia).
 * Parses NCSD -> Partition 0 NCCH -> ExeFS -> "icon" (SMDH) and decodes the
 * 48x48 Morton Z-order RGB565 large icon into a crisp cached PNG on disk.
 */
object SmdhIconExtractor {
    private val memCache = ConcurrentHashMap<String, Bitmap>()

    // 3DS PICA200 8x8 tile Morton Z-order LUT (index = Morton offset -> linear x + y*8)
    private val MORTON_LUT = intArrayOf(
        0,  1,  8,  9,  2,  3, 10, 11,
        16, 17, 24, 25, 18, 19, 26, 27,
        4,  5, 12, 13,  6,  7, 14, 15,
        20, 21, 28, 29, 22, 23, 30, 31,
        32, 33, 40, 41, 34, 35, 42, 43,
        48, 49, 56, 57, 50, 51, 58, 59,
        36, 37, 44, 45, 38, 39, 46, 47,
        52, 53, 60, 61, 54, 55, 62, 63,
    )

    fun getCached(ctx: Context, titleIdHex: String): Bitmap? {
        memCache[titleIdHex]?.let { return it }
        val f = iconFile(ctx, titleIdHex)
        if (f.isFile) {
            val bmp = BitmapFactory.decodeFile(f.absolutePath)
            if (bmp != null) {
                memCache[titleIdHex] = bmp
                return bmp
            }
        }
        return null
    }

    fun extractOrLoad(ctx: Context, titleIdHex: String, dumpPath: String?): Bitmap? {
        getCached(ctx, titleIdHex)?.let { return it }
        if (dumpPath.isNullOrBlank()) return null
        val dump = File(dumpPath)
        if (!dump.isFile) return null
        val bmp = try {
            readSmdh(dump)?.let { decodeSmdhLargeIcon(it, 0x24C0) }
        } catch (_: Exception) {
            null
        } ?: (if (GameStart.emulationWorks) LibraryBridge.picture(ctx, dump) else null) ?: return null

        // Scale up cleanly with bilinear filtering to 192x192 for crisp tile covers
        val scaled = Bitmap.createBitmap(192, 192, Bitmap.Config.ARGB_8888)
        val c = Canvas(scaled)
        val p = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
        c.drawBitmap(bmp, Rect(0, 0, bmp.width, bmp.height), Rect(0, 0, 192, 192), p)
        bmp.recycle()

        try {
            val out = iconFile(ctx, titleIdHex)
            out.parentFile?.mkdirs()
            FileOutputStream(out).use { fos ->
                scaled.compress(Bitmap.CompressFormat.PNG, 95, fos)
            }
        } catch (_: Exception) {
        }
        memCache[titleIdHex] = scaled
        return scaled
    }

    private fun iconFile(ctx: Context, tid: String): File =
        File(File(ctx.filesDir, "icons"), "${tid.uppercase()}.png")

    /** Who made the game, in English, as its file says; null when the file doesn't say or can't be read. Opens the file. */
    fun publisher(dump: File): String? = try {
        readSmdh(dump)?.let(::publisher)
    } catch (_: java.io.IOException) {
        null
    }

    /** Of the 16 titles from 0x8, each of 0x200 bytes, English is the second; the maker's name is the last 0x80 of it. */
    internal fun publisher(smdh: ByteArray): String? =
        String(smdh, 0x8 + 0x200 + 0x180, 0x80, Charsets.UTF_16LE).substringBefore('\u0000').trim().ifEmpty { null }

    private fun readSmdh(romFile: File): ByteArray? {
        RandomAccessFile(romFile, "r").use { raf ->
            if (raf.length() < 0x4000) return null
            val hdr = ByteArray(0x200)
            raf.seek(0L)
            raf.readFully(hdr)

            val magic = String(hdr, 0x100, 4, Charsets.US_ASCII)
            val ncchOff: Long = when (magic) {
                "NCSD" -> {
                    val bb = ByteBuffer.wrap(hdr).order(ByteOrder.LITTLE_ENDIAN)
                    val part0Units = bb.getInt(0x120).toLong() and 0xffffffffL
                    part0Units * 0x200L
                }
                "NCCH" -> 0L
                else -> DumpHeader.cia(romFile)?.contentOffset ?: return null
            }

            if (ncchOff + 0x200 > raf.length()) return null
            val ncch = ByteArray(0x200)
            raf.seek(ncchOff)
            raf.readFully(ncch)
            if (String(ncch, 0x100, 4, Charsets.US_ASCII) != "NCCH") return null

            val ncchBb = ByteBuffer.wrap(ncch).order(ByteOrder.LITTLE_ENDIAN)
            // Flags[7] bit 2 = NoCrypto (0x04); if encrypted, ExeFS icon won't have SMDH magic
            val exefsUnits = ncchBb.getInt(0x1A0).toLong() and 0xffffffffL
            val exefsSizeUnits = ncchBb.getInt(0x1A4).toLong() and 0xffffffffL
            if (exefsUnits == 0L || exefsSizeUnits == 0L) return null

            val exefsOff = ncchOff + exefsUnits * 0x200L
            if (exefsOff + 0x200 > raf.length()) return null

            val exefsHdr = ByteArray(0x200)
            raf.seek(exefsOff)
            raf.readFully(exefsHdr)
            val exefsBb = ByteBuffer.wrap(exefsHdr).order(ByteOrder.LITTLE_ENDIAN)

            var iconRelOff = -1L
            var iconSize = 0
            for (i in 0 until 10) {
                val base = i * 16
                val rawName = String(exefsHdr, base, 8, Charsets.US_ASCII).trimEnd('\u0000')
                if (rawName == "icon") {
                    iconRelOff = exefsBb.getInt(base + 8).toLong() and 0xffffffffL
                    iconSize = exefsBb.getInt(base + 12)
                    break
                }
            }
            if (iconRelOff < 0L || iconSize < 0x36C0) return null

            val smdhOff = exefsOff + 0x200L + iconRelOff
            if (smdhOff + 0x36C0 > raf.length()) return null

            val smdh = ByteArray(0x36C0)
            raf.seek(smdhOff)
            raf.readFully(smdh)
            if (String(smdh, 0, 4, Charsets.US_ASCII) != "SMDH") return null

            return smdh
        }
    }

    private fun decodeSmdhLargeIcon(smdh: ByteArray, offset: Int): Bitmap {
        val pixels = IntArray(48 * 48)
        var pos = offset
        // 48x48 = 6x6 tiles of 8x8 RGB565 pixels in Morton order
        for (ty in 0 until 6) {
            for (tx in 0 until 6) {
                for (i in 0 until 64) {
                    val lo = smdh[pos].toInt() and 0xFF
                    val hi = smdh[pos + 1].toInt() and 0xFF
                    pos += 2
                    val rgb565 = lo or (hi shl 8)
                    val r = ((rgb565 ushr 11) and 0x1F) * 255 / 31
                    val g = ((rgb565 ushr 5) and 0x3F) * 255 / 63
                    val b = (rgb565 and 0x1F) * 255 / 31
                    val morton = MORTON_LUT[i]
                    val px = tx * 8 + (morton and 7)
                    val py = ty * 8 + (morton ushr 3)
                    pixels[py * 48 + px] = (0xFF shl 24) or (r shl 16) or (g shl 8) or b
                }
            }
        }
        return Bitmap.createBitmap(pixels, 48, 48, Bitmap.Config.ARGB_8888)
    }
}
