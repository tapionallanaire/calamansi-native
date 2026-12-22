package org.calamansi.native3ds.settings

import android.app.Activity
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.GpuDriverDownloader
import org.calamansi.native3ds.ShaderPrecompile
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Ui
import java.io.File

/** The page for the graphics driver: the device's own, the ones that were added, and where to get more. */
object DriverPage {
    private const val PREF = "custom_driver_path"
    private const val OWN = "The device's own"

    fun chosen(act: Activity): String = file(act)?.let(::name) ?: OWN

    private fun file(act: Activity): File? = appPrefs(act).getString(PREF, "").orEmpty().takeIf { it.isNotEmpty() }?.let(::File)?.takeIf { it.isFile }

    private fun name(file: File) = file.nameWithoutExtension.replace('_', ' ')

    fun open(act: Activity, changed: () -> Unit = {}) {
        ColumnPage(act, "Graphics driver", "Another driver can fix or speed up games on Snapdragon devices. If games look wrong or stop with one, go back to the device's own.", changed) { column ->
            fun use(path: String) {
                if (appPrefs(act).getString(PREF, "") != path) {
                    appPrefs(act).edit().putString(PREF, path).apply()
                    Seams.home.rescan(act)
                    remakeShaders(act)
                }
                draw()
            }
            val now = file(act)
            fun driver(name: String, says: String?, path: String, on: Boolean) = line(act, "driver", name, says) { use(path) }.also {
                it.tag(act, if (on) "In use" else null, false)
                it.view.isSelected = on
            }
            column.card("Drivers", listOf(driver(OWN, "Works on every device.", "", now == null)) +
                GpuDriverDownloader.listInstalled(act).map { driver(name(it), null, it.absolutePath, it == now) })
            column.card("Get another", listOfNotNull(
                line(act, "download", "Download", "From the people who make them, on GitHub.") { GpuDriverDownloader.showDownloadDialog(act) { use(it.zipFile.absolutePath) } },
                line(act, "folder", "From a file", "A driver .zip you already have.") {
                    pick(act, ActivityResultContracts.OpenDocument(), arrayOf("*/*")) { uri ->
                        if (uri != null) GpuDriverDownloader.importFromUri(act, uri) { use(it.zipFile.absolutePath) }
                    }
                }.takeIf { act is ComponentActivity },
            ))
            Ui.add(column, Ui.small(act, "A game uses the driver from its next start. Its shaders are made again first, which can take a while."), 12)
        }.show()
    }

    /** Shaders are made for one driver: the built games get theirs for this one, in the background. */
    private fun remakeShaders(act: Activity) {
        val app = act.applicationContext
        ShaderPrecompile.stopThen {
            background(act, {
                File(app.filesDir, "builds").listFiles().orEmpty().filter { File(it, "manifest.json").isFile }
                    .map { ShaderPrecompile.game(app, it.name, gameName(app, it.name)) }
            }) { ShaderPrecompile.enqueue(app, it) }
        }
    }
}
