// SPDX-License-Identifier: GPL-2.0-or-later
// Three-way save reconciliation compatible with Calamansi's calamansi-saves Syncthing layout.

package org.calamansi.native3ds.sync

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.MessageDigest

/** What to do with one save, given its hash here, in the synced folder, and at the last sync (null = absent). */
enum class Action { NONE, PULL, PUSH, CONFLICT }

fun decide(local: String?, remote: String?, base: String?): Action = when {
    local == remote -> Action.NONE
    // Never let a deletion travel: a save missing on one side is filled from the other.
    remote == null -> Action.PUSH
    local == null -> Action.PULL
    local == base -> Action.PULL
    remote == base -> Action.PUSH
    else -> Action.CONFLICT
}

/** Syncthing's own files and half-written temporaries; never part of a save. */
fun isSyncthingFile(name: String): Boolean =
    name.startsWith(".st") || name.startsWith("~syncthing~") || name.startsWith(".syncthing.") ||
        name.contains(".sync-conflict-")

/** [unit] and everything in it. A folder that can't be listed is an error: it must never pass for an empty one. */
private fun walkSave(unit: File): Sequence<File> =
    unit.walkTopDown().onEnter { !isSyncthingFile(it.name) || it == unit }.onFail { _, e -> throw e }

private fun saveFiles(unit: File): List<File> =
    if (unit.isFile) listOf(unit)
    else walkSave(unit).filter { it.isFile && !isSyncthingFile(it.name) }.sortedBy { it.path }.toList()

/** Cheap change marker: file count, total size, newest mtime. Equal stamps reuse the cached hash. */
fun stamp(unit: File): String? {
    if (!unit.exists()) return null
    val files = saveFiles(unit)
    return "${files.size}:${files.sumOf { it.length() }}:${files.maxOfOrNull { it.lastModified() } ?: 0}"
}

/**
 * Content hash over relative paths and bytes (not mtimes); null when the save is absent or holds no bytes.
 */
fun hash(unit: File): String? {
    if (!unit.exists()) return null
    val files = saveFiles(unit)
    if (files.isEmpty() || files.all { it.length() == 0L }) return null
    val md = MessageDigest.getInstance("SHA-256")
    for (f in files) {
        md.update(f.relativeTo(unit).invariantSeparatorsPath.toByteArray())
        md.update(0)
        f.inputStream().use { input ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
        }
        md.update(0)
    }
    return md.digest().joinToString("") { "%02x".format(it) }
}

/**
 * Copies a save file or folder, empty folders included (games miss those), and puts every file on the storage.
 * Fails when a file ends short or changes while it is read.
 */
fun copySave(from: File, to: File) {
    for (f in walkSave(from)) {
        if (f != from && isSyncthingFile(f.name)) continue
        val dest = if (f == from) to else File(to, f.relativeTo(from).path)
        if (f.isDirectory) {
            if (!dest.isDirectory && !dest.mkdirs()) throw IOException("cannot create $dest")
            continue
        }
        dest.parentFile?.mkdirs()
        val size = f.length()
        val copied = FileOutputStream(dest).use { out ->
            f.inputStream().use { it.copyTo(out) }.also { out.fd.sync() }
        }
        if (copied != size || f.length() != size) throw IOException("${f.name} changed while it was read")
    }
}

/**
 * Finishes a [replaceSave] of [to] that was cut short between its two renames: the save it had moved aside goes back.
 * Something may have made [to] again since, but only an empty one gives way.
 */
fun recoverSave(to: File) {
    val old = File(to.path + ".old")
    if (!old.exists() || (to.exists() && saveFiles(to).any { it.length() > 0 })) return
    if (to.exists() && !to.deleteRecursively()) throw IOException("cannot clear $to")
    if (!old.renameTo(to)) throw IOException("cannot put $old back")
}

/**
 * Replaces [to] with a copy of [from] (a file or a folder), staging the copy next to [to] first so a failed copy
 * never leaves half a save behind. With [expected], the copy must have that [hash].
 */
fun replaceSave(from: File, to: File, expected: String? = null) {
    to.parentFile?.mkdirs()
    recoverSave(to)
    val incoming = File(to.path + ".incoming")
    val old = File(to.path + ".old")
    incoming.deleteRecursively()
    copySave(from, incoming)
    if (expected != null && hash(incoming) != expected) {
        incoming.deleteRecursively()
        throw IOException("$from changed while it was read")
    }
    if (old.exists() && !old.deleteRecursively()) throw IOException("cannot clear $old")
    if (to.exists() && !to.renameTo(old)) error("cannot move $to aside")
    if (!incoming.renameTo(to)) {
        old.renameTo(to)
        error("cannot move $incoming into place")
    }
    old.deleteRecursively()
}

/**
 * Save units under [root], [depth] levels down (3DS high/low/00000001 save directories are depth 3).
 * Keys are relative paths with '/'.
 */
fun listUnits(root: File, depth: Int): List<String> {
    if (!root.exists()) return emptyList()
    var level = listOf("")
    repeat(depth) {
        level = level.flatMap { rel ->
            File(root, rel).listFiles().orEmpty()
                .filter { !isSyncthingFile(it.name) && !it.name.endsWith(".incoming") && !it.name.endsWith(".old") }
                .map { if (rel.isEmpty()) it.name else "$rel/${it.name}" }
        }
    }
    return level
}

/** What reconciling reads and records per unit of one console; SaveSync keeps it in SQLite. */
interface SyncState {
    /** Hash of a save; `side` is "local" or "remote", so each side's hash can be cached. */
    fun hash(unit: String, side: String, file: File): String?
    fun base(unit: String): String?
    fun synced(unit: String, hash: String, state: String)
    fun conflict(unit: String)
}

/**
 * How units of one console belong together. Units of one [group] are one save to the player: they are never pulled in
 * part and pushed in part over what the other side has. A unit's [record] is a small file that says how the save was
 * formatted (its path in the synced folder, its file here); it goes where the save goes and never conflicts.
 */
class UnitLinks(
    val group: (unit: String) -> String = { it },
    val record: (unit: String) -> Pair<String, File>? = { null },
)

private class Side(val unit: String, val local: File, val remoteRoot: File, val l: String?, val r: String?) {
    val remote get() = File(remoteRoot, unit)
}

private fun sides(units: Map<String, File>, remoteRoot: File, hash: (String, String, File) -> String?): List<Side> =
    units.map { (unit, local) ->
        val remote = File(remoteRoot, unit)
        // A replace cut short must not read as a save that is missing.
        recoverSave(local)
        recoverSave(remote)
        Side(unit, local, remoteRoot, hash(unit, "local", local), hash(unit, "remote", remote))
    }

/**
 * Reconciles one console: [units] maps each unit to where it lives on this device, [remoteRoot] is the console's
 * part of the synced folder, pulls back up the replaced save under [backups]/<unit>. Returns the groups both sides
 * changed (left for the user) and whether anything was pushed.
 */
fun reconcileUnits(
    units: Map<String, File>,
    remoteRoot: File,
    backups: File,
    state: SyncState,
    links: UnitLinks = UnitLinks(),
    log: (String) -> Unit = {}
): Pair<List<String>, Boolean> {
    val conflicts = mutableListOf<String>()
    var pushed = false
    for ((group, names) in units.keys.groupBy(links.group)) try {
        val sides = sides(names.associateWith(units::getValue), remoteRoot, state::hash)
        val actions = sides.associateWith { decide(it.l, it.r, state.base(it.unit)) }
        // The save moved on here and its extra data there: they belong together, so neither side wins by itself.
        val mixed = actions.any { (s, a) -> a == Action.PULL && s.l != null } &&
            actions.any { (s, a) -> a == Action.PUSH && s.r != null }
        if (mixed || Action.CONFLICT in actions.values) {
            sides.filter { it.l != it.r }.forEach { state.conflict(it.unit) }
            conflicts += group
            log("conflict $group")
            continue
        }
        for ((s, action) in actions) when (action) {
            Action.PULL -> pull(s, backups, state, links)
            Action.PUSH -> {
                push(s, state, links)
                pushed = true
            }
            else -> if (s.l != null) {
                state.synced(s.unit, s.l, "synced")
                if (fillRecord(s, links)) pushed = true
            }
        }
        actions.filterValues { it != Action.NONE }.forEach { (s, a) -> log("${if (a == Action.PULL) "pulled" else "pushed"} ${s.unit}") }
    } catch (e: Exception) {
        // One unreadable or unwritable save must not stop the others; it is retried at the next sync.
        log("failed $group: $e")
    }
    return conflicts to pushed
}

private fun pull(s: Side, backups: File, state: SyncState, links: UnitLinks) {
    backupSave(s.local, File(backups, s.unit))
    replaceSave(s.remote, s.local, s.r)
    links.record(s.unit)?.let { (path, here) ->
        val there = File(s.remoteRoot, path)
        if (hash(there) != null && hash(there) != hash(here)) {
            backupSave(here, File(backups, path))
            replaceSave(there, here)
        }
    }
    state.synced(s.unit, s.r!!, "pulled")
}

private fun push(s: Side, state: SyncState, links: UnitLinks) {
    replaceSave(s.local, s.remote, s.l)
    links.record(s.unit)?.let { (path, here) ->
        val there = File(s.remoteRoot, path)
        if (hash(here) != null && hash(there) != hash(here)) replaceSave(here, there)
    }
    state.synced(s.unit, s.l!!, "pushed")
}

/** Both sides hold the same save: gives the side without a format record the other's. True when that was the folder. */
private fun fillRecord(s: Side, links: UnitLinks): Boolean {
    val (path, here) = links.record(s.unit) ?: return false
    val there = File(s.remoteRoot, path)
    val h = hash(here)
    val t = hash(there)
    if (h == null && t != null) replaceSave(there, here)
    if (h == null || t != null) return false
    replaceSave(here, there)
    return true
}

/**
 * The user's answer to a conflict over [units] (one group): keep this device's save (push it) or take the synced one
 * (pull it). What only one side has is copied to the other either way, and what is replaced is backed up.
 */
fun resolveGroup(
    units: Map<String, File>,
    remoteRoot: File,
    backups: File,
    keepLocal: Boolean,
    state: SyncState,
    links: UnitLinks = UnitLinks(),
) {
    for (s in sides(units, remoteRoot) { _, _, file -> hash(file) }) {
        if (s.l == s.r) continue
        if (s.r == null || (keepLocal && s.l != null)) {
            backupSave(s.remote, File(backups, s.unit))
            push(s, state, links)
        } else {
            pull(s, backups, state, links)
        }
    }
}

/**
 * Keeps the newest [keep] copies of [save] under [dir] before it is overwritten. Nothing is added when the newest
 * copy is the same, so a replace that fails and is tried again can't push good copies out.
 */
fun backupSave(save: File, dir: File, keep: Int = 3) {
    if (hash(save) == null) return
    fun copies() = dir.listFiles().orEmpty().filter { f -> f.name.all(Char::isDigit) }.sortedByDescending { it.name.toLong() }
    val newest = copies().firstOrNull()
    if (newest != null && hash(if (save.isFile) File(newest, save.name) else newest) == hash(save)) return
    val part = File(dir, "copy.part")
    part.deleteRecursively()
    copySave(save, if (save.isFile) File(part, save.name) else part)
    // Names sort by time, also when the clock was set back.
    val name = maxOf(System.currentTimeMillis(), (newest?.name?.toLong() ?: 0) + 1)
    if (!part.renameTo(File(dir, name.toString()))) throw IOException("cannot keep a backup of $save")
    copies().drop(keep).forEach { it.deleteRecursively() }
}
