package org.calamansi.native3ds

import android.app.Activity
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Environment
import android.os.StatFs
import android.provider.MediaStore
import android.util.Log
import android.widget.Toast
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.TimeUnit

/**
 * Text reports for bug reports, saved to Download/CalamansiNative: the app, device and settings, the game's flight log
 * and this app's own logcat lines. Paths on the player's storage, their PC's name and addresses are taken out. Nothing
 * is sent anywhere.
 */
object LogExport {
    private const val FOLDER = "CalamansiNative"
    private const val LOGCAT_LINES = "3000"
    private const val LOGCAT_BYTES = 1 shl 20

    private const val STORAGE = "/(?:storage|sdcard|mnt)/"
    private val rules = listOf(
        // content links carry folder names; so do paths, and a file's name often says whose it is
        Regex("(?:content|file)://[^\\s\"'<>]*") to "<link>",
        Regex("$STORAGE[^\\r\\n\"']*?(\\.(?:3ds|cci|cxi|cia|zip|7z|png|json|txt|so))(?![A-Za-z0-9])", RegexOption.IGNORE_CASE) to "<path>$1",
        Regex("$STORAGE[^\\r\\n\"',;:()|]*") to "<path>",
        Regex("\\b(?:10|192\\.168|172\\.(?:1[6-9]|2\\d|3[01]))(?:\\.\\d{1,3}){2,3}\\b") to "<address>",
        Regex("\\b[A-Z2-7]{7}(?:-[A-Z2-7]{7}){7}\\b") to "<device ID>",
    )

    /** [text] without the player's paths, links and addresses, and without the [names] given. */
    fun redact(text: String, names: List<String> = emptyList()): String {
        val clean = rules.fold(text) { t, (pattern, to) -> pattern.replace(t, to) }
        return names.filter { it.length > 2 }.fold(clean) { t, name -> t.replace(name, "<name>", ignoreCase = true) }
    }

    /** App, device, chip and system, a line each. */
    fun deviceLines(context: Context): String {
        val info = context.packageManager.getPackageInfo(context.packageName, 0)
        val soc = if (Build.VERSION.SDK_INT >= 31) "${Build.SOC_MANUFACTURER} ${Build.SOC_MODEL}" else Build.HARDWARE
        return "app ${info.packageName} ${info.versionName} (${info.longVersionCode})\n" +
            "device ${Build.MANUFACTURER} ${Build.MODEL}, chip $soc, Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})\n" +
            "build ${Build.FINGERPRINT}\n"
    }

    /** What the app shows about the device and, with a game running, its [stats]: GPU, driver and every active setting. */
    fun diagnostics(context: Context, stats: JSONObject?): String = buildString {
        append(deviceLines(context))
        @Suppress("DEPRECATION")
        val vulkan = context.packageManager.systemAvailableFeatures
            .firstOrNull { it.name == PackageManager.FEATURE_VULKAN_HARDWARE_VERSION }?.version ?: 0
        append("system Vulkan ${vulkan shr 22}.${vulkan shr 12 and 0x3ff}\n")
        append("free storage ${Sizes.text(StatFs(context.filesDir.path).availableBytes)}\n")
        val driver = appPrefs(context).getString("custom_driver_path", "").orEmpty()
        append("driver ${if (driver.isBlank()) "system" else driver.substringAfterLast('/')}\n")
        append("builder ${NativeBridge.nativeJudgeDeviceJson()}\n")
        if (stats == null) return@buildString
        for (key in stats.keys()) if (key != "active_switches") append("$key ${stats.opt(key)}\n")
        val switches = stats.optJSONArray("active_switches") ?: return@buildString
        for (i in 0 until switches.length()) {
            val s = switches.getJSONObject(i)
            append("switch ${s.optString("key")}=${s.optString("value")} (${s.optString("source")})\n")
        }
    }

    /** The player's Save log: everything, now. Blocking; says where it went. */
    @Throws(IOException::class)
    fun saveNow(context: Context, stats: JSONObject?): String {
        val flight = FlightLog.read(GameSession.ring(context).path)
        return save(context, "log", "saved by the player", diagnostics(context, stats) + "\n" + flight + "\n---- logcat ----\n" + logcat())
    }

    /** [saveNow] off the UI thread, with a toast that says where it went or what went wrong. */
    fun saveInBackground(activity: Activity, stats: JSONObject?) {
        val app = activity.applicationContext
        Thread({
            val said = runCatching { "Saved to ${saveNow(app, stats)}" }.getOrElse {
                Log.w("CalamansiNative", "Saving a log", it)
                "The log was not saved: ${it.message}"
            }
            app.mainExecutor.execute { Toast.makeText(app, said, Toast.LENGTH_LONG).show() }
        }, "save log").start()
    }

    /** Saves [body] as Download/CalamansiNative/calamansi-native_<kind>_<time>.txt. Blocking; says where it went. */
    @Throws(IOException::class)
    fun save(context: Context, kind: String, reason: String, body: String): String {
        val now = Date()
        val text = "Calamansi Native report: $reason\n" +
            "Saved ${SimpleDateFormat("yyyy-MM-dd HH:mm:ss z", Locale.ROOT).format(now)}. Flight log times are UTC.\n" +
            "Paths on your storage are removed; game titles and settings remain. Nothing was sent anywhere.\n\n$body"
        return publish(context, "${fileName(kind, now)}.txt", "text/plain", redact(text, ownNames(context)).toByteArray())
    }

    fun fileName(kind: String, at: Date): String =
        "calamansi-native_${kind}_${SimpleDateFormat("yyyy-MM-dd_HHmmss", Locale.ROOT).format(at)}"

    /** Names the player or their devices go by that the log can hold. */
    private fun ownNames(context: Context): List<String> {
        val hub = context.getSharedPreferences("save_sync", Context.MODE_PRIVATE).getString("hub_name", null)
        val device = android.provider.Settings.Global.getString(context.contentResolver, android.provider.Settings.Global.DEVICE_NAME)
        return listOfNotNull(hub, device?.takeIf { it != Build.MODEL })
    }

    /** An app can read its own log without any permission; its processes share it. */
    fun logcat(): String = try {
        val process = ProcessBuilder("logcat", "-d", "-b", "main,system,crash", "-t", LOGCAT_LINES).redirectErrorStream(true).start()
        val out = ByteArrayOutputStream()
        process.inputStream.use { input ->
            val buffer = ByteArray(8192)
            while (out.size() < LOGCAT_BYTES) {
                val n = input.read(buffer)
                if (n < 0) break
                out.write(buffer, 0, n)
            }
        }
        if (!process.waitFor(5, TimeUnit.SECONDS)) process.destroy()
        out.toString("UTF-8")
    } catch (e: IOException) {
        "(no logcat: ${e.message})\n"
    }

    /** Puts a file in Download/CalamansiNative. Until it is published a file there is invisible, so that is checked. */
    @Throws(IOException::class)
    fun publish(context: Context, name: String, mime: String, bytes: ByteArray): String {
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/$FOLDER")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IOException("Downloads refused the file")
        try {
            resolver.openOutputStream(uri, "w")?.use { it.write(bytes) } ?: throw IOException("Downloads gave no file to write")
            val published = resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
            if (published != 1) throw IOException("Downloads did not publish $name ($published rows updated)")
        } catch (e: Exception) {
            runCatching { resolver.delete(uri, null, null) }
            throw e
        }
        return "Download/$FOLDER/$name"
    }
}

object Sizes {
    fun text(bytes: Long): String =
        if (bytes >= 1L shl 30) "%.1f GB".format(Locale.US, bytes / (1L shl 30).toDouble()) else "%.0f MB".format(Locale.US, bytes / (1L shl 20).toDouble())
}
