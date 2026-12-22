package org.calamansi.native3ds.settings

import android.app.Activity
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.LauncherBottomPresentation
import org.calamansi.native3ds.StorageSheet
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.SettingsPages

/** Part 2 of the interface: Settings, its pages, and the row that the bottom screen explains. */
object SettingsPart : SettingsPages {
    /**
     * Not "hide_images": all pictures the app writes are in its own folders, which no photo app looks into, so the row
     * would do nothing. The part that first writes pictures where one does look makes it ready.
     */
    override val ready = setOf("update_channel", "questions")

    override val actions: Map<String, RowAction> = AppFiles.actions + mapOf(
        "driver" to RowAction({ act, _ -> DriverPage.chosen(act) }, { act, _ -> notInGame(act) }) { act, _, changed -> DriverPage.open(act, changed) },
        "storage" to RowAction(fits = { act, _ -> notInGame(act) }) { act, _, changed ->
            StorageSheet(act, { gameName(act, it) }, { BuildJob.current?.failed == false }) { Seams.home.rescan(act); changed() }.show()
        },
        "save_sync" to RowAction({ act, _ -> sync(act) }, { act, _ -> notInGame(act) }) { act, _, changed ->
            CalamansiNativeSaveSync.get(act).showSettings(act) { Seams.home.rescan(act); changed() }
        },
        "questions" to RowAction { act, _, _ -> QuestionsPage.open(act) },
        "switches" to RowAction({ act, _ -> SwitchesPage.game(act)?.let { gameName(act, it) } ?: "No game was played yet" }) { act, _, _ -> SwitchesPage.open(act) },
    )

    internal fun sync(act: Activity): String {
        val sync = CalamansiNativeSaveSync.get(act)
        val waiting = sync.pendingConflictCount()
        return when {
            sync.hub == null -> "Not set up"
            waiting == 1 -> "1 save needs your choice"
            waiting > 1 -> "$waiting saves need your choice"
            else -> "On"
        }
    }

    override fun open(act: Activity, section: String?, row: String?) = SettingsPage(act, section ?: row?.let(SettingsTable::find)?.section, row).show()

    override fun openDriver(act: Activity) = DriverPage.open(act)

    override fun openAbout(act: Activity) = AboutPage.open(act)

    override fun explain(act: Activity, row: Row?, tid: String?, docked: Boolean, changed: () -> Unit) =
        LauncherBottomPresentation.explain(row, tid, docked, changed)
}
