package org.calamansi.native3ds.movies

import java.io.File
import java.io.IOException

/**
 * A title's HD movies folder, `mods/<TID>/movies`, and how a new one takes its place: the old one is parked beside it
 * until the new one is in, so that an app killed halfway still has one of them, which [recover] puts back.
 */
class MovieFolders(private val mods: File) {
    val movies = File(mods, "movies")

    /** Where an import writes; nothing reads it until [replace]. */
    val staging = File(mods, "movies.new")
    private val parked = File(mods, "movies.old")

    fun installed(): Boolean = File(movies, "movies.json").isFile

    @Synchronized
    fun recover() {
        if (!parked.exists()) return
        if (movies.exists()) delete(parked) else move(parked, movies)
    }

    /** Puts the staged movies in place of any there; on a failure the ones there stay. */
    @Synchronized
    fun replace() {
        if (!File(staging, "movies.json").isFile) throw IOException("The new HD movies are missing.")
        recover()
        if (movies.exists()) move(movies, parked)
        try {
            move(staging, movies)
        } finally {
            recover()
        }
    }

    @Synchronized
    fun remove() {
        recover()
        delete(movies)
    }

    private fun move(from: File, to: File) {
        if (!from.renameTo(to)) throw IOException("Could not move ${from.name} to ${to.name}.")
    }

    private fun delete(dir: File) {
        if (!dir.deleteRecursively()) throw IOException("Could not remove ${dir.name}.")
    }
}
