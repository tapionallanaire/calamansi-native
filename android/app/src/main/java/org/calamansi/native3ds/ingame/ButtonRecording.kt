package org.calamansi.native3ds.ingame

import org.calamansi.native3ds.emulation.EmulatedGame
import org.calamansi.native3ds.replaceFile
import org.calamansi.native3ds.settings.Way
import java.io.File
import java.io.IOException

/**
 * A recording of the buttons of one game. The runtime records and plays back from a game's start (`run_inputs.rs`), when
 * the game's switch file asks for it, so both begin with a restart: [start] writes the line before it and takes it out
 * after it. A press is on disk at once, so a recording is over as soon as what it has so far is put aside.
 *
 * Emulation has recordings of its own kind, which the other can't play. It gets [underWay] or [saved] with its start, and
 * writes the first when it is told to end it.
 */
class ButtonRecording(private val dataDir: File, private val tid: String, private val way: Way = Way.NATIVE) {
    enum class Mode { OFF, RECORDING, PLAYING }

    /** What the running game was started to do. */
    @Volatile var mode = Mode.OFF
        private set

    /** The frame of the last press of the recording that plays: from there on the player has the buttons. */
    private var lastFrame = 0L

    private val switches = File(dataDir, "env/$tid.txt")
    private val underWay = File(dataDir, "$FOLDER/$tid.${if (way == Way.EMULATION) "ctm.part" else "part"}")
    val saved = File(dataDir, "$FOLDER/$tid.${if (way == Way.EMULATION) "ctm" else "replay"}")

    /** For the start of a game in emulation: the file, and whether it is to be made. */
    var forStart: Pair<File, Boolean>? = null
        private set

    /** Starts the game with [launch], which says whether it did, so that it does what is [wanted]. */
    fun start(wanted: Mode, launch: () -> Boolean): Boolean {
        finish()
        lastFrame = if (way == Way.EMULATION) Long.MAX_VALUE else if (wanted == Mode.PLAYING) saved.readLines().mapNotNull { it.substringBefore(' ').toLongOrNull() }.maxOrNull() ?: 0L else 0L
        ask(wanted)
        val started = try {
            launch()
        } finally {
            // the game runs already, and the next start takes the line out first
            try { ask(Mode.OFF) } catch (_: IOException) {}
        }
        if (started) mode = wanted
        return started
    }

    fun playing(frame: Long) = mode == Mode.PLAYING && frame <= lastFrame

    /**
     * The recording is what was pressed until now. Also when the game ends, or a saved moment takes its place. False when
     * it could not be saved.
     */
    @Synchronized
    fun finish(): Boolean {
        val recorded = mode == Mode.RECORDING
        mode = Mode.OFF
        if (!recorded) return true
        if (way == Way.EMULATION) return EmulatedGame.nativeEndRecording() && underWay.isFile && underWay.renameTo(saved)
        return try {
            // only whole lines: the runtime may be writing one
            replaceFile(saved, underWay.readText().let { it.substring(0, it.lastIndexOf('\n') + 1) }.toByteArray())
            true
        } catch (_: IOException) {
            false
        }
    }

    /** The lines of the switch file that are not ours stay as they are. */
    private fun ask(wanted: Mode) {
        if (way == Way.EMULATION) {
            if (wanted == Mode.RECORDING) underWay.run { parentFile?.mkdirs(); delete() }
            forStart = if (wanted == Mode.OFF) null else (if (wanted == Mode.RECORDING) underWay else saved) to (wanted == Mode.RECORDING)
            return
        }
        val now = if (switches.isFile) switches.readLines() else emptyList()
        val others = now.filterNot { it.startsWith("$RECORD=$FOLDER/") || it.startsWith("$PLAY=$FOLDER/") }
        val next = others + when (wanted) {
            Mode.OFF -> emptyList()
            Mode.RECORDING -> listOf("$RECORD=$FOLDER/${underWay.name}").also { underWay.parentFile?.mkdirs() }
            Mode.PLAYING -> listOf("$PLAY=$FOLDER/${saved.name}")
        }
        when {
            next == now -> {}
            next.isEmpty() -> switches.delete()
            else -> replaceFile(switches, next.joinToString("\n", postfix = "\n").toByteArray())
        }
    }

    private companion object {
        const val FOLDER = "recordings"
        const val RECORD = "ZAKURO_RECORD"
        const val PLAY = "ZAKURO_REPLAY"
    }
}
