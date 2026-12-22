package org.calamansi.native3ds.content

import org.calamansi.native3ds.textures.KnownTexturePacks
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.textures.TexturePackManager.GbMod
import org.json.JSONObject
import java.net.URLEncoder

/** A game's mods on GameBanana: the newest, or what a search finds. Texture packs are searched from their own sheet. */
object ModSearch {
    fun gameId(key: String): Long? = KnownTexturePacks.gbGameIdFor(key)

    fun url(gameId: Long, query: String, page: Int): String =
        if (query.isBlank()) {
            "${TexturePackManager.GB_BASE}Game/$gameId/Subfeed?_nPage=$page&_sSort=default&_csvModelInclusions=Mod"
        } else {
            "${TexturePackManager.GB_BASE}Util/Search/Results?_sModelName=Mod&_sOrder=best_match&_idGameRow=$gameId" +
                "&_sSearchString=${URLEncoder.encode(query.trim(), "UTF-8")}&_nPage=$page"
        }

    fun search(gameId: Long, query: String, page: Int): List<GbMod> {
        val records = JSONObject(TexturePackManager.httpGet(url(gameId, query, page))).optJSONArray("_aRecords") ?: return emptyList()
        return (0 until records.length()).mapNotNull { records.optJSONObject(it) }
            .filter { it.optString("_sModelName", "Mod") == "Mod" && it.optBoolean("_bHasFiles", true) && !it.optBoolean("_bIsObsolete") && !it.optBoolean("_bHasContentRatings") }
            .map {
                GbMod(
                    id = it.optLong("_idRow"),
                    name = it.optString("_sName"),
                    author = it.optJSONObject("_aSubmitter")?.optString("_sName").orEmpty(),
                    category = it.optJSONObject("_aRootCategory")?.optString("_sName").orEmpty(),
                    gameName = "",
                    likes = it.optInt("_nLikeCount"),
                    hasFiles = true,
                )
            }
    }
}
