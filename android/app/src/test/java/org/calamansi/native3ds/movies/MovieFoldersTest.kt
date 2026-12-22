package org.calamansi.native3ds.movies

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException

class MovieFoldersTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private fun File.withMovies(text: String) {
        mkdirs()
        File(this, "movies.json").writeText(text)
    }

    private fun MovieFolders.index() = File(movies, "movies.json").readText()

    @Test
    fun newMoviesReplaceTheOldAndLeaveNothingBehind() {
        val folders = MovieFolders(tmp.root)
        folders.staging.withMovies("first")
        folders.replace()
        assertEquals("first", folders.index())
        folders.staging.withMovies("second")
        folders.replace()
        assertEquals("second", folders.index())
        assertEquals(listOf("movies"), tmp.root.list()!!.toList())
        folders.remove()
        assertFalse(folders.installed())
    }

    @Test
    fun anUnfinishedImportLeavesTheOldMovies() {
        val folders = MovieFolders(tmp.root)
        folders.movies.withMovies("old")
        folders.staging.mkdirs()
        assertThrows(IOException::class.java) { folders.replace() }
        assertEquals("old", folders.index())
    }

    @Test
    fun aReplacementCutShortIsUndoneOrFinished() {
        val folders = MovieFolders(tmp.root)
        val parked = File(tmp.root, "movies.old")
        // killed with the old movies parked and the new not in yet
        parked.withMovies("old")
        folders.recover()
        assertEquals("old", folders.index())
        assertFalse(parked.exists())
        // killed with the new in and the old not removed yet
        parked.withMovies("older")
        folders.recover()
        assertEquals("old", folders.index())
        assertFalse(parked.exists())
        assertTrue(folders.installed())
    }

    @Test
    fun aFinishedImportIsPutInLaterAndAKilledOneCleared() {
        val folders = MovieFolders(tmp.root)
        folders.movies.withMovies("old")
        // ended while a game was running
        folders.staging.withMovies("new")
        folders.settle()
        assertEquals("new", folders.index())
        // killed before movies.json, which is written last
        folders.staging.mkdirs()
        File(folders.staging, "s01.h264").writeText("half")
        folders.settle()
        assertEquals("new", folders.index())
        assertEquals(listOf("movies"), tmp.root.list()!!.toList())
        // removed movies don't come back
        folders.staging.withMovies("newer")
        folders.remove()
        folders.settle()
        assertFalse(folders.installed())
    }
}
