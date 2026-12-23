package org.calamansi.native3ds.emulation

import android.app.AlertDialog
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.BatteryManager
import android.os.Build
import android.os.FileObserver
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Display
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

    external fun nativeEndRecording(): Boolean
    external fun nativeSetBattery(percent: Int, charging: Boolean)
    external fun nativeSetDisplay(second: Boolean, active: Float, highest: Float)

    /** How often the game's displays show a picture, and how often they could. [second] is null while there is none. */
    fun tellRates(main: Display?, second: Display?) {
        for ((display, isSecond) in listOf(main to false, second to true)) {
            val mode = display?.mode
            val same = display?.supportedModes?.filter { it.physicalWidth == mode?.physicalWidth && it.physicalHeight == mode.physicalHeight }.orEmpty()
            nativeSetDisplay(isSecond, mode?.refreshRate ?: 0f, same.maxOfOrNull { it.refreshRate } ?: 0f)
        }
    }

    /** For [nativeStart]. [scale] is another resolution than the settings have, null for theirs. */
    fun start(context: Context, tid: String, name: String, dump: String, saveRoot: String, driver: String, docked: Boolean, scale: Int?, swap: Boolean, recording: Pair<File, Boolean>?): String {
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
                .put("recording", recording?.let { (file, records) -> JSONObject(mapOf("path" to file.path, "records" to records)) })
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
                giveBack?.stopWatching()
                giveBack = null
                nativeAmiibo((own ?: copyOf(act, uri, bytes)).path)
                null
            } catch (e: IOException) {
                e.message
            } catch (e: SecurityException) {
                e.message
            }
            if (error != null) act.runOnUiThread { Toasts.makeText(act, "This is not an amiibo file: $error", 1).show() }
        }
    }

    /** While a copy of an amiibo is used. Android stops one that nobody holds. */
    @Volatile
    private var giveBack: FileObserver? = null

    /** A file in place of one that has no path. What the game writes to it goes to the player's own. */
    private fun copyOf(act: ComponentActivity, uri: Uri, bytes: ByteArray): File {
        val copy = File(act.filesDir, "amiibo/amiibo.bin").apply { parentFile!!.mkdirs(); writeBytes(bytes) }
        giveBack = object : FileObserver(copy.parentFile!!, CLOSE_WRITE or MOVED_TO) {
            override fun onEvent(event: Int, name: String?) {
                if (name != copy.name) return
                try {
                    (act.contentResolver.openOutputStream(uri, "wt") ?: throw IOException("it can't be opened")).use { it.write(copy.readBytes()) }
                } catch (e: Exception) { // whatever the app that has the file thinks of it
                    Log.w("CalamansiNative", "The amiibo was not written back", e)
                    act.runOnUiThread { Toasts.makeText(act, "What the game wrote to the amiibo could not be saved in your file: ${e.message}", 1).show() }
                }
            }
        }.apply { startWatching() }
        return copy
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

/** Shows what a game in emulation says and asks, beside its keyboard, and tells it of the battery. On the main thread. */
internal class EmulationAsks(private val act: ComponentActivity, private val host: Host) {
    interface Host {
        /** A line while the game loads. */
        fun starting(says: String)

        /** The pictures a second that the game wants from the display. */
        fun rate(rate: Float)

        /** The recording that was made or played is over. */
        fun recorded()
    }

    private val handler = Handler(Looper.getMainLooper())
    private var dialog: AlertDialog? = null
    private val look = object : Runnable {
        override fun run() {
            while (true) show(JSONObject(EmulatedGame.nativeNextAsk() ?: break))
            handler.postDelayed(this, LOOK_MS)
        }
    }

    private val battery = object : BroadcastReceiver() {
        override fun onReceive(context: Context, status: Intent) {
            val (level, scale) = status.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) to status.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
            if (level >= 0 && scale > 0) EmulatedGame.nativeSetBattery(level * 100 / scale, status.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0)
        }
    }

    fun follow() {
        handler.post(look)
        act.registerReceiver(battery, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) // the last one comes at once
    }

    fun stop() {
        act.unregisterReceiver(battery)
        handler.removeCallbacks(look)
        dialog?.dismiss()
        dialog = null
    }

    internal fun show(ask: JSONObject) {
        fun answer(answer: Int) = EmulatedGame.nativeAnswer(ask.getString("ask"), answer)
        val sheet = Sheet(act)
        when (ask.getString("ask")) {
            "close" -> {
                dialog?.dismiss()
                dialog = null
                return
            }
            "rate" -> return host.rate(ask.getDouble("rate").toFloat())
            "recorded" -> return host.recorded()
            "say" -> return Toasts.makeText(act, ask.getString("text"), 1).show()
            "progress" -> return host.starting(startingText(if (ask.isNull("percent")) null else ask.getInt("percent")))
            "picture" -> return pickPicture()
            "mii" -> {
                val names = ask.getJSONArray("names").let { list -> List(list.length(), list::getString) }
                var chosen = ask.optInt("initial").coerceIn(0, maxOf(names.lastIndex, 0))
                sheet.setTitle(ask.optString("title").ifBlank { "Choose a Mii" })
                    .setSingleChoiceItems(names.toTypedArray(), chosen) { list, which ->
                        // a pad's confirm on the chosen one is the OK, as in the console's own selector
                        val ok = (list as AlertDialog).takeIf { which == chosen && !it.listView.isInTouchMode }?.getButton(AlertDialog.BUTTON_POSITIVE)
                        chosen = which
                        ok?.performClick()
                    }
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
        dialog = sheet.startOnConfirm().setCancelable(false).show().also { it.window?.let(PadFocus::watch) }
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
