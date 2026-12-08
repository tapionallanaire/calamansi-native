package org.calamansi.native3ds.textures

import org.apache.commons.compress.archivers.sevenz.SevenZArchiveEntry
import org.apache.commons.compress.archivers.sevenz.SevenZMethod
import org.apache.commons.compress.archivers.sevenz.SevenZOutputFile
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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

    private fun write7z(out: File, entries: List<Pair<String, ByteArray>>) {
        SevenZOutputFile(out).use { sz ->
            sz.setContentCompression(SevenZMethod.LZMA2)
            for ((name, bytes) in entries) {
                val entry = SevenZArchiveEntry().apply {
                    this.name = name
                    this.size = bytes.size.toLong()
                }
                sz.putArchiveEntry(entry)
                sz.write(bytes)
                sz.closeArchiveEntry()
            }
        }
    }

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

    @Test
    fun extractsLzma2SevenZAndExtensionlessGameBananaSevenZ() {
        val pngA = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x11, 0x22)
        val pngB = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x33, 0x44)
        val packJson = """{"author":"Volya","options":{"use_new_hash":true}}""".toByteArray()

        // 1. Standard LZMA2 .7z with wrapper folder + zip-slip attempt
        val archive7z = File(tmp.root, "USUM_HD.7z")
        write7z(
            archive7z,
            listOf(
                "USUM_HD/00040000001B5000/pack.json" to packJson,
                "USUM_HD/00040000001B5000/ui/tex1_64x64_AABBCCDD11223344_12.png" to pngA,
                "USUM_HD/00040000001B5000/../../escape.png" to pngB,
            ),
        )
        assertEquals(TexturePackManager.ArchiveFormat.SEVEN_Z, TexturePackManager.detectArchiveFormat(archive7z))
        val dest = File(tmp.root, "data/mods/00040000001B5000/textures")
        val count = TexturePackManager.installArchivesToDir(
            archives = listOf(archive7z),
            destDir = dest,
            packName = "USUM HD",
            author = "Volya",
            preferredTitleId = "00040000001B5000",
        )
        assertEquals(1, count)
        assertArrayEquals(pngA, File(dest, "ui/tex1_64x64_AABBCCDD11223344_12.png").readBytes())
        assertTrue(File(dest, "pack.json").isFile)
        assertFalse(File(tmp.root, "data/mods/escape.png").exists())

        // 2. Extension-less .7z (e.g. GameBanana https://gamebanana.com/dl/123456) detected via magic bytes
        val extensionless = File(tmp.root, "123456")
        archive7z.copyTo(extensionless, overwrite = true)
        assertEquals(TexturePackManager.ArchiveFormat.SEVEN_Z, TexturePackManager.detectArchiveFormat(extensionless))
        val dest2 = File(tmp.root, "data/mods/00040000001B5000_gb/textures")
        assertEquals(
            1,
            TexturePackManager.installArchivesToDir(
                archives = listOf(extensionless),
                destDir = dest2,
                packName = "GB 7z",
                author = "Author",
            ),
        )

        // 3. Merging a second .7z part preserves existing files and adds new ones
        val part2 = File(tmp.root, "Part-2.7z")
        write7z(
            part2,
            listOf("00040000001B5000/world/tex1_128x128_556677889900AABB_12.png" to pngB),
        )
        val merged = TexturePackManager.installArchivesToDir(
            archives = listOf(part2),
            destDir = dest,
            packName = "USUM HD",
            author = "Volya",
            mergeIntoExisting = true,
            preferredTitleId = "00040000001B5000",
        )
        assertEquals(2, merged)
        assertArrayEquals(pngA, File(dest, "ui/tex1_64x64_AABBCCDD11223344_12.png").readBytes())
        assertArrayEquals(pngB, File(dest, "tex1_128x128_556677889900AABB_12.png").readBytes())
    }

    @Test
    fun extractsMultiVolumeSplitSevenZAndScopesMultiTitlePack() {
        val pngOr = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x01)
        val pngAs = byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x02)

        // Multi-title .7z containing both Omega Ruby & Alpha Sapphire folders
        val full = File(tmp.root, "ORAS_Combo.7z")
        write7z(
            full,
            listOf(
                "ORAS/000400000011C400/tex1_64x64_1111111111111111_12.png" to pngOr,
                "ORAS/000400000011C500/tex1_64x64_2222222222222222_12.png" to pngAs,
            ),
        )
        // Split into .7z.001 and .7z.002 volumes
        val raw = full.readBytes()
        val mid = raw.size / 2
        val vol1 = File(tmp.root, "ORAS_Split.7z.001").apply { writeBytes(raw.copyOfRange(0, mid)) }
        File(tmp.root, "ORAS_Split.7z.002").apply { writeBytes(raw.copyOfRange(mid, raw.size)) }

        assertEquals(2, TexturePackManager.resolveSevenZVolumes(vol1).size)
        assertEquals(TexturePackManager.ArchiveFormat.SEVEN_Z, TexturePackManager.detectArchiveFormat(vol1))

        val destAs = File(tmp.root, "data/mods/000400000011C500/textures")
        val countAs = TexturePackManager.installArchivesToDir(
            archives = listOf(vol1),
            destDir = destAs,
            packName = "ORAS Split",
            author = "Donel",
            preferredTitleId = "000400000011C500",
        )
        assertEquals(1, countAs)
        assertArrayEquals(pngAs, File(destAs, "tex1_64x64_2222222222222222_12.png").readBytes())
        assertFalse(File(destAs, "tex1_64x64_1111111111111111_12.png").exists())
    }
}
