package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.net.Uri
import java.io.IOException
import java.util.Locale

/**
 * How another app (a frontend, a home screen icon) names a game to start: `calamansi3ds://game/<title ID>`, or a
 * content:// document that is a launch file (FrontendFiles) or the game's own .3ds/.cci/.cxi dump, of which only the
 * header's title ID is read. Nothing a caller sends picks a path, a setting or code: the title ID picks one of the
 * launcher's own games. file:// links are refused, they would name this app's own files as easily.
 */
object LaunchLink {
    const val SCHEME = "calamansi3ds"
    const val FILE_MAGIC = "CALAMANSI-LAUNCH-1\n"
    private const val HEAD_BYTES = 0x120
    private val TITLE_ID = Regex("[0-9A-Fa-f]{16}")

    fun isTitleId(text: String?): Boolean = text != null && TITLE_ID.matches(text)

    fun uri(titleId: String): Uri = Uri.parse("$SCHEME://game/$titleId")

    fun fileFor(titleId: String): ByteArray = (FILE_MAGIC + titleId.uppercase(Locale.ROOT) + "\n").toByteArray()

    /** The title ID of `calamansi3ds://game/<title ID>`, nothing before or after it; null for any other link. */
    fun titleIdOfLink(link: String): String? =
        link.takeIf { it.startsWith("$SCHEME://game/") }?.substringAfterLast('/')
            ?.takeIf { link.length == "$SCHEME://game/".length + it.length && isTitleId(it) }?.uppercase(Locale.ROOT)

    /** The title ID in a document's first bytes: a launch file, or a 3DS dump. */
    fun titleIdOfDocument(head: ByteArray): String? {
        val text = String(head, Charsets.ISO_8859_1)
        if (text.startsWith(FILE_MAGIC)) {
            val id = text.removePrefix(FILE_MAGIC)
            return id.takeIf { it.length == 17 && it.endsWith("\n") && isTitleId(it.dropLast(1)) }?.dropLast(1)?.uppercase(Locale.ROOT)
        }
        return if (head.size == HEAD_BYTES) DumpHeader.titleId(head) else null
    }

    /** The title ID a VIEW request names. Reads the document, so off the UI thread. Throws with what is wrong with it. */
    @Throws(IOException::class)
    fun titleId(context: Context, intent: Intent): String {
        val uri = intent.data ?: throw IOException("The link names no game.")
        return when (uri.scheme) {
            SCHEME -> titleIdOfLink(uri.toString())
            "content" -> try {
                context.contentResolver.openInputStream(uri)?.use { input ->
                    val head = ByteArray(HEAD_BYTES)
                    var n = 0
                    while (n < head.size) {
                        val read = input.read(head, n, head.size - n)
                        if (read < 0) break
                        n += read
                    }
                    titleIdOfDocument(head.copyOf(n))
                }
            } catch (e: SecurityException) {
                throw IOException("The app that sent this game gave no permission to read it.", e)
            }
            else -> throw IOException("Use a $SCHEME:// link or a file the sending app shares.")
        } ?: throw IOException("The link names no 3DS game.")
    }
}
