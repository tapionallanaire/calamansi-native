package org.calamansi.native3ds.content

import org.calamansi.native3ds.files.Archives
import java.io.IOException
import java.util.Locale

/**
 * Works out what a mod's files are for, from their paths alone, and where each goes in a layer of ours: `romfs/…`,
 * `romfs_ext/…`, `ips/….ips`, `code.bin`, `code.ips`, `code.bps`, `exheader.bin` (what `zakuro_core::mods` reads).
 *
 * Understood: Luma3DS (`luma/titles/<ID>`) and Citra (`load/mods/<ID>`) folders, in the archive's root or deeper; the
 * 3DSFE loader's `mods/<ID>` with `ips` and `modpacks`; a `code patches` folder with one patch per region; and loose
 * files, which go where the game has a file or a folder of that name.
 */
object ModLayout {
    class Layer(val name: String, /** source path to path in the layer */ val files: Map<String, String>, /** comes in switched off */ val choice: Boolean = false)

    class Plan(val layers: List<Layer>, val notes: List<String>)

    private val code = setOf("code.bin", "code.ips", "code.bps", "exheader.bin")
    private val folders = setOf("romfs", "romfs_ext", "exefs", "ips")
    private const val REGIONS = "code patches"
    private val titleId = Regex("00040000[0-9a-f]{8}")
    private val documents = setOf("txt", "md", "url", "html", "htm", "pdf", "doc", "docx", "rtf", "jpg", "jpeg", "png", "gif", "webp", "mp4", "ini", "exe", "bat", "xdelta", "db")

    private class Entry(val path: String, val parts: List<String>) {
        val lower = parts.map { it.lowercase(Locale.ROOT) }
        val name get() = lower.last()

        /** Where the mod's own layout begins. */
        val root = lower.indices.firstOrNull { i ->
            if (i < lower.lastIndex) lower[i] in folders || lower[i] == REGIONS else lower[i] in code
        }
    }

    /** [romFiles] are the paths of the game's own files, asked for only when loose files need placing. */
    fun plan(modName: String, paths: List<String>, programId: String, productCode: String, romFiles: () -> List<String>): Plan {
        val tid = programId.lowercase(Locale.ROOT)
        val all = paths.map { Entry(it, it.replace('\\', '/').split('/').filter(String::isNotEmpty)) }
            .filter { "__macosx" !in it.lower && it.name != ".ds_store" && it.name != "thumbs.db" && it.name != "desktop.ini" }
        all.firstOrNull { entry -> !entry.parts.all(Archives::safeName) }?.let { throw IOException("The mod holds a file whose name can't be used: ${it.path}") }
        val named = all.filter { entry -> entry.lower.any(titleId::matches) }
        val ours = named.filter { tid in it.lower }
        if (named.isNotEmpty() && ours.isEmpty() && named.size == all.count { it.root != null || it in named }) {
            val other = named.first().lower.first(titleId::matches).uppercase(Locale.ROOT)
            throw IOException("This mod is for another game or another region ($other), this game is ${programId.uppercase(Locale.ROOT)}.")
        }
        // a mod made for several games: only this one's part
        val entries = if (ours.isNotEmpty() && ours.any { it.root != null }) ours else all - (named - ours.toSet()).toSet()
        val notes = mutableListOf<String>()
        if (entries.any { it.name.startsWith("tex1_") }) notes += "Its HD textures are not part of the mod: import the same file under HD Texture Packs."
        val laid = entries.filter { it.root != null }
        val layers = if (laid.isNotEmpty()) structured(modName, laid, tid, productCode, notes) else loose(modName, entries, tid, productCode, romFiles, notes)
        if (layers.isEmpty()) {
            val held = entries.map { it.parts.last() }.distinct()
            throw IOException(
                "This holds no mod for the game: no romfs, exefs or ips folder, no code patch, and no file the game has." +
                    if (held.isEmpty()) "" else " It holds ${list(held)}.",
            )
        }
        return Plan(layers, notes)
    }

    private fun structured(modName: String, laid: List<Entry>, tid: String, product: String, notes: MutableList<String>): List<Layer> {
        val groups = laid.groupBy { it.parts.take(it.root!!).joinToString("/") }
        fun isPack(prefix: String) = prefix.lowercase(Locale.ROOT).split('/').let { it.size > 1 && it[it.size - 2] == "modpacks" }
        val versions = groups.keys.count { !isPack(it) } > 1
        if (versions) notes += "It holds several versions or parts, which came in switched off: switch on the ones you want."
        return groups.mapNotNull { (prefix, entries) ->
            val files = LinkedHashMap<String, String>()
            val regional = mutableListOf<Entry>()
            for (entry in entries) {
                val rel = entry.parts.drop(entry.root!!)
                val top = rel[0].lowercase(Locale.ROOT)
                val target = when {
                    rel.size == 1 -> top
                    top == "romfs" || top == "romfs_ext" -> "$top/${rel.drop(1).joinToString("/")}"
                    top == "exefs" && rel.size == 2 && entry.name in code -> entry.name
                    top == "ips" && rel.size == 2 && entry.name.endsWith(".ips") -> "ips/${rel[1]}"
                    top == REGIONS -> null.also { regional += entry }
                    else -> null
                } ?: continue
                files.putIfAbsent(target, entry.path)
            }
            regionPatch(regional, tid, product)?.let { files.putIfAbsent("code.ips", it.path) }
            val folder = prefix.substringAfterLast('/')
            val name = if (folder.isNotEmpty() && (versions || isPack(prefix)) && !titleId.matches(folder.lowercase(Locale.ROOT))) folder else modName
            if (files.isEmpty()) null else Layer(name, files.entries.associate { (to, from) -> from to to }, versions && !isPack(prefix))
        }
    }

    private fun regions(product: String): List<String> = when (product.lastOrNull()) {
        'J' -> listOf("jp", "jpn", "j", "japan")
        'P' -> listOf("eu", "eur", "pal", "europe")
        else -> listOf("na", "us", "usa", "america")
    }

    private val regionNames = listOf("J", "P", "E").flatMap(::regions).toSet()
    private fun stem(entry: Entry) = entry.name.substringBeforeLast('.')

    /** Of one patch per region, this game's. Another region's would crash it, so none for it refuses the mod. */
    private fun regionPatch(patches: List<Entry>, tid: String, product: String): Entry? {
        val ips = patches.filter { it.name.endsWith(".ips") }
        if (ips.isEmpty()) return null
        val wanted = regions(product)
        return ips.firstOrNull { stem(it) == tid } ?: ips.firstOrNull { stem(it) in wanted }
            ?: throw IOException("The mod has no code patch for this game's region (${wanted[0].uppercase(Locale.ROOT)}).")
    }

    private fun loose(modName: String, entries: List<Entry>, tid: String, product: String, romFiles: () -> List<String>, notes: MutableList<String>): List<Layer> {
        val files = entries.filter { it.name.substringAfterLast('.', "") !in documents }
        if (files.isEmpty()) return emptyList()
        val rom = romFiles()
        val byName = rom.groupBy { it.substringAfterLast('/').lowercase(Locale.ROOT) }
        val romFolders = rom.filter { '/' in it }.map { it.substringBeforeLast('/') }.distinct().groupBy { it.substringAfterLast('/').lowercase(Locale.ROOT) }

        /** The game's path that agrees with the file's folders the furthest up. */
        fun best(candidates: List<String>, parts: List<String>, what: String): String? {
            fun agree(path: String) = path.lowercase(Locale.ROOT).split('/').reversed().zip(parts.reversed()).takeWhile { (a, b) -> a == b }.size
            val top = candidates.maxOfOrNull(::agree) ?: return null
            val matches = candidates.filter { agree(it) == top }
            if (matches.size > 1) throw IOException("The game has several files or folders for $what (${list(matches)}). Import it in a folder named as the game's.")
            return matches[0]
        }

        val placed = LinkedHashMap<String, String>()
        val patches = mutableListOf<Entry>()
        val left = mutableListOf<String>()
        for (entry in files) {
            val patch = entry.name.endsWith(".ips") || entry.name.endsWith(".bps")
            val target = if (patch) stem(entry) else entry.name
            val folder = entry.lower.getOrNull(entry.lower.size - 2)
            // a bare number or word ("7", "main") is too little to go by without its folder
            val bare = '.' !in target
            val at = byName[target]?.filter { !bare || it.lowercase(Locale.ROOT).endsWith("$folder/$target") }?.ifEmpty { null }
                ?.let { best(it, entry.lower.dropLast(1) + target, entry.parts.last()) }
            val to = when {
                at != null && patch -> "romfs_ext/$at${entry.name.substring(target.length)}"
                at != null -> "romfs/$at"
                patch -> { patches += entry; continue }
                // a file the game lacks, in a folder it has
                !bare && folder != null && folder in romFolders ->
                    "romfs/${best(romFolders.getValue(folder), entry.lower.dropLast(1), entry.parts.last())}/${entry.parts.last()}"
                else -> { left += entry.parts.last(); continue }
            }
            placed.put(to, entry.path)?.let { other ->
                throw IOException("“$other” and “${entry.path}” are both for the game's ${to.substringAfter('/')}: they look like versions to choose from. Import the one you want alone.")
            }
        }
        if (placed.isNotEmpty()) notes += "Placed by the game's own file names: ${list(placed.keys.map { it.substringAfter('/') })}."
        if (left.isNotEmpty()) notes += "Not imported, the game has nothing by these names: ${list(left)}."

        val (regional, others) = patches.partition { it.name.endsWith(".ips") && (stem(it) in regionNames || stem(it) == tid) }
        val own = LinkedHashMap(placed)
        regionPatch(regional, tid, product)?.let { own["code.ips"] = it.path }
        val layers = mutableListOf<Layer>()
        if (others.size == 1) own[codeTarget(others[0])] = others[0].path
        if (own.isNotEmpty()) layers += Layer(modName, own.entries.associate { (to, from) -> from to to })
        if (others.size > 1) {
            notes += "Its code patches came in switched off, because they may be versions of one change: switch on the ones you want."
            for (patch in others) {
                val name = patch.parts.last().substringBeforeLast('.')
                val twice = others.count { stem(it) == stem(patch) } > 1 && patch.parts.size > 1
                layers += Layer(if (twice) "${patch.parts[patch.parts.size - 2]} $name" else name, mapOf(patch.path to codeTarget(patch)), choice = true)
            }
        }
        return layers
    }

    private fun codeTarget(patch: Entry) = if (patch.name.endsWith(".bps")) "code.bps" else "ips/${patch.parts.last()}"

    private fun list(names: List<String>) = names.take(4).joinToString(", ") + if (names.size > 4) " and ${names.size - 4} more" else ""
}
