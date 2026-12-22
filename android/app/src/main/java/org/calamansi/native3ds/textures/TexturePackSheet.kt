package org.calamansi.native3ds.textures

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.text.format.Formatter
import org.calamansi.native3ds.game.Field
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.Working
import org.calamansi.native3ds.game.ask
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.tell
import org.calamansi.native3ds.game.toast
import org.calamansi.native3ds.game.working
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * A game's HD texture packs: the one it has (on, off, more on top, away), the ones we know of for it, GameBanana, and a
 * .zip or .7z of the player's own.
 */
object TexturePackSheet {
    /** A pack someone offers for download. */
    private class Offer(val name: String, val author: String, val size: Long, val sizeLabel: String, val urls: List<String>, val md5: String = "")

    fun show(
        activity: Activity,
        titleIdHex: String,
        titleName: String,
        onImportLocalRequested: (mergeIntoExisting: Boolean) -> Unit,
        onChanged: () -> Unit,
        recovered: Boolean = false,
    ) {
        val folder = TexturePackManager.activeDir(activity, titleIdHex)
        if (!recovered && PackMerge.unfinished(folder)) {
            // may have a whole pack to move or delete
            return working(activity, "Finishing the last install", stops = false, { runCatching { PackMerge.recover(folder) }.exceptionOrNull() }) { failed ->
                if (failed != null) toast(activity, "The last install could not be finished: ${failed.message}")
                show(activity, titleIdHex, titleName, onImportLocalRequested, onChanged, recovered = true)
            }
        }
        val known = KnownTexturePacks.packsFor(titleIdHex)
        working(activity, "HD texture packs", job = { it.unlessStopped(TexturePackManager.inspect(activity, titleIdHex)) }) { first ->
            var installed = first
            RowSheet(activity, "HD texture packs") {
                val pack = installed
                if (pack != null) {
                    section("Installed")
                    val by = if (pack.author.isNotBlank()) ", by ${pack.author}" else ""
                    val skipped = if (pack.unsupportedCount > 0) " ${pack.unsupportedCount} files of kinds that can't be used are left out." else ""
                    switch("picture", pack.packName, "${pack.pngCount} textures, ${size(activity, pack.totalBytes)}$by.$skipped", pack.enabled) { on ->
                        if (TexturePackManager.setEnabled(activity, titleIdHex, on)) installed = pack.copy(enabled = on)
                        else toast(activity, "The pack could not be switched ${if (on) "on" else "off"}.")
                        draw()
                        onChanged()
                    }
                    row("add", "Add textures to it", "From another .zip or .7z.") { close(); onImportLocalRequested(true) }
                    if (!pack.isExternal) {
                        row("trash", "Remove the pack", "Deletes its textures from the app.") {
                            Ui.confirmDanger(activity, "Remove ${pack.packName}?", "Its textures are deleted from the app. The game shows its own again.", "Remove") {
                                working(activity, "Removing the pack", stops = false, { TexturePackManager.purge(activity, titleIdHex) }) {
                                    toast(activity, "The texture pack is removed.")
                                    close()
                                    onChanged()
                                }
                            }
                        }
                    }
                }
                if (known.isNotEmpty()) section("Packs for this game")
                for (one in known) {
                    val from = if (one.source == KnownTexturePacks.SourceKind.BROWSER_LINK) "opens its page" else one.sizeLabel
                    val value = listOf("By ${one.author}", one.version, from).filter { it.isNotBlank() }.joinToString(", ")
                    row("download", one.name, value, one.notes.ifBlank { null }) {
                        close()
                        choose(activity, titleIdHex, one, onChanged)
                    }
                }
                section("Find more")
                row("search", "Search GameBanana", "Texture packs that players share.") {
                    close()
                    search(activity, titleIdHex, titleName, onChanged)
                }
                section("Your own")
                row("folder", "From a file", "A texture pack as .zip or .7z.") { close(); onImportLocalRequested(false) }
                row("download", "From your downloads", "Looks for .zip and .7z files in Downloads and texture folders.") {
                    close()
                    downloads(activity, titleIdHex, titleName, onChanged)
                }
            }.show()
        }
    }

    private fun size(activity: Activity, bytes: Long) = Formatter.formatShortFileSize(activity, bytes)

    private fun choose(activity: Activity, titleIdHex: String, pack: KnownTexturePacks.PackEntry, onChanged: () -> Unit) {
        when (pack.source) {
            KnownTexturePacks.SourceKind.BROWSER_LINK -> {
                browse(activity, pack.pageUrl)
                toast(activity, "Download the .zip or .7z in your browser, then bring it in with From your downloads.")
            }
            KnownTexturePacks.SourceKind.DIRECT_ARCHIVE ->
                offer(activity, titleIdHex, Offer(pack.name, pack.author, pack.approxBytes, pack.sizeLabel, pack.urls), onChanged)
            KnownTexturePacks.SourceKind.GAMEBANANA_MOD ->
                pack.gbModId?.let { files(activity, titleIdHex, it, pack.name, pack.author, pack.pageUrl, onChanged) }
        }
    }

    // ---- GameBanana ----

    private fun search(activity: Activity, titleIdHex: String, titleName: String, onChanged: () -> Unit) {
        // the site's number of the game finds more than its name
        if (KnownTexturePacks.gbGameIdFor(titleIdHex) != null) return found(activity, titleIdHex, "", titleName, onChanged)
        ask(activity, "Search GameBanana", null, "Search", listOf(Field("Name of the game", titleName))) { (name) ->
            found(activity, titleIdHex, name, titleName, onChanged)
            null
        }
    }

    private fun found(activity: Activity, titleIdHex: String, query: String, titleName: String, onChanged: () -> Unit) =
        working(activity, "Searching GameBanana", job = { it.unlessStopped(TexturePackManager.searchGameBananaMods(titleIdHex, query).take(25)) }) { mods ->
            if (mods.isEmpty()) return@working tell(activity, "Search GameBanana", "There are no texture packs for $titleName.")
            val labels = mods.map { listOf(it.name, listOf(it.author, it.category).filter(String::isNotBlank).joinToString(", ")).filter(String::isNotBlank).joinToString("\n") }
            Sheet(activity).setTitle("Packs for $titleName").setItems(labels.toTypedArray()) { _, i ->
                mods[i].let { files(activity, titleIdHex, it.id, it.name, it.author, "https://gamebanana.com/mods/${it.id}", onChanged) }
            }.setNegativeButton("Close", null).show()
        }

    private fun files(activity: Activity, titleIdHex: String, modId: Long, name: String, author: String, page: String, onChanged: () -> Unit) =
        working(activity, name, job = { it.say("Looking at its files…"); it.unlessStopped(TexturePackManager.fetchGameBananaFiles(modId)) }) { (files, links) ->
            fun take(file: TexturePackManager.GbFile) = offer(activity, titleIdHex, Offer(name, author, file.size, size(activity, file.size), listOf(file.downloadUrl), file.md5), onChanged)
            when {
                files.size == 1 -> take(files[0])
                files.isNotEmpty() -> Sheet(activity).setTitle(name)
                    .setItems(files.map { "${it.name} (${size(activity, it.size)})" }.toTypedArray()) { _, i -> take(files[i]) }
                    .setNegativeButton("Cancel", null).show()
                links.isNotEmpty() -> Sheet(activity).setTitle("$name, on another page")
                    .setItems(links.map { it.first }.toTypedArray()) { _, i -> browse(activity, links[i].second) }
                    .setNegativeButton("Close", null).show()
                else -> {
                    toast(activity, "It has no .zip or .7z to download here. Its page opens.")
                    browse(activity, page)
                }
            }
        }

    private fun offer(activity: Activity, titleIdHex: String, offer: Offer, onChanged: () -> Unit) {
        val free = activity.filesDir.usableSpace
        if (offer.size > 0 && free < offer.size * 2) {
            return tell(activity, offer.name, "It needs about ${size(activity, offer.size * 2)} free, and there are ${size(activity, free)}.")
        }
        confirm(activity, "Install ${offer.name}?", "By ${offer.author}. The download is ${offer.sizeLabel}.", "Install") {
            working(activity, "Installing ${offer.name}", job = { state ->
                TexturePackManager.downloadAndInstall(activity, titleIdHex, offer.urls, offer.name, offer.author, offer.md5, state::cancelled, state::progress)
            }) { info ->
                val none = info.pngCount == 0 && info.unsupportedCount > 0
                tell(activity, info.packName, if (none) "It has only textures of kinds that can't be used. A pack with .png files is needed." else "${info.pngCount} textures are ready. They show the next time the game starts.")
                onChanged()
            }
        }
    }

    // ---- the player's own ----

    private fun downloads(activity: Activity, titleIdHex: String, titleName: String, onChanged: () -> Unit) =
        working(activity, "Looking through your downloads", job = { it.unlessStopped(TexturePackManager.findDownloadedArchives()) }) { archives ->
            if (archives.isEmpty()) return@working tell(activity, "From your downloads", "There are no .zip or .7z files in Downloads or texture folders. Use From a file.")
            Sheet(activity).setTitle("For $titleName")
                .setItems(archives.map { "${it.name} (${size(activity, it.length())})\n${it.parentFile?.name.orEmpty()}" }.toTypedArray()) { _, i ->
                    installLocalFileWithProgress(activity, titleIdHex, archives[i], onChanged = onChanged)
                }
                .setNegativeButton("Cancel", null).show()
        }

    /** An archive and which game it is for; a copy of ours goes when it is no longer needed. */
    private class Staged(val file: File, val name: String, val copy: Boolean, val titleId: String?)

    /**
     * Brings in the .zip or .7z behind [uri]. For no game in particular ([titleIdHex] is null) its names tell which one
     * it is for, or the player does, from [knownTitles].
     */
    fun installUriWithProgress(
        activity: Activity,
        uri: Uri,
        directPath: String?,
        titleIdHex: String?,
        mergeIntoExisting: Boolean,
        knownTitles: List<Pair<String, String>> = emptyList(),
        onChanged: () -> Unit,
    ) = working(activity, "Reading the texture pack", job = { state ->
        val direct = directPath?.let(::File)?.takeIf { it.isFile }
        val (file, name) = if (direct != null) direct to direct.name else TexturePackManager.copyUriToCache(activity, uri, state::cancelled, state::progress)
        try {
            val title = titleIdHex?.ifBlank { null } ?: TexturePackManager.detectTitleId(name, TexturePackManager.listArchiveEntries(file))
            state.unlessStopped(Staged(file, name, direct == null, title))
        } catch (e: Throwable) {
            if (direct == null) file.delete()
            throw e
        }
    }) { staged ->
        fun install(titleId: String) =
            installLocalFileWithProgress(activity, titleId, staged.file, mergeIntoExisting, staged.name.substringBeforeLast('.'), staged.copy, onChanged)
        fun drop() { if (staged.copy) staged.file.delete() }
        when {
            staged.titleId != null -> install(staged.titleId)
            knownTitles.isEmpty() -> {
                drop()
                tell(activity, staged.name, "It does not say which game it is for. Bring it in from the game's own page.")
            }
            else -> Sheet(activity).setTitle("Which game is ${staged.name} for?")
                .setItems(knownTitles.map { it.second }.toTypedArray()) { _, i -> install(knownTitles[i].first) }
                .setOnCancelListener { drop() }
                .setNegativeButton("Cancel") { _, _ -> drop() }
                .show()
        }
    }

    fun installLocalFileWithProgress(
        activity: Activity,
        titleIdHex: String,
        file: File,
        mergeIntoExisting: Boolean = false,
        displayName: String = file.nameWithoutExtension,
        deleteFileAfter: Boolean = false,
        onChanged: () -> Unit,
    ) = working(activity, if (mergeIntoExisting) "Adding the textures" else "Installing the texture pack", job = { state ->
        try {
            TexturePackManager.installLocalArchive(
                activity, titleIdHex, file, displayName, "you", mergeIntoExisting, { overwrite(activity, it, state) }, state::cancelled, state::progress,
            )
        } finally {
            if (deleteFileAfter) file.delete()
        }
    }) { info ->
        toast(activity, "${info.pngCount} textures are ready.")
        onChanged()
    }

    /** Asks, from the installing thread, what to do with textures the pack has already; null when dismissed. */
    private fun overwrite(activity: Activity, clashes: Int, state: Working): Boolean? {
        val answered = CountDownLatch(1)
        var answer: Boolean? = null
        activity.runOnUiThread {
            if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread answered.countDown()
            Sheet(activity)
                .setTitle("Textures already in the pack")
                .setMessage("$clashes of the new textures are for ones the installed pack has already. Use the new ones, or keep the pack's?")
                .setPositiveButton("Use the new ones") { _, _ -> answer = true }
                .setNegativeButton("Keep the pack's") { _, _ -> answer = false }
                .setNeutralButton("Cancel", null)
                .setOnDismissListener { answered.countDown() }
                .show()
        }
        // a window that goes with its activity says nothing of it
        while (!answered.await(1, TimeUnit.SECONDS)) if (activity.isDestroyed) break
        if (answer == null) state.cancel()
        return answer
    }

    private fun browse(activity: Activity, url: String) {
        if (url.isBlank()) return
        runCatching { activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) }.onFailure { toast(activity, "Open $url in your browser.") }
    }
}
