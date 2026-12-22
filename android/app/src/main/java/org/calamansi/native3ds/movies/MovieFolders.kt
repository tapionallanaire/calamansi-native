package org.calamansi.native3ds.movies

import java.io.File
import java.io.IOException

/**
 * A title's HD movies folder, `mods/<TID>/movies`, and how a new one takes its place: the old one is parked beside it
 * until the new one is in, so that an app killed halfway still has one of them, which [recover] puts back.
 */
class MovieFolders(private val mods: File) {
    val movies = File(mods, "movies")

    /** Where an import writes, movies.json last; nothing reads it until [replace]. */
    val staging = File(mods, "movies.new")
    private val parked = File(mods, "movies.old")

    fun installed(): Boolean = File(movies, "movies.json").isFile

    fun recover(): Unit = synchronized(LOCK) {
        if (parked.exists()) {
            if (movies.exists()) delete(parked) else move(parked, movies)
        }
    }

    /** Puts in the movies of an import that ended while a game was running, or clears what a killed one left. */
    fun settle(): Unit = synchronized(LOCK) {
        recover()
        if (File(staging, "movies.json").isFile) replace() else if (staging.exists()) delete(staging)
    }

    /** Puts the staged movies in place of any there; on a failure the ones there stay. */
    fun replace(): Unit = synchronized(LOCK) {
        if (!File(staging, "movies.json").isFile) throw IOException("The new HD movies are missing.")
        recover()
        if (movies.exists()) move(movies, parked)
        try {
            move(staging, movies)
        } finally {
            recover()
        }
    }

    /** Removes the movies, and any an import left to be put in. */
    fun remove(): Unit = synchronized(LOCK) {
        recover()
        delete(staging)
        delete(movies)
    }

    private fun move(from: File, to: File) {
        if (!from.renameTo(to)) throw IOException("Could not move ${from.name} to ${to.name}.")
    }

    private fun delete(dir: File) {
        if (!dir.deleteRecursively()) throw IOException("Could not remove ${dir.name}.")
    }

    private companion object {
        /** One for every instance: the import's thread and a launch each make their own. */
        val LOCK = Any()
    }
}
