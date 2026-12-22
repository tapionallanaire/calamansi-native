package org.calamansi.native3ds.setup

/** The questions of the first start, one at a time. */
enum class Step { WELCOME, ACCESS, FOLDERS, KEYS, DONE }

object SetupSteps {
    const val DONE_PREF = "setup_done"
    const val STEP_PREF = "setup_step"

    /** Whether Setup opens by itself. Not for a player who used the app before there was a Setup: [stored] is what the app has saved. */
    fun wanted(stored: Map<String, *>, hasBuilds: Boolean): Boolean = when {
        stored[DONE_PREF] == true -> false
        STEP_PREF in stored -> true   // begun and not finished
        else -> !hasBuilds && stored.keys.none { it.startsWith("dump_") || it.startsWith("last_played_") }
    }

    /** The steps of this device. [access]: files could not be read when Setup began. [keys]: a game found needs the console's keys. */
    fun of(access: Boolean, keys: Boolean): List<Step> = Step.entries.filter { it != Step.ACCESS || access }.filter { it != Step.KEYS || keys }

    /** The step after or before [now] in [steps], also when [now] is no longer one of them. */
    fun move(steps: List<Step>, now: Step, by: Int): Step =
        if (by > 0) steps.firstOrNull { it > now } ?: Step.DONE else steps.lastOrNull { it < now } ?: Step.WELCOME
}
