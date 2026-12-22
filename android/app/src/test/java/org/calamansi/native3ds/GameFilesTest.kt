package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException
import java.nio.file.Files

class GameFilesTest {
    @get:Rule val tmp = TemporaryFolder()
    private val tid = "000400000011C400"
    private lateinit var filesDir: File
    private lateinit var card: File
    private lateinit var files: GameFiles
    private val save get() = File(filesDir, "data/user/savedata/$tid/main")
    private val textures get() = File(filesDir, "data/mods/$tid")

    private fun put(path: File, text: String) = path.apply { parentFile!!.mkdirs(); writeText(text) }

    @Before fun fill() {
        filesDir = tmp.newFolder("files")
        card = tmp.newFolder("card")
        val cache = tmp.newFolder("cache")
        files = GameFiles(filesDir, cache)
        put(save, "save")
        put(File(filesDir, "builds/$tid/lib$tid.so"), "library")
        put(File(filesDir, "builds/$tid/.work/a.o"), "object")
        put(File(textures, "textures/a.png"), "png")
        put(File(filesDir, "llvm.part"), "part")
        put(File(cache, "texture-packs/$tid/pack.zip"), "zip")
    }

    @Test fun `saves are never listed and only listed things can be removed`() {
        val entries = files.entries()
        assertEquals(5, entries.size)
        assertFalse(entries.any { it.path.path.contains("savedata") })
        for (kind in GameFiles.Kind.entries) {
            for (path in listOf(File(filesDir, "data"), save, File(filesDir, "data/user"), filesDir)) {
                assertThrows(IOException::class.java) { files.remove(GameFiles.Entry(kind, tid, path, 1)) }
            }
        }
        entries.forEach(files::remove)
        assertEquals(emptyList<GameFiles.Entry>(), files.entries())
        assertEquals("save", save.readText())
    }

    @Test fun `removing a build leaves textures and saves`() {
        files.removeBuild(tid)
        assertFalse(File(filesDir, "builds/$tid").exists())
        assertTrue(File(textures, "textures/a.png").isFile)
        assertTrue(save.isFile)
        assertThrows(IOException::class.java) { files.removeBuild("../data") }
    }

    @Test fun `textures move to the card and back`() {
        assumeLinks()
        files.move(tid, card)
        assertTrue(GameFiles.isLink(textures))
        assertEquals("png", File(textures, "textures/a.png").readText())
        assertEquals("png", File(card, "mods/$tid/textures/a.png").readText())
        assertTrue(files.entries().single { it.kind == GameFiles.Kind.TEXTURES }.onCard)
        files.move(tid, null)
        assertFalse(GameFiles.isLink(textures))
        assertEquals("png", File(textures, "textures/a.png").readText())
        assertFalse(File(card, "mods/$tid").exists())
        assertEquals(0, File(filesDir, "storage-moves").list()!!.size)
    }

    @Test fun `a cancelled move changes nothing`() {
        assertThrows(IOException::class.java) { files.move(tid, card, cancelled = { true }) }
        assertEquals("png", File(textures, "textures/a.png").readText())
        assertEquals(0, File(card, "mods").list()!!.size)
    }

    @Test fun `a move cut short after its copy is finished later, or waits for the card`() {
        assumeLinks()
        val to = File(card, "mods/$tid")
        put(File(filesDir, "storage-moves/$tid"), "card\n${textures.path}\n${to.path}")
        files.recover() // the card is out
        assertFalse(GameFiles.isLink(textures))
        assertTrue(File(textures, "textures/a.png").isFile)
        put(File("${to.path}.part", "textures/a.png"), "png")
        files.recover()
        files.recover()
        assertTrue(GameFiles.isLink(textures))
        assertEquals("png", File(textures, "textures/a.png").readText())
        assertFalse(File(filesDir, "storage-moves/$tid").exists())
    }

    @Test fun `a move that can't be finished does not hold up another`() {
        for (id in listOf("0004000000000001", "0004000000000003")) put(File(filesDir, "storage-moves/$id"), "damaged")
        val other = "0004000000000002"
        put(File(filesDir, "data/mods/$other.part/textures/b.png"), "png")
        put(File(filesDir, "storage-moves/$other"), "home\n${card.path}/mods/$other\n${filesDir.path}/data/mods/$other")
        assertThrows(IOException::class.java) { files.recover() }
        assertEquals("png", File(filesDir, "data/mods/$other/textures/b.png").readText())
        assertFalse(File(filesDir, "storage-moves/$other").exists())
    }

    /** Windows lets only some accounts make links. */
    private fun assumeLinks() = assumeTrue(
        runCatching { Files.createSymbolicLink(File(tmp.root, "link").toPath(), card.toPath()) }.isSuccess,
    )
}
