package org.calamansi.native3ds.home

import org.calamansi.native3ds.home.GameFolders.Found
import org.calamansi.native3ds.home.GameFolders.Known
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

class GameFoldersTest {
    private fun file(path: String, id: String?, changed: Long = 0) = Found(path, 1, changed, id, false)

    @Test
    fun theHeaderDecidesAndTheNameHelps() {
        val x = "0004000000055D00"
        val oras = "000400000011C400"
        val hidden = "0004000000AAAA00"
        val match = GameFolders.match(
            listOf(
                file("/r/Pokemon X.3ds", x, 1),
                file("/r/copy.cci", x, 2),
                file("/r/Pokemon X (Japan).3ds", hidden, 9),      // another region, known by its name only
                file("/r/pokemon x and more.3ds", oras),           // another known game, whatever its name says
                file("/r/Unknown [b].3ds", "0004000000BBBB00"),
                file("/r/system.cxi", "0004001000021000"),
                file("/r/broken.3ds", null),
            ),
            listOf(Known(x, listOf("pokemon", "x")), Known(oras, listOf("omega")), Known("0004000000CCCC00", emptyList())),
        )
        assertEquals(listOf("/r/copy.cci", "/r/Pokemon X.3ds", "/r/Pokemon X (Japan).3ds"), match.known.getValue(x).map { it.path })
        assertEquals(setOf(x, oras), match.known.keys)
        assertEquals(setOf("0004000000BBBB00"), match.others.keys)
    }

    @Test
    fun looksInFoldersInsideButNotInTheAppsOwn() {
        val card = Files.createTempDirectory("card").toFile()
        try {
            for (path in listOf("ROMs/3DS/a.3ds", "ROMs/3DS/deep/b.CCI", "ROMs/3DS/deep/er/c.cxi", "ROMs/3DS/deep/er/still/d.3ds", "ROMs/3DS/.trash/e.3ds", "ROMs/3DS/notes.txt", "ROMs/3DS/f.cia", "ROMs/nds/g.3ds"))
                File(card, path).apply { parentFile!!.mkdirs(); writeBytes(ByteArray(8)) }
            val folders = GameFolders.defaults(listOf(card))
            assertEquals(listOf("3DS"), folders.map { it.name })
            // f.cia is no CIA
            assertEquals(setOf("a.3ds", "b.CCI", "c.cxi"), GameFolders.scan(folders).map { File(it.path).name }.toSet())
            assertEquals("a folder in another one gives no game twice", 4, GameFolders.scan(folders + File(card, "ROMs/3DS/deep/er")).size)
        } finally {
            card.deleteRecursively()
        }
    }

    @Test
    fun namesAGameByItsFile() {
        assertEquals("Super Game 3D", GameFolders.nameOf("/r/0123 - Super_Game 3D (Europe) (En,Fr) [b].3ds"))
        assertEquals("[x]", GameFolders.nameOf("/r/[x].cia"))
    }

    @Test
    fun pathsOfWhatWasPicked() {
        assertEquals(File("/storage/emulated/0/Roms/3ds"), Picks.pathOf("primary:Roms/3ds"))
        assertEquals(File("/storage/1A2B-3C4D/a:b.3ds"), Picks.pathOf("1A2B-3C4D:a:b.3ds"))
        assertEquals(File("/storage/emulated/0/Download/a.3ds"), Picks.pathOf("raw:/storage/emulated/0/Download/a.3ds"))
        assertNull(Picks.pathOf("msf:42"))
        assertNull(Picks.pathOf("42"))
    }

    @Test
    fun knowsAKeysFile() {
        assertTrue(Keys.areKeys("# mine\nslot0x2CKeyX=" + "0".repeat(32)))
        assertTrue(!Keys.areKeys("slot0x2CKeyX=12"))
        assertTrue(!Keys.areKeys("<html>"))
    }
}
