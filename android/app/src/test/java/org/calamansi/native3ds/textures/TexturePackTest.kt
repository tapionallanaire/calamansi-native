package org.calamansi.native3ds.textures

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class TexturePackTest {
    @get:Rule
    val tmp = TemporaryFolder()

    @Test
    fun knownCatalogCoversFlagshipPokemonAndThorTitles() {
        val orPacks = KnownTexturePacks.packsFor("000400000011C400")
        assertTrue(orPacks.size >= 4)
        assertTrue(orPacks.any { it.id == "oras-faithful-types" && it.gbModId == 635123L })
        assertTrue(orPacks.any { it.id == "oras-hd-poketex" && it.urls.size == 2 })

        val usPacks = KnownTexturePacks.packsFor("00040000001b5000")
        assertTrue(usPacks.size >= 3)
        assertEquals(6192L, KnownTexturePacks.gbGameIdFor("00040000001B5000"))

        val albwPacks = KnownTexturePacks.packsFor("00040000000EC300")
        assertTrue(albwPacks.any { it.id == "albw-henriko-4k" })
    }

    @Test
    fun packRootReRootsWrapperDirsAndBlocksZipSlip() {
        val entries = listOf(
            "ORAS_Pack/000400000011C400/pack.json",
            "ORAS_Pack/000400000011C400/ui/tex1_64x64_ABCDEF0123456789_12.png",
            "__MACOSX/ORAS_Pack/._pack.json",
        )
        val root = TexturePackManager.packRoot(entries)
        assertEquals("ORAS_Pack/000400000011C400/", root)
        assertEquals(
            "ui/tex1_64x64_ABCDEF0123456789_12.png",
            TexturePackManager.relativeTarget("ORAS_Pack/000400000011C400/ui/tex1_64x64_ABCDEF0123456789_12.png", root!!),
        )
        assertNull(TexturePackManager.relativeTarget("ORAS_Pack/000400000011C400/../../evil.png", root))
        assertNull(TexturePackManager.relativeTarget("/abs/path.png", root))
        assertNull(TexturePackManager.relativeTarget("__MACOSX/ORAS_Pack/._pack.json", root))
    }

    @Test
    fun extractsZipArchiveIntoZakuroModsTextureFolder() {
        val zipFile = File(tmp.root, "sample_pack.zip")
        ZipOutputStream(zipFile.outputStream()).use { zos ->
            zos.putNextEntry(ZipEntry("Wrapper/000400000011C400/pack.json"))
            zos.write("""{"author":"MetalTxus","options":{"use_new_hash":true,"flip_png_files":true,"skip_mipmap":false}}""".toByteArray())
            zos.closeEntry()

            zos.putNextEntry(ZipEntry("Wrapper/000400000011C400/icons/tex1_64x64_543624189C94B105_12.png"))
            zos.write(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47))
            zos.closeEntry()
        }

        val dest = File(tmp.root, "data/mods/000400000011C400/textures")
        val pngCount = TexturePackManager.installArchivesToDir(
            archives = listOf(zipFile),
            destDir = dest,
            packName = "Sample Pack",
            author = "MetalTxus",
        )
        assertEquals(1, pngCount)
        assertTrue(File(dest, "pack.json").isFile)
        assertTrue(File(dest, "icons/tex1_64x64_543624189C94B105_12.png").isFile)

        // Verify Title ID auto-detection (filename & nested path)
        assertEquals("000400000011C400", TexturePackManager.detectTitleId("pack.zip", listOf("Wrapper/000400000011c400/pack.json")))
        assertEquals("00040000001B5000", TexturePackManager.detectTitleId("00040000001b5000_HD.zip", emptyList()))

        // Verify merging a second ZIP part preserves existing files and adds new ones
        val zipPart2 = File(tmp.root, "sample_pack_part2.zip")
        ZipOutputStream(zipPart2.outputStream()).use { zos ->
            zos.putNextEntry(ZipEntry("Part2/world/tex1_128x128_1122334455667788_12.png"))
            zos.write(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47))
            zos.closeEntry()
        }
        val mergedCount = TexturePackManager.installArchivesToDir(
            archives = listOf(zipPart2),
            destDir = dest,
            packName = "Sample Pack",
            author = "MetalTxus",
            mergeIntoExisting = true,
        )
        assertEquals(2, mergedCount)
        assertTrue(File(dest, "icons/tex1_64x64_543624189C94B105_12.png").isFile)
        assertTrue(File(dest, "tex1_128x128_1122334455667788_12.png").isFile)
    }
}
