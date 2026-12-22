package org.calamansi.native3ds.saves

import org.calamansi.native3ds.DumpHeader
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

private const val TID = "000400000011C400"
private const val EXT = "00000000000011C4"

class SaveVaultTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val units = SaveUnits(TID, EXT)
    private lateinit var vault: SaveVault

    @Before
    fun setUp() {
        vault = SaveVault(tmp.newFolder("files"))
    }

    private fun live(path: String) = File(vault.user, path)
    private fun put(root: File, path: String, text: String) = File(root, path).apply { parentFile!!.mkdirs(); writeText(text) }
    private fun main() = live("savedata/$TID/main").readText()

    private fun seed(text: String = "old") {
        put(vault.user, "savedata/$TID/main", text)
        put(vault.user, "savedata/$TID.format", "format-$text")
        put(vault.user, "extdata/$EXT/box", "box-$text")
        put(vault.user, "extdata/$EXT.format", "extformat")
        File(vault.user, "savedata/$TID/empty").mkdirs()
    }

    private fun zip(vararg files: Pair<String, String>): File = tmp.newFile().apply {
        ZipOutputStream(outputStream()).use { z ->
            for ((name, text) in files) { z.putNextEntry(ZipEntry(name)); z.write(text.toByteArray()); z.closeEntry() }
        }
    }

    private val manifest = "save-manifest.txt" to "zakuro-save-archive=1\ntitle=$TID\n"

    private fun restore(zip: File) = vault.lock().use { vault.replace(units) { SaveZip.unpack(zip, units, it) } }

    @Test
    fun lockIsExclusiveUntilClosed() {
        val guard = vault.lock()
        assertEquals(SaveVault.IN_USE, assertThrows(IOException::class.java) { vault.lock() }.message)
        guard.close()
        val second = vault.lock()
        guard.close() // a second close must not free someone else's lock
        assertThrows(IOException::class.java) { vault.lock() }
        second.close()
    }

    @Test
    fun exportRestoreAndUndoRoundTrip() {
        seed()
        val out = ByteArrayOutputStream()
        SaveZip.export(vault.user, units, out)
        val names = ZipInputStream(ByteArrayInputStream(out.toByteArray())).use { z -> generateSequence { z.nextEntry?.name }.toList() }
        assertEquals("save-manifest.txt", names[0])
        assertTrue("user/savedata/$TID/empty/" in names)
        seed("new")
        restore(tmp.newFile().apply { writeBytes(out.toByteArray()) })
        assertEquals("old", main())
        assertEquals("format-old", live("savedata/$TID.format").readText())
        assertEquals("box-old", live("extdata/$EXT/box").readText())
        assertTrue(live("savedata/$TID/empty").isDirectory)

        assertTrue(vault.hasPrevious(TID))
        vault.lock().use { vault.undo(TID) }
        assertEquals("new", main())
        assertEquals("box-new", live("extdata/$EXT/box").readText())
        vault.lock().use { vault.undo(TID) }
        assertEquals("old", main())
    }

    @Test
    fun aRestoreLeavesPartsItLacksAndUndoRemovesPartsItAdded() {
        put(vault.user, "savedata/$TID/main", "old")
        put(vault.user, "extdata/$EXT/box", "mine")
        restore(zip(manifest, "user/savedata/$TID/main" to "zip", "user/savedata/$TID.format" to "f"))
        assertEquals("mine", live("extdata/$EXT/box").readText())
        vault.lock().use { vault.undo(TID) }
        assertEquals("old", main())
        assertFalse(live("savedata/$TID.format").exists())
    }

    @Test
    fun repackedZipsAreAccepted() {
        restore(zip("Backup\\save-manifest.txt" to manifest.second.replace("\n", "\r\n"), "Backup\\user\\savedata\\$TID\\main" to "zip",
            "Backup/.DS_Store" to "x", "__MACOSX/Backup/user/savedata/$TID/._main" to "x"))
        assertEquals("zip", main())
        assertEquals(listOf("main"), live("savedata/$TID").list()!!.toList())
    }

    @Test
    fun badZipsChangeNothing() {
        seed()
        val good = "user/savedata/$TID/main" to "zip"
        val damaged = zip(manifest, good).apply {
            val bytes = readBytes()
            // the checksum of "main" in the central directory
            val at = String(bytes, Charsets.ISO_8859_1).lastIndexOf("PK\u0001\u0002")
            bytes[at + 16] = (bytes[at + 16] + 1).toByte()
            writeBytes(bytes)
        }
        val cut = zip(manifest, good).apply { writeBytes(readBytes().dropLast(30).toByteArray()) }
        val bad = listOf(
            damaged, cut, zip(good), zip(manifest),
            zip("save-manifest.txt" to "zakuro-save-archive=1\ntitle=000400000011C500\n", good),
            zip(manifest, good, "user/savedata/$TID/../../../evil" to "x"),
            zip(manifest, good, "user\\savedata\\$TID\\..\\..\\evil" to "x"),
            zip(manifest, good, "/user/savedata/$TID/x" to "x"),
            zip(manifest, good, "user\\savedata\\$TID\\main" to "twice"),
            zip(manifest, good, "user/savedata/$TID.format/x" to "x"),
            tmp.newFile().apply { writeText("not a zip") },
        )
        for (file in bad) {
            assertThrows(IOException::class.java) { restore(file) }
            assertEquals("old", main())
            assertFalse(vault.hasPrevious(TID))
        }
    }

    /** Stops a commit after each of its renames in turn, then takes the lock again as the next start does. */
    @Test
    fun aRestoreCutShortAnywhereIsFinished() {
        val parts = units.paths
        for (done in 0..parts.size * 2) {
            vault = SaveVault(tmp.newFolder())
            seed()
            put(vault.user, "savedata/$TID/onlyOld", "x")
            val root = File(vault.user.parentFile!!.parentFile, "save-vault")
            val commit = File(root, "commit")
            val list = "$TID\n" + parts.joinToString("") { "+$it\n" }
            put(commit, "parts.txt", list)
            put(commit, "old/parts.txt", list)
            put(commit, "new/savedata/$TID/main", "new")
            put(commit, "new/savedata/$TID.format", "format-new")
            put(commit, "new/extdata/$EXT/box", "box-new")
            put(commit, "new/extdata/$EXT.format", "extformat")
            val renames = parts.flatMap { listOf(File(vault.user, it) to File(commit, "old/$it"), File(commit, "new/$it") to File(vault.user, it)) }
            for ((from, to) in renames.take(done)) { to.parentFile!!.mkdirs(); assertTrue(from.renameTo(to)) }

            vault.lock().close()
            assertEquals("after $done renames", "new", main())
            assertFalse(live("savedata/$TID/onlyOld").exists())
            assertEquals("box-new", live("extdata/$EXT/box").readText())
            assertFalse(commit.exists())
            vault.lock().use { vault.undo(TID) }
            assertEquals("after $done renames", "old", main())
            assertTrue(live("savedata/$TID/onlyOld").exists())
        }
    }

    @Test
    fun backupsKeepTheNewestThreeDifferentOnes() {
        for (i in 1..5) {
            seed("v$i")
            repeat(2) { vault.lock().use { vault.backup(units) } }
        }
        assertEquals(listOf("v5", "v4", "v3"), vault.backups(TID).map { File(it, "savedata/$TID/main").readText() })
    }

    @Test
    fun editsReplaceTheSaveInOneStepAndNeverWithNothing() {
        seed()
        val edited = tmp.newFile().apply { writeText("") }
        assertThrows(IOException::class.java) { vault.putEdited(edited, live("savedata/$TID/main")) }
        assertEquals("old", main())
        edited.writeText("edited")
        assertTrue(vault.putEdited(edited, live("savedata/$TID/main")))
        assertEquals("edited", main())
    }

    @Test
    fun documentIdsStayInsideTheGamesSaves() {
        seed()
        vault.lock().use { vault.backup(units) }
        val time = vault.backups(TID).single().name
        assertEquals(live("savedata/$TID/main"), SaveDocument.parse(vault, units, "$TID/save/main").file)
        val copy = SaveDocument.parse(vault, units, "$TID/backups/$time/save/main")
        assertTrue(copy.isBackup)
        assertEquals("old", copy.file!!.readText())
        for (id in listOf("$TID/save/../$TID.format", "$TID/save//main", "$TID/save/", "$TID/other", "$TID/backups/1/save", "$TID/backups/../save",
            "000400000011C500/save/main", "../$TID/save", "$TID/save/a\\..\\b")) {
            assertThrows(id, IOException::class.java) { SaveDocument.parse(vault, units, id) }
        }
    }

    // ---- imports ----

    private fun azahar(storage: File, id0: String = "0".repeat(32)): File =
        File(storage, "Azahar/sdmc/Nintendo 3DS/$id0/${"0".repeat(32)}").also {
            put(it, "title/00040000/0011c400/data/00000001/main", "azahar")
            put(it, "title/00040000/0011c400/data/00000001.metadata", "0123456789abcdef")
            put(it, "extdata/00000000/000011C4/user/box", "azahar-box")
            put(it, "extdata/00000000/000011C4/metadata", "fedcba9876543210")
        }

    @Test
    fun firstStartBringsInAzaharsSaveOnce() {
        val storage = tmp.newFolder("sdcard")
        azahar(storage)
        live("savedata/$TID").mkdirs() // the engine makes it empty
        vault.lock().use {
            assertTrue(AzaharSaves.importFirst(vault, units, storage))
            assertEquals("azahar", main())
            assertEquals("0123456789abcdef", live("savedata/$TID.format").readText())
            assertEquals("azahar-box", live("extdata/$EXT/box").readText())
            assertEquals("fedcba9876543210", live("extdata/$EXT.format").readText())
            live("savedata/$TID/main").writeText("played")
            assertFalse(AzaharSaves.importFirst(vault, units, storage))
        }
        assertEquals("played", main())
    }

    @Test
    fun aSaveCutShortIsNotImported() {
        seed()
        val file = SaveNode("main", false, 100, { emptyList() }, { "half".byteInputStream() })
        val folder = SaveNode("00000001", true, 0, { listOf(file) }, { error("folder") })
        val e = assertThrows(IOException::class.java) {
            vault.lock().use { AzaharSaves.import(vault, units, AzaharSaves.Found("x", folder, null, null)) }
        }
        assertTrue(e.message!!.contains("4 of 100"))
        assertEquals("old", main())
        assertFalse(vault.hasPrevious(TID))
    }

    @Test
    fun pickedFoldersMustNameTheGame() {
        val storage = tmp.newFolder("sdcard")
        val profile = azahar(storage)
        fun find(at: File) = AzaharSaves.find(SaveNode.of(at), TID)
        for (at in listOf(storage, File(storage, "Azahar"), profile, File(profile, "title"))) assertEquals(at.path, 1, find(at).size)
        assertEquals(0, find(File(profile, "title/00040000/0011c400/data")).size)
        assertEquals(0, AzaharSaves.find(SaveNode.of(storage), "000400000011C500").size)
        azahar(storage, "1".repeat(32))
        assertEquals(2, find(storage).size)
        // Without the game's own ID the extra data stays out, and the player hears of it.
        vault.lock().use { assertTrue(AzaharSaves.import(vault, SaveUnits(TID, null), find(profile).single())!!.contains("extdata")) }
        assertFalse(live("extdata").exists())
    }

    @Test
    fun looseFilesMustFitTheSlot() {
        fun file(size: Int, magic: String = "", at: Int = 0) = tmp.newFile().apply {
            writeBytes(ByteArray(size) { 1 }.also { b -> magic.toByteArray().copyInto(b, at) })
        }
        fun pokemon(size: Int) = file(size, "FEEB", size - 0x1F0)
        val slots = listOf("Chapter0", "Global", "main")
        assertEquals("Chapter0", LooseSave.suggest(slots, "chapter0.sav", file(10)))
        assertEquals("Global", LooseSave.suggest(slots, "x.bin", file(10, "PMOC")))
        assertEquals("main", LooseSave.suggest(slots, "x.bin", pokemon(0x76000)))
        assertNull(LooseSave.suggest(slots, "x.bin", file(10)))

        assertNull(LooseSave.refusal(pokemon(0x76000), pokemon(0x76000), "main"))
        assertTrue(LooseSave.refusal(pokemon(0x65600), pokemon(0x76000), "main") != null)
        assertTrue(LooseSave.refusal(file(0x75FFF), pokemon(0x76000), "main") != null)
        // Real saves come with and without the mark near the end.
        assertNull(LooseSave.refusal(file(0x76000), pokemon(0x76000), "main"))
        assertNull(LooseSave.refusal(pokemon(0x65600), file(0x65600), "main"))
        assertTrue(LooseSave.refusal(pokemon(0x76000), file(0x65600), "main") != null)
        assertTrue(LooseSave.refusal(file(10, "PMOC"), file(10), "Chapter0") != null)
        assertTrue(LooseSave.refusal(file(10), file(10, "PMOC"), "Global") != null)
        assertTrue(LooseSave.refusal(file(0), file(10), "Chapter0") != null)
        assertTrue(LooseSave.refusal(file(70_000), file(100), "Chapter0") != null)

        seed()
        vault.lock().use {
            LooseSave.import(vault, units, "main", tmp.newFile().apply { writeText("loose") })
            assertThrows(IOException::class.java) { LooseSave.import(vault, units, "nope", tmp.newFile().apply { writeText("x") }) }
        }
        assertEquals("loose", main())
        assertEquals("format-old", live("savedata/$TID.format").readText())
        assertTrue(live("savedata/$TID/empty").isDirectory)
    }

    @Test
    fun extdataIdComesFromTheGameFile() {
        fun dump(flags: Int, storage: ByteBuffer.() -> Unit) = tmp.newFile().apply {
            val b = ByteBuffer.allocate(0x600).order(ByteOrder.LITTLE_ENDIAN)
            "NCCH".toByteArray().copyInto(b.array(), 0x100)
            b.putLong(0x118, 0x000400000011C400).putInt(0x180, 0x400).put(0x18F, flags.toByte())
            b.storage()
            writeBytes(b.array())
        }
        assertEquals("0000000000001794", DumpHeader.extdataId(dump(4) { putLong(0x430, 0x1794) }))
        assertEquals("", DumpHeader.extdataId(dump(4) { }))
        assertNull(DumpHeader.extdataId(dump(0) { putLong(0x430, 0x1794) })) // encrypted
        // the list form: this game's own is the one that matches its title
        assertEquals("00000000000011C4", DumpHeader.extdataId(dump(4) { putLong(0x430, 0x55L or (0x11C4L shl 20)); put(0x44F, 2) }))
    }
}
