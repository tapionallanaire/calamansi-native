package org.calamansi.native3ds.home

import android.app.Activity
import org.calamansi.native3ds.content.ContentBridge
import org.calamansi.native3ds.replaceFile
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import kotlin.concurrent.thread

/** The keys of the player's own console, which only encrypted .cia files need. */
object Keys {
    private const val MOST = 256 * 1024
    private val line = Regex("(?im)^\\s*(slot0x[0-9a-f]{2}keyx|generator|common\\d)\\s*=\\s*[0-9a-f]{32}\\s*$")

    fun areKeys(text: String): Boolean = line.containsMatchIn(text)

    fun has(act: Activity): Boolean = ContentBridge.keysFile(act).isFile

    /** Offers to add or take away the file. */
    fun ask(act: Activity, changed: () -> Unit) {
        val sheet = Sheet(act).setTitle("Console keys")
            .setMessage("Encrypted .cia files need the aes_keys.txt of your own console. Other games need no keys.")
            .setPositiveButton(if (has(act)) "Replace the file" else "Choose the file") { _, _ -> add(act, changed) }
            .setNegativeButton("Cancel", null)
        if (has(act)) sheet.setNeutralButton("Remove") { _, _ ->
            Ui.confirmDanger(act, "Remove the console keys?", "Encrypted games can't be built until you add them again.", "Remove") {
                ContentBridge.keysFile(act).delete()
                changed()
            }
        }
        sheet.show()
    }

    fun add(act: Activity, done: () -> Unit) = Picks.file(act) { uri ->
        val app = act.applicationContext
        thread(name = "console keys") {
            val said = runCatching {
                val bytes = app.contentResolver.openInputStream(uri)?.use { input ->
                    val head = ByteArray(MOST)
                    var size = 0
                    while (size < MOST) {
                        val n = input.read(head, size, MOST - size)
                        if (n < 0) break
                        size += n
                    }
                    head.copyOf(size)
                }
                val text = bytes?.let { String(it, Charsets.UTF_8) }.orEmpty()
                if (areKeys(text)) replaceFile(ContentBridge.keysFile(app), text.toByteArray()) else error("That file is not an aes_keys.txt.")
                "Console keys added."
            }
            act.runOnUiThread {
                if (act.isDestroyed) return@runOnUiThread
                Toasts.makeText(act, said.getOrElse { it.message ?: "The file can't be read." }, 1).show()
                if (said.isSuccess) done()
            }
        }
    }
}
