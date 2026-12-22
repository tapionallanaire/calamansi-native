package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.net.Uri
import java.io.IOException
import org.calamansi.native3ds.content.GameKey

/**
 * How another app (a frontend, a home screen icon) names a game to start: `calamansi3ds://game/<title ID>`, or a
 * content:// document that is a launch file (FrontendFiles) or the game's own .3ds/.cci/.cxi dump, of which only the
 * header's title ID is read. Nothing a caller sends picks a path, a setting or code: the title ID picks one of the
 * launcher's own games. file:// links are refused, they would name this app's own files as easily.
 */
object LaunchLink {
    const val SCHEME = BuildConfig.LINK_SCHEME
    const val FILE_MAGIC = "CALAMANSI-LAUNCH-1\n"
    private const val HEAD_BYTES = 0x120

    /** A title ID, or a ROM hack's key ([GameKey]). */
    fun isTitleId(text: String?): Boolean = text != null && GameKey.isKey(text)

    fun uri(titleId: String): Uri = Uri.parse("$SCHEME://game/$titleId")

    fun fileFor(titleId: String): ByteArray = (FILE_MAGIC + GameKey.normalize(titleId) + "\n").toByteArray()

    /** The title ID of `calamansi3ds://game/<title ID>`, nothing before or after it; null for any other link. */
    fun titleIdOfLink(link: String): String? =
        link.takeIf { it.startsWith("$SCHEME://game/") }?.substringAfterLast('/')
            ?.takeIf { link.length == "$SCHEME://game/".length + it.length && isTitleId(it) }?.let(GameKey::normalize)

    /** The title ID in a document's first bytes: a launch file, or a 3DS dump. */
    fun titleIdOfDocument(head: ByteArray): String? {
        val text = String(head, Charsets.ISO_8859_1)
        if (text.startsWith(FILE_MAGIC)) {
            val id = text.removePrefix(FILE_MAGIC)
            return id.takeIf { it.endsWith("\n") }?.dropLast(1)?.takeIf(::isTitleId)?.let(GameKey::normalize)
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
