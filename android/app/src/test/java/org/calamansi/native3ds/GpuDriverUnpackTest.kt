package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class GpuDriverUnpackTest {
    @get:Rule
    val folder = TemporaryFolder()

    private fun pack(vararg files: Pair<String, String>) = File(folder.root, "driver.zip").apply {
        ZipOutputStream(outputStream()).use { zip ->
            for ((name, text) in files) {
                zip.putNextEntry(ZipEntry(name))
                zip.write(text.toByteArray())
            }
        }
    }

    @Test
    fun aPackageIsUnpackedWithItsLibrariesAndAgainWhenItChanges() {
        val root = File(folder.root, "unpacked")
        val read = { meta: String -> meta }
        val zip = pack("meta.json" to "vulkan.a.so", "lib/vulkan.a.so" to "one", "../notgsl.so" to "gsl", "readme.txt" to "x")
        val first = GpuDriverDownloader.unpack(zip, root, read)
        assertEquals("one", first.readText())
        assertEquals(setOf("vulkan.a.so", "notgsl.so"), first.parentFile!!.list()!!.toSet())
        assertEquals(first, GpuDriverDownloader.unpack(zip, root, read))

        val second = GpuDriverDownloader.unpack(pack("meta.json" to "vulkan.a.so", "vulkan.a.so" to "newer"), root, read)
        assertEquals("newer", second.readText())
        assertFalse(first.exists())

        assertThrows(IOException::class.java) { GpuDriverDownloader.unpack(pack("meta.json" to "gone.so"), root, read) }
        assertThrows(IOException::class.java) { GpuDriverDownloader.unpack(pack("meta.json" to "../a.so", "a.so" to "x"), root, read) }
        assertTrue(second.exists())
    }
}
