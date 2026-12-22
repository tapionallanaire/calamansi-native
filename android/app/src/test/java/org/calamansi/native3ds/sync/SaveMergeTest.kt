package org.calamansi.native3ds.sync

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class SaveMergeTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private class MemState : SyncState {
        val bases = mutableMapOf<String, String>()
        val states = mutableMapOf<String, String>()
        override fun hash(unit: String, side: String, file: File): String? = org.calamansi.native3ds.sync.hash(file)
        override fun base(unit: String): String? = bases[unit]
        override fun synced(unit: String, hash: String, state: String) {
            bases[unit] = hash
            states[unit] = state
        }
        override fun conflict(unit: String) {
            states[unit] = "conflict"
        }
    }

    @Test
    fun decideFollowsThreeWayNoDeleteRules() {
        assertEquals(Action.NONE, decide("a", "a", "a"))
        assertEquals(Action.NONE, decide(null, null, null))
        // Deletions never propagate: missing side is filled from present side
        assertEquals(Action.PUSH, decide("a", null, "a"))
        assertEquals(Action.PULL, decide(null, "b", "b"))
        // Only one side changed since base
        assertEquals(Action.PULL, decide("base", "remote2", "base"))
        assertEquals(Action.PUSH, decide("local2", "base", "base"))
        // Both sides changed since base -> conflict
        assertEquals(Action.CONFLICT, decide("local2", "remote2", "base"))
    }

    @Test
    fun reconcilesZakuroAndCalamansiThreeDsLayout() {
        val saveDataRoot = tmp.newFolder("savedata")
        val remoteRoot = tmp.newFolder("calamansi-saves", "3ds")
        val backups = tmp.newFolder("backups")
        val state = MemState()

        // 1. Local Pokemon Omega Ruby save (Zakuro layout: savedata/000400000011C400/main)
        val localOr = File(saveDataRoot, "000400000011C400").apply { mkdirs() }
        File(localOr, "main").writeBytes("omega-ruby-save-v1".toByteArray())

        // 2. Remote Pokemon Alpha Sapphire save from Calamansi (Azahar layout: 3ds/00040000/0011c500/00000001/main)
        //    plus a sibling Citra metadata file that must be ignored!
        val remoteAs = File(remoteRoot, "00040000/0011c500/00000001").apply { mkdirs() }
        File(remoteAs, "main").writeBytes("alpha-sapphire-save-v1".toByteArray())
        File(remoteRoot, "00040000/0011c500/00000001.metadata").writeBytes("citra-meta".toByteArray())

        val unitRegex = Regex("^([0-9a-fA-F]{8})/([0-9a-fA-F]{8})/00000001$")
        val remoteUnits = listUnits(remoteRoot, 3).filter { unitRegex.matches(it) }
        assertEquals(listOf("00040000/0011c500/00000001"), remoteUnits)

        val units = mapOf(
            "00040000/0011c400/00000001" to localOr,
            "00040000/0011c500/00000001" to File(saveDataRoot, "000400000011C500"),
        )

        val (conflicts1, pushed1) = reconcileUnits(units, remoteRoot, backups, state)
        assertTrue(conflicts1.isEmpty())
        assertTrue(pushed1)

        // Omega Ruby pushed to Calamansi's exact 3ds/00040000/0011c400/00000001/main path
        assertEquals("omega-ruby-save-v1", File(remoteRoot, "00040000/0011c400/00000001/main").readText())
        // Alpha Sapphire pulled to Zakuro's exact savedata/000400000011C500/main path
        assertEquals("alpha-sapphire-save-v1", File(saveDataRoot, "000400000011C500/main").readText())
        // Sibling Citra metadata untouched
        assertTrue(File(remoteRoot, "00040000/0011c500/00000001.metadata").isFile)

        // 3. Divergent edits on both sides trigger conflict + clean backup on pull resolution
        File(localOr, "main").writeBytes("omega-ruby-local-edit".toByteArray())
        File(remoteRoot, "00040000/0011c400/00000001/main").writeBytes("omega-ruby-pc-edit".toByteArray())

        val (conflicts2, pushed2) = reconcileUnits(units, remoteRoot, backups, state)
        assertEquals(listOf("00040000/0011c400/00000001"), conflicts2)
        assertFalse(pushed2)

        resolveGroup(
            mapOf("00040000/0011c400/00000001" to localOr),
            remoteRoot,
            backups,
            keepLocal = false,
            state = state,
        )
        assertEquals("omega-ruby-pc-edit", File(localOr, "main").readText())
        val backupDirs = File(backups, "00040000/0011c400/00000001").listFiles().orEmpty()
        assertEquals(1, backupDirs.size)
        assertEquals("omega-ruby-local-edit", File(backupDirs[0], "main").readText())
    }

    @Test
    fun replaceCutShortBetweenItsRenamesKeepsTheSave() {
        val save = File(tmp.newFolder("user"), "save")
        val old = File(save.path + ".old").apply { mkdirs() }
        File(old, "main").writeText("only copy")
        // The next start made the folder again, empty, before anything could put the save back.
        save.mkdirs()
        val from = tmp.newFolder("from")
        File(from, "main").writeText("new")
        org.junit.Assert.assertThrows(java.io.IOException::class.java) { replaceSave(from, save, expected = "another hash") }
        assertEquals("only copy", File(save, "main").readText())
        replaceSave(from, save)
        assertEquals("new", File(save, "main").readText())
        assertFalse(old.exists())
    }

    @Test
    fun sameBackupIsKeptOnce() {
        val save = tmp.newFolder("save")
        val dir = tmp.newFolder("backups")
        for (text in listOf("1", "2", "2", "2", "2")) {
            File(save, "main").writeText(text)
            backupSave(save, dir)
        }
        assertEquals(listOf("1", "2"), dir.listFiles()!!.sortedBy { it.name }.map { File(it, "main").readText() })
    }

    @Test
    fun extraDataAndFormatRecordsTravelWithTheirSave() {
        val user = tmp.newFolder("user")
        val remote = tmp.newFolder("3ds")
        val backups = tmp.newFolder("backups")
        val state = MemState()
        val links = CalamansiNativeSaveSync.threeDsLinks(user) { mapOf("000400000011C400" to "00000000000011C4") }
        fun put(root: File, path: String, text: String) = File(root, path).apply { parentFile!!.mkdirs(); writeText(text) }
        fun units() = CalamansiNativeSaveSync.threeDsUnits(user, listUnits(remote, 3))
        fun sync() = reconcileUnits(units(), remote, backups, state, links)
        val group = "00040000/0011c400/00000001"

        put(user, "savedata/000400000011C400/main", "s1")
        put(user, "savedata/000400000011C400.format", "f1")
        put(user, "extdata/00000000000011C4/box", "e1")
        put(user, "extdata/00000000000011C4.format", "g1")
        put(user, "extdata/shared/00000000F000000B/gamecoin.dat", "coins")
        assertEquals(emptyList<String>() to true, sync())
        assertEquals("s1", File(remote, "$group/main").readText())
        assertEquals("f1", File(remote, "$group.metadata").readText())
        assertEquals("e1", File(remote, "extdata/00000000/000011C4/user/box").readText())
        assertEquals("g1", File(remote, "extdata/00000000/000011C4/metadata").readText())
        assertEquals(setOf(group, "extdata/00000000/000011C4/user"), units().keys)
        assertEquals(emptyList<String>() to false, sync())

        // The save moved on here and its extra data there: one conflict over both, and nothing is touched.
        put(user, "savedata/000400000011C400/main", "s2")
        put(remote, "extdata/00000000/000011C4/user/box", "e2")
        assertEquals(listOf(group) to false, sync())
        assertEquals("e1", File(user, "extdata/00000000000011C4/box").readText())
        assertEquals("s1", File(remote, "$group/main").readText())

        resolveGroup(units(), remote, backups, keepLocal = true, state = state, links = links)
        assertEquals("s2", File(remote, "$group/main").readText())
        assertEquals("e1", File(remote, "extdata/00000000/000011C4/user/box").readText())
        // What the answer replaced in the synced folder is kept.
        assertEquals("e2", File(backups, "extdata/00000000/000011C4/user").listFiles()!!.single().let { File(it, "box").readText() })
        assertEquals(emptyList<String>() to false, sync())

        // Another device gets all of it, records included.
        user.deleteRecursively()
        assertEquals(emptyList<String>() to false, sync())
        assertEquals("s2", File(user, "savedata/000400000011C400/main").readText())
        assertEquals("f1", File(user, "savedata/000400000011C400.format").readText())
        assertEquals("g1", File(user, "extdata/00000000000011C4.format").readText())
    }
}
