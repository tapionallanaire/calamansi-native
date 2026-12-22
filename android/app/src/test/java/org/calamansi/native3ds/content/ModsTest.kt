package org.calamansi.native3ds.content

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

class ModsTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val tid = "0004000000030800"
    private val rom = listOf("Course/Gctr_Track.szs", "UI/menu.arc", "Sound/a/bgm.bin", "Sound/b/bgm.bin", "cro/Battle.cro", "a/0/7", "a/1/7", "main")

    private fun plan(vararg paths: String, product: String = "CTR-P-AMKE") = ModLayout.plan("My Mod", paths.toList(), tid, product) { rom }

    private fun targets(plan: ModLayout.Plan) = plan.layers.associate { it.name to it.files.values.toSet() }

    @Test
    fun knowsLumaCitraAndLoaderFolders() {
        assertEquals(
            mapOf("My Mod" to setOf("romfs/UI/menu.arc", "code.ips", "exheader.bin")),
            targets(plan("x/luma/titles/$tid/romfs/UI/menu.arc", "x/luma/titles/$tid/code.ips", "x/luma/titles/$tid/exheader.bin", "x/readme.txt")),
        )
        assertEquals(mapOf("My Mod" to setOf("code.bps")), targets(plan("load/mods/$tid/exefs/code.bps", "load/mods/$tid/exefs/banner.bin")))
        val packs = plan("mods/$tid/ips/a.ips", "mods/$tid/modpacks/Hats/romfs/UI/menu.arc")
        assertEquals(mapOf("My Mod" to setOf("ips/a.ips"), "Hats" to setOf("romfs/UI/menu.arc")), targets(packs))
        assertTrue(packs.layers.none { it.choice })
    }

    @Test
    fun takesOnlyThisGamesPartAndRefusesAnothers() {
        val both = plan("luma/titles/$tid/code.ips", "luma/titles/0004000000030700/code.ips")
        assertEquals(listOf("luma/titles/$tid/code.ips"), both.layers.single().files.keys.toList())
        val refused = assertThrows(IOException::class.java) { plan("luma/titles/0004000000030700/romfs/a.bin") }
        assertTrue(refused.message!!.contains("another game"))
    }

    @Test
    fun severalVersionsComeInSwitchedOff() {
        val versions = plan("Red/romfs/UI/menu.arc", "Blue/romfs/UI/menu.arc")
        assertEquals(setOf("Red", "Blue"), versions.layers.map { it.name }.toSet())
        assertTrue(versions.layers.all { it.choice })
        val patches = plan("Hard.ips", "Easy.ips")
        assertTrue(patches.layers.size == 2 && patches.layers.all { it.choice })
    }

    @Test
    fun takesTheRegionsCodePatch() {
        val paths = arrayOf("code patches/NA.ips", "code patches/EU.ips")
        assertEquals("code patches/EU.ips", plan(*paths, product = "CTR-P-AMKP").layers.single().files.keys.single())
        assertEquals("code patches/NA.ips", plan(*paths).layers.single().files.keys.single())
        assertThrows(IOException::class.java) { plan(*paths, product = "CTR-P-AMKJ") }
    }

    @Test
    fun placesLooseFilesByTheGamesOwnNames() {
        val placed = plan("Track Pack/gctr_track.szs", "b/bgm.bin", "UI/extra.arc", "Battle.cro.ips", "readme.txt")
        assertEquals(
            setOf("romfs/Course/Gctr_Track.szs", "romfs/Sound/b/bgm.bin", "romfs/UI/extra.arc", "romfs_ext/cro/Battle.cro.ips"),
            targets(placed).values.single(),
        )
        // a bare name goes by its folder, and is left out without it
        assertEquals(setOf("romfs/a/1/7"), targets(plan("x/a/1/7", "7", "main")).values.single())
        // two files for one place, and one that could be either of two
        assertThrows(IOException::class.java) { plan("v1/Gctr_Track.szs", "v2/Gctr_Track.szs") }
        assertThrows(IOException::class.java) { plan("bgm.bin") }
        assertThrows(IOException::class.java) { plan("nothing.bin", "readme.txt") }
        assertThrows(IOException::class.java) { plan("romfs/../../evil") }
    }

    private fun zip(name: String, vararg files: Pair<String, String>) = File(tmp.root, name).also { file ->
        ZipOutputStream(file.outputStream()).use { out ->
            for ((path, text) in files) {
                out.putNextEntry(ZipEntry(path))
                out.write(text.toByteArray())
            }
        }
    }

    private fun import(mods: File, file: File) = ModManager.import(mods, file, file.name, tid, "CTR-P-AMKE", { rom })

    @Test
    fun modsStackSwitchAndComeOff() {
        val mods = File(tmp.root, "mods/$tid")
        import(mods, zip("A.zip", "romfs/UI/menu.arc" to "a", "code.ips" to "PATCHa"))
        import(mods, zip("B.zip", "romfs/ui/MENU.arc" to "b", "exefs/code.bin" to "bin"))
        assertEquals(listOf("A", "B"), ModManager.list(mods).map { it.name })
        assertEquals("b", File(mods, "romfs/UI").listFiles()!!.single().readText())
        assertEquals("PATCHa", File(mods, "ips").listFiles()!!.single().readText())

        ModManager.setEnabled(mods, "B", false)
        assertEquals("a", File(mods, "romfs/UI/menu.arc").readText())
        assertFalse(File(mods, "code.bin").exists())

        // a second whole code can't be on with the first
        ModManager.setEnabled(mods, "B", true)
        val notes = import(mods, zip("C.zip", "code.bin" to "other"))
        assertTrue(notes.any { "switched off" in it })
        assertFalse(ModManager.list(mods).single { it.name == "C" }.enabled)
        assertThrows(IOException::class.java) { ModManager.setEnabled(mods, "C", true) }
        assertEquals("bin", File(mods, "code.bin").readText())

        // cut short while laying
        File(mods, "romfs").deleteRecursively()
        File(mods, ".laying").writeText("")
        ModManager.repair(mods)
        assertEquals("b", File(mods, "romfs/UI").listFiles()!!.single().readText())

        // cut short with two switched on that can't be: the last goes off, and the rest stays usable
        File(mods, ".layers/C.off").delete()
        File(mods, ".laying").writeText("")
        ModManager.repair(mods)
        assertEquals(listOf("A", "B"), ModManager.list(mods).filter { it.enabled }.map { it.name })
        assertEquals("bin", File(mods, "code.bin").readText())

        ModManager.remove(mods, "B")
        ModManager.remove(mods, "A")
        ModManager.remove(mods, "C")
        assertTrue(ModManager.list(mods).isEmpty() && !File(mods, "romfs").exists() && !File(mods, "ips").exists())
    }

    @Test
    fun aFailedImportLeavesTheModItWouldReplace() {
        val mods = File(tmp.root, "mods/$tid")
        import(mods, zip("A.zip", "romfs/UI/menu.arc" to "a"))
        assertThrows(IOException::class.java) { import(mods, zip("A.zip", "notes.txt" to "x")) }
        assertEquals("a", File(mods, "romfs/UI/menu.arc").readText())
        assertEquals(listOf("A"), ModManager.list(mods).map { it.name })
    }

    @Test
    fun aModPutThereByHandStaysOn() {
        val mods = File(tmp.root, "mods/$tid")
        File(mods, "romfs/UI").mkdirs()
        File(mods, "romfs/UI/menu.arc").writeText("mine")
        assertThrows(IOException::class.java) { import(mods, zip("bad.zip", "notes.txt" to "x")) }
        assertEquals("mine", File(mods, "romfs/UI/menu.arc").readText())
        assertEquals(listOf("Earlier mod"), ModManager.list(mods).map { it.name })
    }

    @Test
    fun hacksAreKeptApartFromTheirOriginal() {
        val key = GameKey.hack("0004000000179800", "V.O.W. Edition")
        assertEquals("0004000000179800-vowedition", key)
        assertTrue(GameKey.isKey(key) && GameKey.isHack(key) && !GameKey.isHack(tid))
        assertEquals("0004000000179800", GameKey.programId(key))
        assertEquals(key, GameKey.normalize(key.uppercase()))
        assertFalse(GameKey.isKey("0004000000179800-../x"))
        assertThrows(IllegalArgumentException::class.java) { GameKey.hack(tid, "???") }
    }

    @Test
    fun theGamesExtrasStayWhereTheyAreAndNoModTakesTheirPlace() {
        val mods = File(tmp.root, "extras-mods")
        fun put(path: String, text: String) = File(mods, path).also { it.parentFile!!.mkdirs() }.writeText(text)
        put("romfs/b/feet.lz", "feet")
        put("romfs/UI/menu.arc", "by hand")
        put("extras/feet.files", "4\tromfs/b/feet.lz\n")
        val added = zip("Hats.zip", "luma/titles/$tid/romfs/b/hat.lz" to "hat")
        ModManager.import(mods, added, "Hats.zip", tid, "CTR-P-AMKE", { rom })
        fun text(path: String) = File(mods, path).takeIf { it.exists() }?.readText()
        assertEquals(listOf("feet", "hat", "by hand"), listOf(text("romfs/b/feet.lz"), text("romfs/b/hat.lz"), text("romfs/UI/menu.arc")))
        assertEquals(listOf("Earlier mod", "Hats"), ModManager.list(mods).map { it.name })
        ModManager.setEnabled(mods, "Hats", false)
        ModManager.remove(mods, "Earlier mod")
        assertEquals(listOf("feet", null, null), listOf(text("romfs/b/feet.lz"), text("romfs/b/hat.lz"), text("romfs/UI/menu.arc")))
        val rival = zip("Feet.zip", "luma/titles/$tid/romfs/B/Feet.lz" to "other")
        assertTrue(ModManager.import(mods, rival, "Feet.zip", tid, "CTR-P-AMKE", { rom }).any { "extras" in it })
        assertEquals("feet", text("romfs/b/feet.lz"))
        assertFalse(ModManager.list(mods).first { it.name == "Feet" }.enabled)
    }
}
