package org.calamansi.native3ds.home

import android.content.Context
import android.graphics.Bitmap
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.GameFolders.Found
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ShortBuffer

/** The emulation's folder in a folder of saves (`GameKey.dataDir`): `user_folder` in crates/ctr-android/src/emulated.rs. */
internal fun emulationDir(saveRoot: File) = File(saveRoot, "emulation")

/**
 * The game files as the emulation reads them, in every format it takes, and the titles installed for it. Only asked
 * while emulation works. Native side: crates/ctr-android/src/library.rs. All but [known] read files: not on the main thread.
 */
object LibraryBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    /** The emulation's own folder with its console and what is installed in it; a ROM hack has one of its own. */
    fun userDir(context: Context, key: String = ""): File = emulationDir(GameKey.dataDir(context, key))

    private fun user(context: Context) = userDir(context).path
    private fun cache(context: Context) = File(context.filesDir, "library.bin").path

    /** What [files] are, and the installed titles. A file only native play may understand is looked at by its header. */
    fun scan(context: Context, files: List<File>): List<Found> =
        GameFolders.merge(files, JSONArray(nativeScan(user(context), cache(context), JSONArray(files.map { it.path }).toString())))

    /** What the last [scan] found, at once. */
    fun known(context: Context): List<Found> = GameFolders.merge(emptyList(), JSONArray(nativeKnown(user(context), cache(context))))

    /** Null when [file] is no game. */
    fun read(context: Context, file: File): Found? =
        GameFolders.merge(listOf(file), JSONArray(listOfNotNull(nativeRead(user(context), file.path)?.let(::JSONObject)))).firstOrNull()

    fun picture(context: Context, file: File): Bitmap? = nativeIcon(user(context), file.path)?.let { pixels ->
        Bitmap.createBitmap(48, 48, Bitmap.Config.RGB_565).apply { copyPixelsFromBuffer(ShortBuffer.wrap(pixels)) }
    }

    /** The file of the installed title [titleId], null when it is not installed. */
    fun program(context: Context, titleId: String): File? = nativeProgram(user(context), titleId.toLong(16)).ifEmpty { null }?.let(::File)

    /** Installs the .cia [file] in [user]. What went wrong, for the player, or null. "stopped" when [install] was stopped. */
    fun install(user: File, file: File, compress: Boolean): String? = nativeInstall(user.path, file.path, compress).ifEmpty { null }

    fun uninstall(user: File, titleId: String): Boolean = nativeUninstall(user.path, titleId.toLong(16))

    /** Bytes of the shaders the emulation keeps for a game. */
    fun shaderCache(context: Context, key: String, delete: Boolean = false): Long =
        nativeShaderCache(userDir(context, key).path, GameKey.programId(key).toLong(16), delete)

    // ---- what comes with the app, or is downloaded for all games ----

    /** `included_mods` in library.rs, as JSON. */
    fun includedMods(context: Context, key: String): String = nativeIncludedMods(context.filesDir.path, GameKey.programId(key).toLong(16))

    /** The screen effects that were downloaded, null when this build of the app can't draw any. */
    fun effects(context: Context): List<String>? =
        nativeEffects(context.filesDir.path)?.let(::JSONArray)?.let { list -> List(list.length(), list::getString) }

    /** What went wrong, or null. */
    fun downloadEffects(context: Context): String? = nativeDownloadEffects(context.filesDir.path, context.cacheDir.path).ifEmpty { null }

    /** Runs an [install] or [downloadEffects] and tells [progress] five times a second how far it is, in thousandths. */
    fun <T> following(progress: (Int) -> Unit, stops: () -> Boolean, work: () -> T): T {
        val watch = Thread({
            try {
                while (true) {
                    Thread.sleep(200)
                    progress(nativeInstallProgress(stops()))
                }
            } catch (_: InterruptedException) {
                // it is through
            }
        }, "progress")
        watch.start()
        return try {
            work()
        } finally {
            watch.interrupt()
            watch.join()
        }
    }

    private external fun nativeIncludedMods(files: String, titleId: Long): String
    private external fun nativeEffects(files: String): String?
    private external fun nativeDownloadEffects(files: String, cache: String): String
    private external fun nativeShaderCache(user: String, titleId: Long, delete: Boolean): Long
    private external fun nativeScan(user: String, cache: String, paths: String): String
    private external fun nativeRead(user: String, path: String): String?
    private external fun nativeKnown(user: String, cache: String): String
    private external fun nativeIcon(user: String, path: String): ShortArray?
    private external fun nativeProgram(user: String, titleId: Long): String
    private external fun nativeInstall(user: String, path: String, compress: Boolean): String
    private external fun nativeInstallProgress(stop: Boolean): Int
    private external fun nativeUninstall(user: String, titleId: Long): Boolean
}
