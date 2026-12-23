package org.calamansi.native3ds.emulation

import android.app.AlertDialog
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import kotlin.concurrent.thread

/**
 * What only a game in emulation needs of the native side (crates/ctr-android/src/emulation.rs). For everything that both
 * ways of playing have, `NativeBridge` goes to the one that runs.
 */
internal object EmulatedGame {
    init {
        System.loadLibrary("calamansi_native")
    }

    /** Plays the game, in place of the one that runs. Blocks while it loads. As `nativeStartSession` answers. */
    external fun nativeStart(start: String): String
    external fun nativeSetSettings(settings: String)

    /** The next thing the game shows or asks, null for nothing. While it loads as well. */
    external fun nativeNextAsk(): String?
    external fun nativeAnswer(ask: String, answer: Int)

    /** The picture for the game's camera, four bytes for each pixel. Null for none. */
    external fun nativeAnswerPicture(rgba: ByteArray?, width: Int, height: Int)
    external fun nativeAmiibo(path: String)

    /** Where the moments of this way are, for `StateFiles`. The same folder as in crates/ctr-android/src/emulated.rs. */
    fun momentsRoot(saveRoot: String) = File(saveRoot, "emulation")

    /** For [nativeStart]. [scale] is another resolution than the settings have, null for theirs. */
    fun start(context: Context, tid: String, name: String, dump: String, saveRoot: String, driver: String, docked: Boolean, scale: Int?, swap: Boolean): String {
        val settings = JSONObject(EmulationSettings.of(SettingsStore.of(context), tid, docked))
        if (scale != null) settings.put("resolution_factor", scale)
        return nativeStart(
            JSONObject()
                .put("dump", dump)
                .put("saveRoot", saveRoot)
                .put("titleId", GameKey.programId(tid))
                .put("titleName", name)
                .put("driver", driver)
                .put("files", context.filesDir.path)
                .put("cache", context.cacheDir.path)
                .put("libraries", context.applicationInfo.nativeLibraryDir)
                .put("apiLevel", Build.VERSION.SDK_INT)
                .put("settings", settings)
                .put("swap", swap)
                .toString(),
        )
    }

    /** Asks for the file of an amiibo and holds it to the console. */
    fun pickAmiibo(act: ComponentActivity) = Picks.file(act) { uri ->
        thread(name = "amiibo") {
            val error = try {
                // the game writes to its amiibo, so the player's own file is used where it can be reached by its path
                val own = Picks.path(act, uri)?.takeIf { it.canRead() && it.canWrite() }
                val bytes = act.contentResolver.openInputStream(uri)?.use { it.readNBytesUpTo(AMIIBO_BYTES + 1) } ?: throw IOException("it can't be opened")
                if (bytes.size > AMIIBO_BYTES) throw IOException("it is too big")
                nativeAmiibo((own ?: File(act.filesDir, "amiibo.bin").apply { writeBytes(bytes) }).path)
                null
            } catch (e: IOException) {
                e.message
            } catch (e: SecurityException) {
                e.message
            }
            if (error != null) act.runOnUiThread { Toasts.makeText(act, "This is not an amiibo file: $error", 1).show() }
        }
    }

    private fun java.io.InputStream.readNBytesUpTo(most: Int): ByteArray {
        val out = ByteArray(most)
        var size = 0
        while (size < most) {
            val read = read(out, size, most - size)
            if (read < 0) break
            size += read
        }
        return out.copyOf(size)
    }

    private const val AMIIBO_BYTES = 540
}

/** Shows what a game in emulation says and asks, beside its keyboard. On the main thread. [starting] gets a line while it loads. */
internal class EmulationAsks(private val act: ComponentActivity, private val starting: (String) -> Unit) {
    private val handler = Handler(Looper.getMainLooper())
    private var dialog: AlertDialog? = null
    private val look = object : Runnable {
        override fun run() {
            while (true) show(JSONObject(EmulatedGame.nativeNextAsk() ?: break))
            handler.postDelayed(this, LOOK_MS)
        }
    }

    fun follow() {
        handler.post(look)
    }

    fun stop() {
        handler.removeCallbacks(look)
        dialog?.dismiss()
        dialog = null
    }

    private fun show(ask: JSONObject) {
        fun answer(answer: Int) = EmulatedGame.nativeAnswer(ask.getString("ask"), answer)
        val sheet = Sheet(act)
        when (ask.getString("ask")) {
            "close" -> {
                dialog?.dismiss()
                dialog = null
                return
            }
            "say" -> return Toasts.makeText(act, ask.getString("text"), 1).show()
            "progress" -> return starting(startingText(if (ask.isNull("percent")) null else ask.getInt("percent")))
            "picture" -> return pickPicture()
            "mii" -> {
                val names = ask.getJSONArray("names").let { list -> List(list.length(), list::getString) }
                var chosen = ask.optInt("initial").coerceIn(0, maxOf(names.lastIndex, 0))
                sheet.setTitle(ask.optString("title").ifBlank { "Choose a Mii" })
                    .setSingleChoiceItems(names.toTypedArray(), chosen) { _, which -> chosen = which }
                    .setPositiveButton("OK") { _, _ -> answer(if (names.isEmpty()) -1 else chosen) }
                if (ask.getBoolean("cancel")) sheet.setNegativeButton("Cancel") { _, _ -> answer(-1) }
            }
            "error" -> {
                val code = ask.optString("code").takeUnless { ask.isNull("code") }
                sheet.setTitle("The game had an error")
                    .setMessage((if (code == null) "" else "It gives the number $code. ") + "You can try to go on, but the game may not work right.")
                    .setPositiveButton("Go on") { _, _ -> answer(1) }
                    .setNegativeButton("Stop game") { _, _ -> answer(0) }
            }
            "shaders" -> sheet.setTitle("The game stopped last time")
                .setMessage("It happened while its shaders were read. Going on makes them again, so the game may stutter for a while.")
                .setPositiveButton("Go on") { _, _ -> answer(1) }
                .setNegativeButton("Stop game") { _, _ -> answer(0) }
        }
        dialog?.dismiss()
        dialog = sheet.setCancelable(false).show().also { it.window?.let(PadFocus::watch) }
    }

    private fun pickPicture() = Picks.pick(act, ActivityResultContracts.GetContent(), "image/*") { uri ->
        thread(name = "camera picture") {
            val picture = uri?.let(::read)
            if (picture == null) return@thread EmulatedGame.nativeAnswerPicture(null, 0, 0)
            val bytes = ByteBuffer.allocate(picture.byteCount)
            picture.copyPixelsToBuffer(bytes)
            EmulatedGame.nativeAnswerPicture(bytes.array(), picture.width, picture.height)
        }
    }

    /** Not much bigger than a game takes. */
    private fun read(uri: Uri): Bitmap? = try {
        fun decode(options: BitmapFactory.Options) = act.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, options) }
        val size = BitmapFactory.Options().apply { inJustDecodeBounds = true }.also(::decode)
        decode(BitmapFactory.Options().apply { inSampleSize = sample(size.outWidth, size.outHeight) })
            ?.let { if (it.config == Bitmap.Config.ARGB_8888) it else it.copy(Bitmap.Config.ARGB_8888, false) }
    } catch (e: IOException) {
        Log.w("CalamansiNative", "The picture can't be read", e)
        null
    } catch (e: SecurityException) {
        Log.w("CalamansiNative", "The picture can't be read", e)
        null
    }

    companion object {
        private const val LOOK_MS = 100L

        fun startingText(percent: Int?) = if (percent == null) "Starting the game…" else "Starting the game… $percent %"

        /** By how much a picture can shrink and still fill the camera's 640x480. A power of two, as Android wants it. */
        fun sample(width: Int, height: Int): Int {
            var by = 1
            while (width / (by * 2) >= 640 && height / (by * 2) >= 480) by *= 2
            return by
        }
    }
}
