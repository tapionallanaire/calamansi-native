package org.calamansi.native3ds.files

import org.apache.commons.compress.archivers.zip.ZipFile
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.textures.TexturePackManager.ArchiveFormat
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale

/**
 * What an archive from the internet may do to the device: how many files it may hold, how long and deep their names may
 * be, and how much it may unpack to. Texture packs of many gigabytes are normal, so the size is held to the free space
 * only. Archives inside an archive are opened too.
 */
object Archives {
    const val MAX_FILES = 200_000
    private const val MAX_NAME = 1024
    private const val MAX_DEPTH = 64
    private const val MAX_NESTING = 3
    private const val MAX_INNER = 256
    private const val MAX_DIRECTORY = 64L shl 20

    /** Room left for the rest of the device. */
    private const val RESERVE = 256L shl 20

    private val reserved = Regex("(con|prn|aux|nul|com[1-9]|lpt[1-9])(\\..*)?", RegexOption.IGNORE_CASE)

    /** What an install may still write, counted as it is written: the sizes an archive gives can be false. */
    class Budget(private var bytes: Long, private var files: Int = MAX_FILES) {
        fun file() {
            if (--files < 0) throw IOException("The archive holds more than $MAX_FILES files.")
        }

        fun bytes(n: Long) {
            bytes -= n
            if (bytes < 0) throw IOException("There is not enough free space to unpack the archive.")
        }

        /** Fails before anything is written when what the archive says it holds can't fit. */
        fun expect(n: Long) {
            if (n < 0 || n > bytes) {
                throw IOException("The archive unpacks to ${n / (1L shl 20)} MB, there is room for ${maxOf(0, bytes) / (1L shl 20)} MB.")
            }
        }

        companion object {
            fun of(dir: File) = Budget(dir.usableSpace - RESERVE)
        }
    }

    /** Whether a name stays in its folder and can be made in the app's own storage, which takes more than a PC's does. */
    fun ownName(segment: String): Boolean =
        segment.isNotEmpty() && segment != "." && segment != ".." && segment.toByteArray().size <= 255 &&
            segment.none { it < ' ' || it == '\\' } && !reserved.matches(segment)

    /** Whether a file or folder may be made under this name: nothing that leads elsewhere or that some storage refuses. */
    fun safeName(segment: String): Boolean =
        ownName(segment) && segment.none { it in ":*?\"<>|" } && !segment.endsWith('.') && !segment.endsWith(' ')

    fun isArchive(file: File): Boolean {
        val head = ByteArray(6)
        val n = RandomAccessFile(file, "r").use { it.read(head) }
        return n == 6 && (
            head[0] == 0x50.toByte() && head[1] == 0x4B.toByte() ||
                head[0] == 0x37.toByte() && head[1] == 0x7A.toByte() && head[2] == 0xBC.toByte()
            )
    }

    /** Refuses an archive past the limits, and gives the bytes it says it unpacks to. */
    fun check(archive: File): Long {
        var count = 0
        var bytes = 0L
        fun entry(name: String, size: Long) {
            if (++count > MAX_FILES) throw IOException("The archive holds more than $MAX_FILES files.")
            if (name.length > MAX_NAME || name.count { it == '/' || it == '\\' } > MAX_DEPTH) {
                throw IOException("The archive holds a file whose path is too long.")
            }
            if (size > 0) bytes = Math.addExact(bytes, size)
        }
        try {
            if (TexturePackManager.detectArchiveFormat(archive) == ArchiveFormat.SEVEN_Z) {
                if (sevenZDirectory(archive) > MAX_DIRECTORY) throw IOException("The archive's list of files is too large.")
                TexturePackManager.openSevenZ(archive).use { sz ->
                    sz.entries.forEach { entry(it.name.orEmpty(), if (it.isDirectory) 0 else it.size) }
                }
            } else {
                val (entries, directory) = zipDirectory(archive)
                if (entries !in 0..MAX_FILES || directory !in 0..MAX_DIRECTORY) throw IOException("The archive's list of files is too large.")
                ZipFile.builder().setFile(archive).get().use { zip ->
                    for (e in zip.entries) {
                        if (e.isUnixSymlink) throw IOException("The archive holds a link (${e.name}), which is not safe to unpack.")
                        entry(e.name, if (e.isDirectory) 0 else e.size)
                    }
                }
            }
        } catch (e: ArithmeticException) {
            throw IOException("The archive's sizes are not real.", e)
        }
        return bytes
    }

    /** The number of entries a ZIP's end record gives and the size of its directory, which is read into memory whole. */
    internal fun zipDirectory(file: File): Pair<Long, Long> = RandomAccessFile(file, "r").use { raf ->
        val tail = ByteArray(minOf(raf.length(), 65_557L).toInt())
        raf.seek(raf.length() - tail.size)
        raf.readFully(tail)
        val bb = ByteBuffer.wrap(tail).order(ByteOrder.LITTLE_ENDIAN)
        val end = (tail.size - 22 downTo 0).firstOrNull { bb.getInt(it) == 0x06054B50 }
            ?: throw IOException("The archive is damaged or was not downloaded whole.")
        val entries = bb.getShort(end + 10).toLong() and 0xFFFF
        val size = bb.getInt(end + 12).toLong() and 0xFFFFFFFFL
        if ((entries != 0xFFFFL && size != 0xFFFFFFFFL) || end < 20 || bb.getInt(end - 20) != 0x07064B50) return entries to size
        val at = bb.getLong(end - 20 + 8)
        if (at < 0 || at > raf.length() - 56) throw IOException("The archive is damaged.")
        val record = ByteArray(56)
        raf.seek(at)
        raf.readFully(record)
        val rec = ByteBuffer.wrap(record).order(ByteOrder.LITTLE_ENDIAN)
        rec.getLong(32) to rec.getLong(40)
    }

    private fun sevenZDirectory(file: File): Long = RandomAccessFile(file, "r").use { raf ->
        if (raf.length() < 32) throw IOException("The archive is damaged or was not downloaded whole.")
        raf.seek(20)
        java.lang.Long.reverseBytes(raf.readLong())
    }

    /** An archive, or one that was inside it: its files go by [prefix], the inner archive's own path, and their name. */
    class Part(private val file: File, val prefix: String, private val inner: Set<String>, val nested: Boolean) {
        fun names(): List<String> = TexturePackManager.listArchiveEntries(file).filter { it !in inner }.map { prefix + it }

        fun read(action: (name: String, input: InputStream) -> Unit) =
            TexturePackManager.forEachArchiveEntry(file) { name, input -> if (name !in inner) action(prefix + name, input) }
    }

    /**
     * [archive] and the archives in it, unpacked into [scratch], which the caller deletes. The space all of them say
     * they need is checked against [budget] first.
     */
    fun parts(archive: File, scratch: File, budget: Budget, cancelled: () -> Boolean): List<Part> {
        val found = mutableListOf<Part>()
        val pending = ArrayDeque(listOf(Triple(archive, "", 0)))
        var declared = 0L
        while (pending.isNotEmpty()) {
            val (file, prefix, depth) = pending.removeFirst()
            declared = Math.addExact(declared, check(file))
            budget.expect(declared)
            val names = TexturePackManager.listArchiveEntries(file)
            val folders = names.flatMap { name -> name.indices.filter { name[it] == '/' }.map { name.substring(0, it).lowercase(Locale.ROOT) } }.toSet()
            val inner = names.filter { name ->
                val lower = name.lowercase(Locale.ROOT)
                "__MACOSX" !in name && (lower.endsWith(".zip") || lower.endsWith(".7z") || lower.endsWith(".rar"))
            }
            // the same files beside it, unpacked already
            val (already, open) = inner.partition { it.substringBeforeLast('.').lowercase(Locale.ROOT) in folders }
            open.firstOrNull { it.endsWith(".rar", ignoreCase = true) }?.let {
                throw IOException("${it.substringAfterLast('/')} inside the archive is a .rar, which can't be opened. Unpack it and import a .zip or .7z.")
            }
            if (open.isNotEmpty() && depth == MAX_NESTING) throw IOException("The archive holds archives nested too deeply.")
            found += Part(file, prefix, inner.toSet(), depth > 0)
            if (found.size + pending.size + open.size > MAX_INNER) throw IOException("The archive holds too many archives.")
            if (open.isEmpty()) continue
            val wanted = open.toSet()
            scratch.mkdirs()
            TexturePackManager.forEachArchiveEntry(file) { name, input ->
                if (name !in wanted) return@forEachArchiveEntry
                val out = File(scratch, "${found.size}-${pending.size}.bin")
                copy(input, out, budget, cancelled)
                pending.addLast(Triple(out, "$prefix${name.replace('\\', '/').substringBeforeLast('.')}/", depth + 1))
            }
        }
        return found
    }

    fun copy(input: InputStream, out: File, budget: Budget, cancelled: () -> Boolean): Long {
        budget.file()
        val buffer = ByteArray(64 * 1024)
        var done = 0L
        out.outputStream().use { output ->
            while (true) {
                if (cancelled()) throw IOException("Cancelled")
                val n = input.read(buffer)
                if (n < 0) break
                budget.bytes(n.toLong())
                output.write(buffer, 0, n)
                done += n
            }
        }
        return done
    }
}
