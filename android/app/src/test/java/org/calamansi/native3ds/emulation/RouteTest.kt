package org.calamansi.native3ds.emulation

import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way.EMULATION
import org.calamansi.native3ds.settings.Way.NATIVE
import org.calamansi.native3ds.settings.memoryPrefs
import org.calamansi.native3ds.ui.Seams
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

private const val TID = "000400000011C400"

class RouteTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val facts = Facts(canEmulate = true, canPlayNatively = true, choice = 0, choiceForAll = 0, crashed = false, build = Build.GOOD)

    private fun check(facts: Facts, way: org.calamansi.native3ds.settings.Way, reason: Reason) =
        decide(facts).let { assertEquals("$facts", way to reason, it.way to it.reason) }

    @Test
    fun theFirstReasonThatHoldsDecides() {
        check(facts, NATIVE, Reason.GOOD)
        check(facts.copy(build = Build.OUTDATED), EMULATION, Reason.OUTDATED)
        check(facts.copy(crashed = true), EMULATION, Reason.CRASHED)
        check(facts.copy(crashed = true, build = Build.NONE), NATIVE, Reason.NOT_BUILT)
        check(facts.copy(codeMod = "Turbo", crashed = true), EMULATION, Reason.MOD)
        assertEquals("The mod Turbo needs emulation.", decide(facts.copy(codeMod = "Turbo")).why)
        check(facts.copy(codeMod = "Turbo", build = Build.NONE), NATIVE, Reason.NOT_BUILT)
        check(facts.copy(codeMod = "Turbo", choice = 1), NATIVE, Reason.GOOD)
        check(facts.copy(build = Build.NONE, canBuild = false), EMULATION, Reason.FORMAT)
        check(facts.copy(encrypted = true, canEmulate = false, canPlayNatively = false), NATIVE, Reason.ENCRYPTED)
        check(facts.copy(choice = 2), EMULATION, Reason.CHOSEN)
        check(facts.copy(choiceForAll = 2), EMULATION, Reason.CHOSEN_FOR_ALL)
        check(facts.copy(canPlayNatively = false, choice = 1), EMULATION, Reason.NEVER_NATIVE)
    }

    @Test
    fun nativeByChoiceNeverFallsBack() {
        for (choiceForAll in 0..2) for (crashed in listOf(false, true)) {
            val native = facts.copy(choice = 1, choiceForAll = choiceForAll, crashed = crashed)
            check(native, NATIVE, Reason.GOOD)
            check(native.copy(build = Build.OUTDATED), NATIVE, Reason.OUTDATED)
            check(native.copy(build = Build.NONE), NATIVE, Reason.NOT_BUILT)
        }
    }

    @Test
    fun withoutABuildAutomaticAsksAndNativeWhenReadyPlays() {
        check(facts.copy(build = Build.NONE), NATIVE, Reason.NOT_BUILT)
        check(facts.copy(build = Build.NONE, choiceForAll = 1), EMULATION, Reason.NOT_BUILT)
    }

    /** Whatever was chosen before or is kept from another version. */
    @Test
    fun allIsNativeWhileEmulationCantStart() {
        for (choice in 0..2) for (all in 0..2) for (build in Build.entries) for (native in listOf(true, false)) for (crashed in listOf(true, false)) {
            assertEquals(NATIVE, decide(Facts(false, native, choice, all, crashed, build)).way)
        }
        assertSame(Emulation, Seams.emulation)
        assertEquals(emptySet<String>(), Emulation.features())
        assertEquals(emptySet<String>(), Emulation.ready)
        val store = SettingsStore(memoryPrefs(), memoryPrefs()) { emptyMap() }
        for (tid in listOf(null, TID)) for (row in SettingsTable.rows.filter { it.section == SettingsTable.EMULATION }) {
            assertFalse(row.id, store.usable(row, tid, null) || store.usable(row, tid, NATIVE) || store.usable(row, tid, EMULATION))
        }
    }

    @Test
    fun aBuildIsWhatItsManifestSays() {
        val library = tmp.newFile("game.so")
        assertEquals(Build.NONE, Emulation.read(""))
        assertEquals(Build.OUTDATED, Emulation.read("""{"outdated": "made by an older version"}"""))
        assertEquals(Build.GOOD, Emulation.read(org.json.JSONObject().put("library_path", library.path).toString()))
        assertTrue(library.delete())
        assertEquals(Build.NONE, Emulation.read(org.json.JSONObject().put("library_path", library.path).toString()))
    }

    @Test
    fun aProfileCanSendItsGameToEmulation() {
        val titles = """[{"title_id_hex":"000400000011c400","route":""},{"title_id_hex":"0004000000030800","route":"emulation"},{"title_id_hex":"0004000000054000"}]"""
        assertEquals(setOf(TID, "0004000000054000"), Emulation.nativeTitles(titles))
    }

    @Test
    fun theUpdateComesBeforeTheDlc() {
        val content = """{"update":{"path":"/a/u.cia","title_id":1125973947760640},"dlc":[{"path":"/a/d.cia","title_id":1126515113639936}],"hack":null}"""
        assertEquals(listOf("%016X".format(1125973947760640) to "/a/u.cia", "%016X".format(1126515113639936) to "/a/d.cia"), EmulationFiles.parts(content).map { it.titleId to it.path })
        assertEquals(0, EmulationFiles.parts("").size)
        assertEquals(0, EmulationFiles.parts("""{"update":null}""").size)
    }

    @Test
    fun patchesJoinInTheirOrder() {
        fun bytes(vararg b: Int) = b.map(Int::toByte).toByteArray()
        fun ips(vararg records: ByteArray) = "PATCH".toByteArray() + records.fold(ByteArray(0)) { all, r -> all + r } + "EOF".toByteArray()
        val word = bytes(0, 0, 1, 0, 3) + "EOF".toByteArray()   // what it writes looks like the end
        val run = bytes(0, 0, 9, 0, 0, 0, 4, 7)
        assertTrue(ips(word, run, word).contentEquals(EmulationFiles.joined(listOf("a" to ips(word, run) + bytes(0, 0, 1), "b" to ips(word)))))
        for (bad in listOf(ByteArray(0), "PATCH".toByteArray() + bytes(0, 0, 1, 0, 9, 1), "BPS1".toByteArray())) {
            org.junit.Assert.assertThrows(java.io.IOException::class.java) { EmulationFiles.joined(listOf("bad" to bad)) }
        }
    }

    @Test
    fun onlyWhatComesWithTheConsoleIsASystemTitle() {
        for (id in listOf("0004001000022000", "000400300000C602", "0004013000001A02", "000400DB00010302", "0004009B00010402")) assertTrue(id, EmulationFiles.isSystem(id))
        for (id in listOf("0004000000055D00", "0004000E00055D00", "0004008C00055D00", "0004000200055D00")) assertTrue(id, !EmulationFiles.isSystem(id))
    }

    @Test
    fun resetTakesOnlyWhatWasSetInTheSection() {
        val kept = mapOf<String, Any?>("scale" to 3, "emu_steps_per_hour" to 500, "ways_$TID" to "NATIVE")
        val own = mapOf<String, Any?>("emu_texture_filter_$TID" to 4, "route_$TID" to 2)
        val all = mapOf<String, Any?>("emu_texture_filter" to 2, "emu_use_cpu_jit" to false, "route" to 1)
        val prefs = HashMap(kept + own + all)
        val store = SettingsStore(memoryPrefs(prefs), memoryPrefs()) { emptyMap() }
        Emulation.reset(store, TID)
        assertEquals(kept + all, prefs.toMap())
        prefs += own
        Emulation.reset(store, null)
        assertEquals(kept + own, prefs.toMap())
    }
}
