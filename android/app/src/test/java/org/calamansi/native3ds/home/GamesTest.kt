package org.calamansi.native3ds.home

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class GamesTest {
    private val games = listOf(
        Game("A", "Zelda", isBuilt = true, lastPlayedMs = 5, libBytes = 10),
        Game("B", "Pokémon Y", isBuilt = true, lastPlayedMs = 9, dumpBytes = 90),
        Game("C", "Mario", dumpBytes = 50),
        Game("D", "Kirby"),
        Game("E", "Animal", profile = false),
    )

    private fun names(shelf: Shelf, tab: Tab, sort: String = "played", find: String = "") = shelf.shown(tab, sort, find).joinToString("") { it.tid }

    @Test
    fun aTabShowsOnlyWhenItHoldsAGame() {
        val shelf = Shelf(games, setOf("C"), "C")
        assertEquals(listOf(Tab.ALL to 5, Tab.BUILDING to 1, Tab.READY to 2, Tab.NOT_BUILT to 1, Tab.EMULATION to 1), shelf.tabs)
        assertEquals("C", names(shelf, Tab.BUILDING))
        // the build is done: its tab goes, and who stood on it sees all games
        val done = Shelf(games.map { if (it.tid == "C") it.copy(isBuilt = true) else it }, emptySet(), null)
        assertEquals(Tab.ALL, done.tab(Tab.BUILDING))
        assertEquals(5, done.shown(Tab.BUILDING, "played", "").size)
        val emulated = Shelf(games, emptySet(), null, setOf("A", "C", "E"))
        assertEquals(listOf(Tab.ALL to 5, Tab.READY to 1, Tab.NOT_BUILT to 1, Tab.EMULATION to 3), emulated.tabs)
        assertTrue("one state needs no tabs", Shelf(games.take(2), emptySet(), null).tabs.isEmpty())
    }

    @Test
    fun theShouldersGoRoundTheTabs() {
        val shelf = Shelf(games, emptySet(), null)
        assertEquals(listOf(Tab.READY, Tab.NOT_BUILT, Tab.EMULATION, Tab.ALL), generateSequence(shelf.step(Tab.ALL, 1)) { shelf.step(it, 1) }.take(4).toList())
        assertEquals(Tab.EMULATION, shelf.step(Tab.ALL, -1))
        assertEquals(Tab.ALL, Shelf(emptyList(), emptySet(), null).step(Tab.ALL, 1))
    }

    @Test
    fun orders() {
        assertEquals("CBADE", names(Shelf(games, setOf("C"), "C"), Tab.ALL))
        // built by an older version: still before the games never played
        assertEquals("BADCE", names(Shelf(games.map { if (it.tid == "D") it.copy(outdated = "old", lastPlayedMs = 3) else it }, emptySet(), null), Tab.ALL))
        assertEquals("EDCBA", names(Shelf(games, emptySet(), null), Tab.ALL, "name"))
        assertEquals("BCAED", names(Shelf(games, emptySet(), null), Tab.ALL, "size"))
    }

    @Test
    fun findsWithoutCaseAndAccents() {
        val shelf = Shelf(games, emptySet(), null)
        assertEquals("B", names(shelf, Tab.ALL, find = "y pokemon "))
        assertEquals("", names(shelf, Tab.READY, find = "mario"))
    }

    @Test
    fun onlyTheKeysOpenAnEncryptedGame() {
        assertTrue(Game("A", "x", dumpPath = "/a.3ds", encrypted = true).locked)
        assertTrue(!Game("A", "x", dumpPath = "/a.CIA", encrypted = true).locked)
        assertTrue("nothing builds it", Game("A", "x", dumpPath = "/a.cia", encrypted = true, profile = false).locked)
        assertTrue(!Game("A", "x", dumpPath = "/a.3ds", encrypted = true, isBuilt = true).locked)
    }
}
