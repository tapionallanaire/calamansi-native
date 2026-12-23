package org.calamansi.native3ds.home

import android.content.Context
import org.calamansi.native3ds.DumpHeader
import org.calamansi.native3ds.appPrefs
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale
import java.util.Optional
import java.util.concurrent.ConcurrentHashMap

/** The folders the app looks for games in, and what is in them. */
object GameFolders {
    /** The folders, one a line. Not set until the player changes them: then [defaults] is asked each time, so a new card counts. */
    const val PREF = "game_folders"
    private const val DEPTH = 3

    /** A 3DS game file. [titleId] is null when its header doesn't say. The rest only the emulation's reader tells. */
    class Found(
        val path: String, val bytes: Long, val changed: Long, val titleId: String?, val encrypted: Boolean,
        /** As the game calls itself, "" when it doesn't. */
        val name: String = "",
        /** It was read whole: it is a game, and the one its title ID says. */
        val told: Boolean = false,
        /** A .cia, which emulation starts only once it is installed. */
        val packed: Boolean = false,
        /** Not one of the player's files: the copy installed for emulation. */
        val installed: Boolean = false,
    ) {
        /** Whether a build for native play can be made from it. */
        val builds: Boolean get() = !installed && isGameFile(File(path).name)
    }

    /** A game with a profile, and the words its file's name has when the header doesn't help. */
    class Known(val tid: String, val words: List<String>)

    class Matched(
        /** By title ID, the files of each game with a profile: the likeliest first. */
        val known: Map<String, List<Found>>,
        /** By title ID, the files of games without one. */
        val others: Map<String, List<Found>>,
    )

    fun list(context: Context): List<File> =
        appPrefs(context).getString(PREF, null)?.lines()?.filter { it.isNotBlank() }?.map(::File) ?: defaults(volumes(context))

    fun add(context: Context, folder: File) = write(context, (list(context) + folder).distinctBy(::real))

    /** Forgets a folder, and with it the files found there for games that have no build. */
    fun remove(context: Context, folder: File, builds: File) {
        write(context, list(context).filter { real(it) != real(folder) })
        val under = real(folder) + "/"
        val prefs = appPrefs(context)
        val gone = prefs.all.filter { (key, path) ->
            key.startsWith("dump_") && path is String && real(File(path)).startsWith(under) && !File(builds, "${key.removePrefix("dump_")}/manifest.json").isFile
        }
        prefs.edit().apply { gone.keys.forEach(::remove) }.apply()
    }

    private fun write(context: Context, folders: List<File>) =
        appPrefs(context).edit().putString(PREF, folders.joinToString("\n") { it.path }).apply()

    /** The device's own storage, each card and each USB drive (which Android names only in /storage), the device's own last. */
    fun volumes(context: Context): List<File> {
        val named = context.getExternalFilesDirs(null).filterNotNull().map { File(it.path.substringBefore("/Android/")) }
        val mounted = File("/storage").listFiles().orEmpty().filter { it.isDirectory && it.name != "self" && it.name != "emulated" }
        return (named + mounted).distinct().sortedBy { "/emulated/" in it.path }
    }

    /** Roms/3ds and Roms/n3ds, however they are written. */
    fun defaults(volumes: List<File>): List<File> = volumes.flatMap { it.under("roms") }.flatMap { it.under("3ds", "n3ds") }

    private fun File.under(vararg names: String) = listFiles().orEmpty().filter { it.isDirectory && it.name.lowercase(Locale.ROOT) in names }.sorted()

    /** One name for a file that is reached by two (/sdcard and /storage/emulated/0). */
    fun real(file: File): String = runCatching { file.canonicalPath }.getOrDefault(file.path)

    private val read = ConcurrentHashMap<String, Optional<Found>>()

    /** The games' files in [folders] and the folders in them. Reads their headers: not on the main thread. */
    fun scan(folders: List<File>): List<Found> = files(folders, NATIVE).mapNotNull(::found)

    /** The files with one of these [endings] in [folders]. */
    fun files(folders: List<File>, endings: Set<String>): List<File> = folders.asSequence()
        .flatMap { root ->
            root.walkTopDown().maxDepth(DEPTH).onEnter { it == root || !it.name.startsWith(".") && it.name != "Android" }
        }
        .filter { isGameFile(it.name, endings) && it.isFile }
        .distinctBy(::real)
        .toList()

    /** What native play is built from. */
    val NATIVE = setOf("3ds", "cci", "cxi", "cia")

    /** What emulation reads: also homebrew, and the compressed and bundled files of other emulators. */
    val EMULATED = NATIVE + setOf("app", "3dsx", "elf", "axf", "zcci", "zcxi", "zcia", "z3dsx", "bcci", "bcxi", "bcia")

    fun isGameFile(name: String, endings: Set<String> = NATIVE) = !name.startsWith(".") && name.substringAfterLast('.', "").lowercase(Locale.ROOT) in endings

    internal fun merge(files: List<File>, rows: JSONArray): List<Found> {
        val told = (0 until rows.length()).map(rows::getJSONObject).associateBy { it.getString("path") }
        val asked = files.mapTo(HashSet()) { it.path }
        return files.mapNotNull { file -> told[file.path]?.let(::found) ?: if (file.path in told || !isGameFile(file.name)) null else found(file) } +
            told.values.filter { it.getString("path") !in asked }.mapNotNull(::found)
    }

    private fun found(row: JSONObject): Found? {
        if (!row.optBoolean("game", true)) return null
        val file = File(row.getString("path"))
        val id = row.getString("title_id")
        return Found(
            file.path, file.length(), file.lastModified(), if (id == NO_ID) homebrewId(file.name) else id, row.getBoolean("encrypted"),
            name = row.getString("name"), told = true, packed = row.getBoolean("package"), installed = row.getBoolean("installed"),
        )
    }

    private const val NO_ID = "0000000000000000"

    /** Homebrew has no title ID, and the app files what it keeps of a game under one: made from the file's name, so it moves with it. */
    internal fun homebrewId(name: String) = "00000000%08X".format(Locale.ROOT, name.lowercase(Locale.ROOT).hashCode())

    /** What [file] is; null for an update or DLC. */
    fun found(file: File): Found? = read.getOrPut("${file.path}|${file.length()}|${file.lastModified()}") {
        Optional.ofNullable(
            if (file.extension.equals("cia", ignoreCase = true)) {
                DumpHeader.cia(file)?.takeIf { it.isGame }?.let { Found(file.path, file.length(), file.lastModified(), it.titleId, it.encrypted) }
            } else {
                Found(file.path, file.length(), file.lastModified(), DumpHeader.titleId(file), false)
            },
        )
    }.orElse(null)

    /**
     * Which file is which game. The header decides; the name only for a file whose header names no game with a profile, as
     * another region's copy does. A file that names another game with a profile is never taken by its name, and neither is
     * one that emulation can play as the game it is.
     */
    fun match(files: List<Found>, known: List<Known>): Matched {
        val ids = known.mapTo(HashSet()) { it.tid }
        val taken = HashSet<String>()
        val games = known.associate { game ->
            val own = files.filter { it.titleId == game.tid }
            val named = files.filter { f ->
                !f.told && f.titleId !in ids && game.words.isNotEmpty() && File(f.path).name.lowercase(Locale.ROOT).let { n -> game.words.all(n::contains) }
            }
            named.mapTo(taken) { it.path }
            game.tid to own.sortedByDescending { it.changed } + named.sortedByDescending { it.changed }
        }
        val others = files.filter { f -> f.titleId != null && f.titleId !in ids && f.path !in taken && (f.told || f.titleId.startsWith("00040000")) }
        return Matched(games.filterValues { it.isNotEmpty() }, others.sortedByDescending { it.changed }.groupBy { it.titleId!! })
    }

    /** The copies of a game, those of most use first: an encrypted one last, before it one that must be installed or can't be built. */
    fun likeliest(copies: List<Found>, builds: Boolean): List<Found> =
        copies.sortedBy { if (it.encrypted) 2 else if (if (builds) !it.builds else it.packed) 1 else 0 }

    /** A game's name from its file's: without its ending, numbers in front and what stands in brackets. */
    fun nameOf(path: String): String {
        val file = File(path).name.substringBeforeLast('.')
        return file.replace(Regex("\\[[^]]*]|\\([^)]*\\)"), " ").replace('_', ' ').replace(Regex("^\\s*\\d{3,4}\\s*-\\s*"), "")
            .replace(Regex("\\s+"), " ").trim().ifEmpty { file }
    }
}
