package org.calamansi.native3ds

import org.json.JSONObject

/** Native side: crates/ctr-android/src/options.rs. Every answer is JSON, with an "error" when it went wrong. */
object OptionsBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    /** Call right before [NativeBridge.nativeStartSession]. */
    external fun nativeSetLaunchOptions(options: String): String

    /** [chosen] has an enhancement's name on each line; null is no choice, which follows the game's profile. The update in [dataDir] counts. */
    external fun nativeEnhancementsInDump(dump: String, dataDir: String, chosen: String?): String

    /** The running game's; null changes nothing. */
    external fun nativeLiveEnhancements(chosen: String?): String

    external fun nativeCheats(dataDir: String, titleId: String, request: String): String
    external fun nativeConsoleFiles(dataDir: String, removeMii: String): String

    /** Takes ownership of the descriptor [fd]. */
    external fun nativeImportConsoleFile(fd: Int, dataDir: String): String
}

/** The answer's content; throws what the native side said went wrong. */
fun nativeAnswer(json: String): JSONObject {
    val answer = JSONObject(json)
    if (answer.has("error")) throw java.io.IOException(answer.getString("error"))
    return answer
}

/** One of a game's enhancements (options.rs EnhancementRow). */
data class Enhancement(val name: String, val note: String, val on: Boolean, val rate: Boolean) {
    val label: String get() = if (name == "16:9") "16:9 Widescreen" else name

    /** What it does: the note's first sentence after the one naming its build, as some go on about how it was made. */
    val summary: String get() = note.replace(BUILD, "").substringBefore(". ")

    companion object {
        private val BUILD = Regex("^(Version|Cartridge|Ultra)[^,:;]{1,40} only\\. ")

        fun list(answer: String): List<Enhancement> {
            val rows = nativeAnswer(answer).getJSONArray("enhancements")
            return (0 until rows.length()).map {
                val row = rows.getJSONObject(it)
                Enhancement(row.getString("name"), row.getString("note"), row.getBoolean("on"), row.getBoolean("rate"))
            }
        }

        /** The names on once [name] is turned [on] or off, one on each line. Of the frame rates only one is on. */
        fun choose(rows: List<Enhancement>, name: String, on: Boolean): String {
            val rate = on && rows.any { it.name == name && it.rate }
            return rows.filter { if (it.name == name) on else it.on && !(rate && it.rate) }.joinToString("\n") { it.name }
        }

        /** [choose] with every frame rate off: the game's own. */
        fun chooseOwnRate(rows: List<Enhancement>): String =
            rows.filter { it.on && !it.rate }.joinToString("\n") { it.name }
    }
}
