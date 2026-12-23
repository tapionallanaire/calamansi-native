package org.calamansi.native3ds.emulation

import org.calamansi.native3ds.PerfGraphView
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.io.FileNotFoundException
import java.nio.file.Files

class EffectsAndModsTest {
    @Test
    fun oneFrameRateIsOnAndWhatClashesGoes() {
        fun mod(id: String, rate: Boolean, vararg clashes: String) =
            """{"id":"$id","name":"$id","about":"","credit":"","version":"","rate":$rate,"refresh":1,"clashes":[${clashes.joinToString { "\"$it\"" }}]}"""
        val mods = IncludedMods.read("[${mod("freecam", false)},${mod("nolod", false, "fps120")},${mod("fps60", true, "fps120")},${mod("fps120", true, "fps60", "nolod")}]")
        fun choose(on: String, id: String, turnOn: Boolean = true) = IncludedMods.choose(mods, on.split('+'), mods.first { it.id == id }, turnOn)
        assertEquals("fps60", choose("", "fps60"))
        assertEquals("fps60+freecam", choose("fps60", "freecam"))
        assertEquals("fps120+freecam", choose("fps60+freecam+nolod", "fps120"))
        assertEquals("freecam+nolod", choose("fps120+freecam", "nolod"))
        assertEquals("fps120", choose("fps120+freecam", "freecam", false))
        assertEquals("a mod that is gone", "freecam", choose("old", "freecam"))
    }

    @Test
    fun effectsAreSortedByTheirKind() {
        val kinds = EffectsSheet.kinds(listOf("crt/b.slangp", "handheld/a.slangp", "crt/deep/a.slangp", "stock.slangp"))
        assertEquals(mapOf("crt" to 2, "handheld" to 1, "Others" to 1), kinds.mapValues { it.value.size })
        assertEquals("a", EffectsSheet.name("crt/deep/a.slangp"))
    }

    @Test
    fun aFileManagerDoesNotLeaveTheFolders() {
        val top = Files.createTempDirectory("files").toFile()
        val folder = File(top, "plugins").apply { mkdirs() }
        assertEquals(File(folder, "a/b.3gx"), EmulationProvider.below(folder, "a/b.3gx"))
        assertEquals(folder.path, EmulationProvider.below(folder, "").path.trimEnd(File.separatorChar))
        for (path in listOf("..", "../saves", "a/../../saves", "./a")) assertThrows(path, FileNotFoundException::class.java) { EmulationProvider.below(folder, path) }
        assertTrue(top.deleteRecursively())
    }

    @Test
    fun theGraphSaysWhatThereIs() {
        val emulation = JSONObject("""{"speed_pct":99.6,"game_fps":30,"worst_ms":41.5,"frame_ms":[33.3,34.0,40.0]}""")
        assertEquals(listOf("100 %  game 30", "longest 41.5 ms  p95 34.0  p99 40.0"), PerfGraphView.numbers(emulation))
    }
}
