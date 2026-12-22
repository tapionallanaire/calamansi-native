package org.calamansi.native3ds

import android.app.ApplicationExitInfo
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException

private const val TID = "000400000011C400"

class LaunchLinkTest {
    @Test fun `a link names one title and nothing else`() {
        assertEquals(TID, LaunchLink.titleIdOfLink("calamansi3ds://game/000400000011c400"))
        for (bad in listOf("calamansi3ds://game/../$TID", "calamansi3ds://game/$TID?x=1", "calamansi3ds://game/$TID/", "file:///$TID", "calamansi3ds://game/x/$TID")) {
            assertNull(bad, LaunchLink.titleIdOfLink(bad))
        }
    }

    @Test fun `a launch file round trips and a longer one is refused`() {
        assertEquals(TID, LaunchLink.titleIdOfDocument(LaunchLink.fileFor(TID)))
        assertNull(LaunchLink.titleIdOfDocument(LaunchLink.fileFor(TID) + "more".toByteArray()))
        assertNull(LaunchLink.titleIdOfDocument("CALAMANSI-LAUNCH-1\n../../data\n".toByteArray()))
        assertNull(LaunchLink.titleIdOfDocument(ByteArray(3)))
    }

    @Test fun `file names keep no path characters`() {
        assertEquals("A B [$TID].c3ds", FrontendFiles.fileName("A/:\\ B\n", TID))
        assertEquals("Game [$TID].c3ds", FrontendFiles.fileName("//", TID))
    }
}

class GameSessionTest {
    @get:Rule val tmp = TemporaryFolder()

    @Test fun `a note survives its file and a damaged one is refused`() {
        val note = GameSession.Note(TID, "A\tgame", 42, 7, customDriver = true, state = GameSession.State.RUNNING)
        assertEquals(note.copy(name = "A game"), GameSession.Note.decode(note.encode()))
        assertNull(GameSession.Note.decode(note.encode().replace(TID, "../x")))
        assertNull(GameSession.Note.decode(note.encode().dropLast(3)))
    }

    @Test fun `a game that never closed is set aside with its own log`() {
        val dir = tmp.root
        File(dir, "ended.ring").writeText("older")
        File(dir, "session").writeText("note")
        File(dir, "game.ring").writeText("log")
        GameSession.setAside(dir)
        assertEquals("note", File(dir, "ended").readText())
        assertEquals("log", File(dir, "ended.ring").readText())
        assertFalse(File(dir, "session").exists())
        GameSession.setAside(dir) // nothing new: what was set aside stays
        assertEquals("log", File(dir, "ended.ring").readText())
    }

    @Test fun `only faults are reported`() {
        assertEquals("crash", ExitReports.faultKind(ApplicationExitInfo.REASON_CRASH_NATIVE))
        assertEquals("hang", ExitReports.faultKind(ApplicationExitInfo.REASON_ANR))
        assertEquals("killed", ExitReports.faultKind(ApplicationExitInfo.REASON_LOW_MEMORY))
        assertNull(ExitReports.faultKind(ApplicationExitInfo.REASON_USER_REQUESTED))
        assertNull(ExitReports.faultKind(ApplicationExitInfo.REASON_EXIT_SELF))
    }
}

class LogExportTest {
    @Test fun `paths, links, addresses and names go, settings stay`() {
        val text = """
            open /storage/AB12-34CD/Roms/n3ds/My Name's game (US).3ds failed
            tree content://com.android.externalstorage/tree/AB12 done
            hub SLASH-PC at 192.168.1.20 and 10.0.0.7
            switch CALAMANSI_FRAME_PACE=hybrid
        """.trimIndent()
        val clean = LogExport.redact(text, listOf("Slash-PC"))
        for (gone in listOf("Roms", "My Name", "AB12", "SLASH-PC", "192.168", "10.0.0.7")) assertFalse(gone, clean.contains(gone))
        assertTrue(clean.contains("open <path>"))
        assertTrue(clean.contains(" failed"))
        assertTrue(clean.contains("switch CALAMANSI_FRAME_PACE=hybrid"))
    }
}

class BuildQueueTest {
    @get:Rule val tmp = TemporaryFolder()
    private val other = "000400000011C500"

    @Test fun `what was finished is gone after a restart, the rest and the failed are not`() {
        val file = File(tmp.root, "queue")
        val queue = BuildQueue(file)
        queue.add(listOf(BuildQueue.Item(TID, "One", "/roms/1.3ds"), BuildQueue.Item(other, "Two", "/roms/2.3ds")))
        queue.add(listOf(BuildQueue.Item(TID, "One again", "/roms/1.3ds")))
        assertNull(queue.next()) // not started
        queue.run()
        assertEquals(TID, queue.next()!!.titleId)
        queue.ended(TID, ok = false)
        assertEquals(other, queue.next()!!.titleId)
        queue.ended(other, ok = true)
        assertNull(queue.next())
        assertFalse(queue.running)
        assertEquals(listOf(BuildQueue.Item(TID, "One", "/roms/1.3ds")), BuildQueue(file).items())
    }

    @Test fun `heat and a low battery hold the next build`() {
        assertNotNull(BuildQueue.waitReason(3, 90, true))
        assertNotNull(BuildQueue.waitReason(0, 10, false))
        assertNull(BuildQueue.waitReason(0, 10, true))
        assertNull(BuildQueue.waitReason(2, 50, false))
    }
}

class UpdaterRulesTest {
    private val hash = "ab".repeat(32)
    private val base = "https://github.com/tapionallanaire/calamansi-native/releases/download/"

    @Test fun `versions compare by number`() {
        assertTrue(AppUpdater.newer("v0.10.0", "0.2.0-pokemon-native"))
        assertFalse(AppUpdater.newer("v0.2.0", "0.2.0-pokemon-native"))
        assertFalse(AppUpdater.newer("nightly", "0.2.0"))
    }

    @Test fun `the notes must give one hash`() {
        assertEquals(hash, AppUpdater.notesSha256("SHA-256: `${hash.uppercase()}`"))
        assertNull(AppUpdater.notesSha256("fixes"))
        assertThrows(IOException::class.java) { AppUpdater.notesSha256("sha256 $hash\nsha256 ${"cd".repeat(32)}") }
    }

    @Test fun `only the release's own APK from this repository is taken`() {
        val good = AppUpdater.Asset("calamansi-native-v0.3.0.apk", "${base}v0.3.0/calamansi-native-v0.3.0.apk", 5)
        assertEquals(good, AppUpdater.apkAsset("v0.3.0", listOf(good.copy(name = "x.apk"), good)))
        assertThrows(IOException::class.java) { AppUpdater.apkAsset("v0.4.0", listOf(good)) }
        assertThrows(IOException::class.java) { AppUpdater.apkAsset("v0.3.0", listOf(good.copy(url = "https://example.com/a.apk"))) }
        assertThrows(IOException::class.java) { AppUpdater.apkAsset("v0.3.0", listOf(good.copy(size = 0))) }
    }

    @Test fun `another app, an old version and another signer are refused, a rotated key is not`() {
        fun refusal(pkg: String?, code: Long, vararg signers: String) = AppUpdater.archiveRefusal("app", 5, setOf("a"), pkg, code, signers.toSet())
        assertNull(refusal("app", 6, "a"))
        assertNull(refusal("app", 6, "a", "b"))
        assertNotNull(refusal("app", 6, "b"))
        assertNotNull(refusal("app", 5, "a"))
        assertNotNull(refusal("other", 6, "a"))
        assertNotNull(refusal(null, 6, "a"))
    }

    @Test fun `a refused release is remembered, a new file of it is not`() {
        val stored = AppUpdater.refusal("v1", hash, "why\nmore")
        assertEquals("why\nmore", AppUpdater.refusedBefore(stored, "v1", hash))
        assertNull(AppUpdater.refusedBefore(stored, "v1", "cd".repeat(32)))
        assertNull(AppUpdater.refusedBefore("", "v1", hash))
    }
}

class DebugReceiverTest {
    @Test fun `an env file reads as the runtime reads it`() =
        assertEquals(mapOf("A" to "1=2", "B" to ""), DebugReceiver.parseEnv("# note\n A = 1=2 \n\nB=\nnothing\n") as Map<*, *>)
}

class ReplaceFileTest {
    @get:Rule val tmp = TemporaryFolder()

    @Test fun `the new bytes take the old file's place`() {
        val file = File(tmp.root, "dir/file")
        replaceFile(file, byteArrayOf(1))
        replaceFile(file, byteArrayOf(2, 3))
        assertArrayEquals(byteArrayOf(2, 3), file.readBytes())
        assertEquals(listOf("file"), file.parentFile!!.list()!!.toList())
    }
}
