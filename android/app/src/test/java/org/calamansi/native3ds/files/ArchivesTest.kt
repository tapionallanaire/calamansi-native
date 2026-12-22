package org.calamansi.native3ds.files

import org.calamansi.native3ds.textures.PackMerge
import org.calamansi.native3ds.textures.TexturePackManager
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class ArchivesTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private fun zipped(vararg files: Pair<String, ByteArray>) = ByteArrayOutputStream().also { bytes ->
        ZipOutputStream(bytes).use { out ->
            for ((name, data) in files) {
                out.putNextEntry(ZipEntry(name))
                out.write(data)
            }
        }
    }.toByteArray()

    private fun file(name: String, bytes: ByteArray) = File(tmp.root, name).apply { writeBytes(bytes) }
    private fun tex(hash: Int, size: Int = 64) = "tex1_${size}x${size}_%016X_12.png".format(hash)
    private fun text(s: String) = s.toByteArray()

    @Test
    fun namesThatLeadAwayOrThatStorageRefusesAreNotSafe() {
        for (bad in listOf("", ".", "..", "a:b", "nul", "COM1.png", "a\u0000", "a.", "x".repeat(256))) assertFalse(bad, Archives.safeName(bad))
        for (good in listOf("a.png", "console.png", "Pokémon", ".hidden")) assertTrue(good, Archives.safeName(good))
    }

    @Test
    fun anArchiveIsHeldToTheSpaceThereIs() {
        val big = file("big.zip", zipped("a.bin" to ByteArray(5000)))
        val scratch = File(tmp.root, "scratch")
        assertThrows(IOException::class.java) { Archives.parts(big, scratch, Archives.Budget(4999), { false }) }
        assertEquals(1, Archives.parts(big, scratch, Archives.Budget(5000), { false }).size)
        // and to what it really writes, whatever it says
        val out = File(tmp.root, "out")
        assertThrows(IOException::class.java) { Archives.copy(ByteArray(100).inputStream(), out, Archives.Budget(99), { false }) }
        assertThrows(IOException::class.java) { Archives.copy(ByteArray(1).inputStream(), out, Archives.Budget(99, 0), { false }) }
    }

    @Test
    fun aDirectoryTooLargeToReadIsRefused() {
        val bytes = zipped("a.bin" to ByteArray(1))
        val bb = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        bb.putInt(bytes.size - 22 + 12, 0x7FFFFFFF)
        assertThrows(IOException::class.java) { Archives.check(file("directory.zip", bytes)) }
        assertThrows(IOException::class.java) { Archives.check(file("cut.zip", bytes.copyOf(40))) }
    }

    @Test
    fun archivesInsideAreOpenedToADepth() {
        val inner = zipped("sub/${tex(1)}" to text("in"), "pack.json" to text("{}"))
        val outer = file("outer.zip", zipped("Part 1.zip" to inner, "Part 2.zip" to zipped(tex(2) to text("two")), "read.txt" to text("")))
        val pack = File(tmp.root, "mods/textures")
        assertEquals(2, TexturePackManager.installArchivesToDir(listOf(outer), pack, "p", "a"))
        assertEquals("in", File(pack, "sub/${tex(1)}").readText())
        assertEquals(listOf("textures"), pack.parentFile!!.list()!!.toList())

        var deep = zipped(tex(1) to text("x"))
        repeat(4) { deep = zipped("a$it.zip" to deep) }
        assertThrows(IOException::class.java) { TexturePackManager.installArchivesToDir(listOf(file("deep.zip", deep)), pack, "p", "a") }
        assertThrows(IOException::class.java) { TexturePackManager.installArchivesToDir(listOf(file("r.zip", zipped("a.rar" to text("x")))), pack, "p", "a") }
        assertEquals("in", File(pack, "sub/${tex(1)}").readText())
    }

    @Test
    fun addingMatchesByHashAndAsksOnce() {
        val pack = File(tmp.root, "mods/textures")
        TexturePackManager.installArchivesToDir(listOf(file("a.zip", zipped("pack.json" to text("{}"), "ui/${tex(1)}" to text("old"), "ui/${tex(3)}" to text("3")))), pack, "p", "a")
        val more = file("b.zip", zipped("other/${tex(1, 128)}" to text("new"), "other/${tex(2)}" to text("2")))
        fun add(answer: Boolean?) = TexturePackManager.installArchivesToDir(listOf(more), pack, "p", "a", mergeIntoExisting = true, overwrite = {
            assertEquals(1, it)
            answer
        })
        assertThrows(IOException::class.java) { add(null) }
        assertFalse(File(pack, tex(2)).exists())
        assertEquals(3, add(false))
        assertEquals("old", File(pack, "ui/${tex(1)}").readText())
        File(pack, tex(2)).delete()
        assertEquals(3, add(true))
        assertFalse(File(pack, "ui/${tex(1)}").exists())
        assertEquals("new", File(pack, tex(1, 128)).readText())
        assertEquals("3", File(pack, "ui/${tex(3)}").readText())
    }

    @Test
    fun aPictureIsKnownByWhatTheRuntimeReads() {
        val key = PackMerge.key("a/tex1_64x64_00000000000000AB_13.png")
        for (same in listOf("tex1_128x128_ab_12.png", "b/tex1_64x64_0xAB_13_mip0.png")) assertEquals(key, PackMerge.key(same))
        for (other in listOf("tex1_64x64_AC_13.png", "tex1_64x64_AB.png", "a/ab.png")) assertFalse(key == PackMerge.key(other))
    }

    /** Folders such as "Misc." are fine on the device, and one with a name now refused may be in an older pack. */
    @Test
    fun namesOnlyAPcRefusesAreKept() {
        val pack = File(tmp.root, "mods/textures")
        assertEquals("Misc./a.png", TexturePackManager.relativeTarget("Misc./a.png", ""))
        val beside = pack.parentFile!!
        pack.mkdirs()
        File(pack, "aux.x.png").writeText("old")
        File(beside, ".textures.staging").mkdirs()
        File(beside, ".textures.adding").writeText("-aux.x.png\nend")
        assertTrue(PackMerge.unfinished(pack))
        PackMerge.recover(pack)
        assertFalse(File(pack, "aux.x.png").exists() || PackMerge.unfinished(pack))

        // a removed pack doesn't come back from what an install left
        File(beside, ".textures.staging").mkdirs()
        File(beside, ".textures.staging/b.png").writeText("b")
        File(beside, ".textures.adding").writeText("+b.png\nend")
        pack.deleteRecursively()
        PackMerge.forget(pack)
        PackMerge.recover(pack)
        assertFalse(pack.exists())
    }

    @Test
    fun aKillLeavesAWholePack() {
        val pack = File(tmp.root, "mods/textures")
        val beside = pack.parentFile!!
        // between the two renames of a replacement
        File(beside, ".textures.old").mkdirs()
        File(beside, ".textures.old/a.png").writeText("a")
        PackMerge.recover(pack)
        assertEquals("a", File(pack, "a.png").readText())

        // in the middle of an addition: a.png is moved out, its new one and b.png are still to come
        File(beside, ".textures.old").mkdirs()
        File(pack, "a.png").renameTo(File(beside, ".textures.old/a.png"))
        File(beside, ".textures.staging").mkdirs()
        File(beside, ".textures.staging/a.png").writeText("new")
        File(beside, ".textures.staging/b.png").writeText("b")
        File(beside, ".textures.adding").writeText("-a.png\n+a.png\n+b.png\nend")
        PackMerge.recover(pack)
        assertEquals("new", File(pack, "a.png").readText())
        assertEquals("b", File(pack, "b.png").readText())
        assertEquals(listOf("textures"), beside.list()!!.toList())
    }
}
