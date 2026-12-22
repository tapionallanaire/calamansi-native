package org.calamansi.native3ds

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.net.Uri
import android.os.Build
import android.view.Display
import android.view.Surface
import android.view.View
import android.view.Window
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.json.JSONObject
import java.io.File
import java.io.IOException
import kotlin.concurrent.thread
import kotlin.math.abs

/**
 * Pictures made between the game's own by the shaders of the player's own Lossless.dll. The library is
 * the player's: it is read once on this device, and the copy made for that is deleted.
 */
object FrameGeneration {
    private const val MOST_BYTES = 64L shl 20
    val MULTIPLIERS = intArrayOf(0, 2, 4)
    val FLOWS = intArrayOf(100, 75, 50, 25)

    @Volatile private var importing = false

    private fun dir(ctx: Context) = File(ctx.filesDir, "lsfg")

    fun multiplier(ctx: Context, titleId: String): Int = SettingsStore.of(ctx).run { number("fg", titleId, docked(titleId)) }

    private fun flow(ctx: Context, titleId: String): Int = SettingsStore.of(ctx).run { number("fg_flow", titleId, docked(titleId)) }

    /** Tells the renderer what the player chose for this game, before it starts or while it runs. */
    fun configure(ctx: Context, titleId: String) {
        // a copy an import that was cut short left behind
        if (!importing) File(dir(ctx), "Lossless.dll").delete()
        NativeBridge.nativeSetFrameGeneration(multiplier(ctx, titleId), flow(ctx, titleId), dir(ctx).path)
    }

    /** The refresh rate the panel should run at: two pictures for each frame of the game take 120 Hz. */
    fun panelRate(multiplier: Int): Float = if (multiplier == 4) 120f else 60f

    /** The mode of the panel's own size nearest [rate], which an app's request may pick. */
    fun nearestMode(modes: List<Triple<Int, Long, Float>>, size: Long, rate: Float): Int? =
        modes.filter { it.second == size }.minByOrNull { abs(it.third - rate) }?.first

    fun preferPanel(ctx: Context, titleId: String, window: Window, display: Display?, surface: Surface?) {
        val rate = panelRate(if (NativeBridge.nativeFrameGenerationReady(dir(ctx).path)) multiplier(ctx, titleId) else 0)
        val current = display?.mode
        if (current != null) {
            val size = { mode: Display.Mode -> mode.physicalWidth.toLong() shl 32 or mode.physicalHeight.toLong() }
            nearestMode(display.supportedModes.map { Triple(it.modeId, size(it), it.refreshRate) }, size(current), rate)?.let { id ->
                window.attributes = window.attributes.apply { preferredDisplayModeId = id }
            }
        }
        if (rate == 60f) {
            surface?.let(BottomDisplayHelper::voteThreeDsFrameRate)
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && surface?.isValid == true) {
            surface.setFrameRate(2 * 59.8312f, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
    }

    private var lastNotice = ""

    /** What the running game's frame generation has to say, once. */
    fun tell(act: Activity, stats: JSONObject) {
        val notice = stats.optJSONObject("frame_generation")?.optString("notice", "").orEmpty()
        if (notice != lastNotice && notice.isNotEmpty()) Toast.makeText(act, notice, Toast.LENGTH_LONG).show()
        lastNotice = notice
    }

    /** The side panel's rows. [changed] applies the choice to the running game. */
    fun rows(act: ComponentActivity, titleId: String, changed: () -> Unit, rebuild: () -> Unit): List<View> {
        val ready = NativeBridge.nativeFrameGenerationReady(dir(act).path)
        val multiplier = multiplier(act, titleId)
        val flow = flow(act, titleId)
        fun put(id: String, value: Int) {
            SettingsStore.of(act).run { set(SettingsTable[id], titleId, docked(titleId), value) }
            changed()
            rebuild()
        }
        val rows = mutableListOf<View>()
        if (ready) {
            rows += CalamansiTheme.settingRow(
                act,
                "Frame Generation",
                if (multiplier == 4) "Smoother top screen, with more input delay. 4× needs the panel at 120 Hz"
                else "Smoother top screen in 30 FPS games, with more input delay. Text can smear",
                if (multiplier == 0) "OFF" else "$multiplier×",
            ) { put("fg", next(MULTIPLIERS, multiplier)) }
            if (multiplier != 0) {
                rows += CalamansiTheme.settingRow(
                    act,
                    "Motion Detail",
                    "Lower takes less of the GPU and follows fast motion less closely",
                    "$flow%",
                ) { put("fg_flow", next(FLOWS, flow)) }
            }
        }
        rows += CalamansiTheme.settingRow(
            act,
            if (ready) "Import Lossless.dll Again" else "Import Lossless.dll",
            "Frame generation uses the shaders of your own copy of Lossless Scaling. The file stays on this device and is deleted once read",
            when {
                importing -> "READING"
                ready -> "IMPORTED"
                else -> "CHOOSE"
            },
        ) {
            if (!importing) pick(act) { changed(); rebuild() }
        }
        return rows
    }

    fun next(choices: IntArray, current: Int): Int = choices[(choices.indexOf(current) + 1) % choices.size]

    /** Asks for the player's Lossless.dll and reads it. */
    fun pick(act: ComponentActivity, done: () -> Unit) {
        var launcher: ActivityResultLauncher<Array<String>>? = null
        launcher = act.activityResultRegistry.register("lossless", ActivityResultContracts.OpenDocument()) { uri ->
            launcher?.unregister()
            if (uri != null) import(act, uri, done)
        }
        try {
            launcher.launch(arrayOf("*/*"))
        } catch (_: ActivityNotFoundException) {
            launcher.unregister()
            Toast.makeText(act, "This device has no file picker", Toast.LENGTH_LONG).show()
        }
    }

    private fun import(act: Activity, uri: Uri, done: () -> Unit) {
        importing = true
        Toast.makeText(act, "Reading Lossless.dll...", Toast.LENGTH_SHORT).show()
        val app = act.applicationContext
        thread(name = "lossless import") {
            val copy = File(dir(app).apply { mkdirs() }, "Lossless.dll")
            val error = try {
                app.contentResolver.openInputStream(uri).use { from ->
                    if (from == null) throw IOException("the file can't be opened")
                    copy.outputStream().use { to -> copyAtMost(from, to, MOST_BYTES) }
                }
                NativeBridge.nativeImportLossless(copy.path, dir(app).path)
            } catch (e: IOException) {
                e.message ?: "the file can't be read"
            } catch (e: SecurityException) {
                "the file can't be opened"
            } finally {
                copy.delete()
            }
            importing = false
            act.runOnUiThread {
                val said = if (error.isEmpty()) "Frame generation is ready. Turn it on for each game."
                else "Import failed: $error. Choose Lossless.dll from your own Lossless Scaling folder."
                Toast.makeText(app, said, Toast.LENGTH_LONG).show()
                if (!act.isDestroyed) done()
            }
        }
    }

    fun copyAtMost(from: java.io.InputStream, to: java.io.OutputStream, most: Long) {
        val buffer = ByteArray(1 shl 16)
        var total = 0L
        while (true) {
            val read = from.read(buffer)
            if (read < 0) return
            total += read
            if (total > most) throw IOException("the file is too large to be Lossless.dll")
            to.write(buffer, 0, read)
        }
    }
}
