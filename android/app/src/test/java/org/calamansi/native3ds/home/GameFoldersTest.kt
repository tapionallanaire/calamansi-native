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
    fun whatEmulationReadIsAGameOfItsOwn() {
        val x = "0004000000055D00"
        val rows = """[
            {"path":"/r/Pokemon X (Japan).zcci","title_id":"0004000000AAAA00","name":"ポケモン","encrypted":false,"package":false,"installed":false},
            {"path":"/r/update.cia","game":false},
            {"path":"/r/home.3dsx","title_id":"0000000000000000","name":"","encrypted":false,"package":false,"installed":false},
            {"path":"/sd/00000000.app","title_id":"$x","name":"X","encrypted":false,"package":false,"installed":true}]"""
        val files = listOf("Pokemon X (Japan).zcci", "update.cia", "home.3dsx", "broken.zcxi", "pokemon x.3ds").map { File("/r/$it") }
        val found = GameFolders.merge(files, org.json.JSONArray(rows.replace("/r/", if (File.separatorChar == '/') "/r/" else "\\\\r\\\\")))
        // what the reader can't tell is looked at by its header if native play may know it, and nothing else is guessed
        assertEquals(listOf("Pokemon X (Japan).zcci", "home.3dsx", "pokemon x.3ds", "00000000.app"), found.map { File(it.path).name })
        val match = GameFolders.match(found, listOf(Known(x, listOf("pokemon", "x"))))
        assertEquals("another region's copy is no longer taken by its name", listOf("00000000.app", "pokemon x.3ds"), match.known.getValue(x).map { File(it.path).name })
        assertEquals(setOf("0004000000AAAA00", GameFolders.homebrewId("HOME.3dsx")), match.others.keys)
        assertTrue(org.calamansi.native3ds.LaunchLink.isTitleId(GameFolders.homebrewId("home.3dsx")))
    }

    @Test
    fun theLikeliestCopyIsOneThatPlaysAtOnce() {
        fun copy(name: String, encrypted: Boolean = false, packed: Boolean = false) = Found("/r/$name", 1, 0, "0004000000055D00", encrypted, told = true, packed = packed)
        val copies = listOf(copy("a.3ds", encrypted = true), copy("b.cia", packed = true), copy("c.zcci"), copy("d.cci"))
        fun names(builds: Boolean) = GameFolders.likeliest(copies, builds).joinToString("") { File(it.path).name.take(1) }
        assertEquals("bdca", names(builds = true))
        assertEquals("cdba", names(builds = false))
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
