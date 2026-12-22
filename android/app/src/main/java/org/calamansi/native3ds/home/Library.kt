package org.calamansi.native3ds.home

import android.content.Context
import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import android.util.Log
import org.calamansi.native3ds.DumpHeader
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.SmdhIconExtractor
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.ui.GameArt
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.Executors

/** The player's games, for the whole app. Read off the main thread; what is public here is used on it. */
object Library {
    private const val TAG = "CalamansiNative"

    /** A game the app has a profile for. */
    class Title(val tid: String, val name: String, val productCode: String, val words: List<String>)

    var games: List<Game> = emptyList()
        private set

    private var known = false
    private val untilKnown = ArrayList<() -> Unit>()

    /** Whether the game folders were looked through since the app started. */
    @Volatile
    var scanned = false
        private set

    /** Whether one of the files needs the console's keys. */
    var encrypted = false
        private set

    /** Called after each load. */
    val listeners = CopyOnWriteArraySet<() -> Unit>()

    private val main = Handler(Looper.getMainLooper())
    private val loader = Executors.newSingleThreadExecutor()
    private val pictures = Executors.newFixedThreadPool(2)
    private val then = ArrayList<() -> Unit>()
    private var queued = false

    /** Every game with a profile, by name. */
    val supported: List<Title> by lazy {
        val all = runCatching { JSONArray(NativeBridge.nativeGetSupportedTitlesJson()) }.onFailure { Log.e(TAG, "Reading the profiles", it) }.getOrDefault(JSONArray())
        (0 until all.length()).map(all::getJSONObject).map { t ->
            val words = t.optJSONArray("search_tokens")
            Title(
                t.getString("title_id_hex").uppercase(Locale.ROOT), t.getString("name"), t.optString("product_code"),
                (0 until (words?.length() ?: 0)).map { words!!.getString(it).lowercase(Locale.ROOT) },
            )
        }.sortedBy { Shelf.plain(it.name) }
    }
    private val ids by lazy { supported.mapTo(HashSet()) { it.tid } }

    fun isSupported(key: String): Boolean = GameKey.programId(key) in ids

    fun find(tid: String): Game? = games.firstOrNull { it.tid.equals(tid, ignoreCase = true) }

    fun buildDir(context: Context, tid: String) = File(context.filesDir, "builds/$tid")

    /** Looks for games again. [done] is called once what was there at the time of the call has been read. */
    fun refresh(context: Context, done: () -> Unit = {}) {
        synchronized(then) {
            then += done
            if (queued) return
            queued = true
        }
        val app = context.applicationContext
        loader.execute {
            val waiting = synchronized(then) {
                queued = false
                then.toList().also { then.clear() }
            }
            if (!scanned) {   // the first time what is known without a look at the folders, so a frontend's start doesn't wait for a slow card
                val first = load(app, emptyList())
                main.post { publish(first) }
            }
            val files = GameFolders.scan(GameFolders.list(app))
            val all = load(app, files)
            main.post {
                encrypted = files.any { it.encrypted }
                scanned = true
                publish(all)
                waiting.forEach { it() }
            }
        }
    }

    private fun publish(all: List<Game>) {
        games = all
        known = true
        listeners.forEach { it() }
        untilKnown.toList().also { untilKnown.clear() }.forEach { it() }
    }

    /** Runs [then] once the games known from before are there: at once, but for the first moment of the app. */
    fun whenKnown(then: () -> Unit) { if (known) then() else untilKnown += then }

    private fun load(app: Context, files: List<GameFolders.Found>): List<Game> {
        val prefs = appPrefs(app)
        val match = GameFolders.match(files, supported.map { GameFolders.Known(it.tid, it.words) })
        val out = ArrayList<Game>()
        val bases = HashMap<String, Game>()
        for (title in supported) {
            val found = match.known[title.tid].orEmpty().map { it.path }
            val build = manifest(app, title.tid)
            val dump = chosen(prefs.getString("dump_${title.tid}", null), title.tid)
                ?: found.firstOrNull()?.also { prefs.edit().putString("dump_${title.tid}", it).apply() }   // SaveTransfer and the next start read it
                ?: build?.optString("dump_path").orEmpty()
            val game = built(app, Game(title.tid, title.name, title.productCode, dumpPath = dump, dumps = found), build)
            bases[title.tid] = game
            if (game.isBuilt || game.outdated.isNotEmpty() || game.hasDump) out += game
        }
        // ROM hacks: the original's profile and file, with a build, saves and settings of their own
        for (key in RomHacks.installed(app)) {
            val base = bases[GameKey.programId(key)] ?: continue
            val dump = prefs.getString("dump_$key", null)?.takeIf { File(it).isFile } ?: base.dumpPath
            out += built(app, base.copy(tid = key, name = RomHacks.name(app, key), hackOf = base.name, dumpPath = dump), manifest(app, key))
        }
        for ((tid, copies) in match.others) {
            val path = prefs.getString("dump_$tid", null)?.takeIf { File(it).isFile } ?: copies.first().path
            out += built(app, Game(tid, GameFolders.nameOf(path), profile = false, dumpPath = path, dumps = copies.map { it.path }), null)
        }
        return out
    }

    /** The file that was chosen or found before, null when it is gone or turned out to be another game with a profile. */
    private fun chosen(path: String?, tid: String): String? {
        val file = path?.takeIf { it.isNotBlank() }?.let(::File)?.takeIf { it.isFile } ?: return null
        val says = GameFolders.found(file)?.titleId ?: DumpHeader.titleId(file)
        return path.takeUnless { says != tid && says in ids }
    }

    private fun manifest(app: Context, tid: String): JSONObject? =
        NativeBridge.nativeGetBuildManifestJson(buildDir(app, tid).absolutePath).takeIf { it.isNotBlank() }?.let { runCatching { JSONObject(it) }.getOrNull() }

    private fun built(app: Context, game: Game, manifest: JSONObject?): Game {
        val library = File(manifest?.optString("library_path").orEmpty())
        return game.copy(
            isBuilt = library.isFile,
            outdated = manifest?.optString("outdated").orEmpty(),
            libBytes = library.length(),
            generatedFiles = manifest?.optInt("generated_files") ?: 0,
            vertexShaders = manifest?.optInt("vertex_shaders_extracted") ?: 0,
            buildSecs = manifest?.optDouble("build_secs", 0.0) ?: 0.0,
            lastPlayedMs = appPrefs(app).getLong("last_played_${game.tid}", 0),
            dumpBytes = File(game.dumpPath).length(),
        )
    }

    /** The game's picture, on the main thread: at once when it was read before, else once it is out of the game's file. */
    fun picture(context: Context, game: Game, show: (Bitmap, now: Boolean) -> Unit) {
        SmdhIconExtractor.getCached(context, game.tid)?.let { return show(it, true) }
        if (game.dumpPath.isEmpty()) return
        val app = context.applicationContext
        pictures.execute {
            val picture = SmdhIconExtractor.extractOrLoad(app, game.tid, game.dumpPath) ?: return@execute
            main.post {
                show(picture, false)
                GameArt.pictureChanged(game.tid)
            }
        }
    }
}
