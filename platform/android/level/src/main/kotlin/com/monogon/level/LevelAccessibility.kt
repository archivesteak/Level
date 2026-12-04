package com.monogon.level

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.DpRect
import androidx.compose.ui.unit.dp
import org.json.JSONArray

/**
 * A feature of a layer with an `accessibility` label (Level's `docs/STYLE.md`), as the map shows it: what TalkBack
 * reads for it, and where it is.
 *
 * A style declares the label per layer, from the feature's data and state, for example
 * `"accessibility": { "label": "state.selected ? name + ', selected' : name" }`.
 */
data class AccessibleMapFeature(
    /** The layer's `accessibility.label` for this feature. */
    val label: String,
    /** Where it's shown, in dp from the map's top-left, within the map. */
    val bounds: DpRect,
    /** The feature. */
    val feature: MapFeature,
)

/** Accessible features as `json.rs` in `level-ffi` writes them. */
internal fun accessibleMapFeatures(array: JSONArray?): List<AccessibleMapFeature> {
    if (array == null) return emptyList()
    return List(array.length()) { i ->
        val o = array.getJSONObject(i)
        val rect = o.getJSONArray("rect")
        val dp = { index: Int -> rect.getDouble(index).toFloat().dp }
        AccessibleMapFeature(o.getString("label"), DpRect(dp(0), dp(1), dp(2), dp(3)), mapFeature(o.getJSONObject("feature")))
    }
}

/**
 * One node per accessible feature, where the map shows it, so TalkBack can find each by touch and read them in turn.
 * Activating one is a click on its feature ([onClick], with just that feature). The nodes are gone while the camera
 * moves (they would be in the wrong places) and come back where it rests.
 */
@Composable
internal fun AccessibleFeatureNodes(state: LevelMapState, onClick: ((MapClick) -> Unit)?) {
    if (state.isMoving) return
    // Topmost last: where features overlap, exploring by touch finds the one on top.
    for (accessible in state.accessibleFeatures.asReversed()) {
        val bounds = accessible.bounds
        key(accessible.feature.layer, accessible.feature.id ?: accessible.label, bounds) {
            Box(
                Modifier
                    .offset(bounds.left, bounds.top)
                    .size(bounds.right - bounds.left, bounds.bottom - bounds.top)
                    .semantics {
                        contentDescription = accessible.label
                        if (onClick != null) {
                            onClick {
                                val center = DpOffset((bounds.left + bounds.right) / 2, (bounds.top + bounds.bottom) / 2)
                                onClick(MapClick(center, state.unproject(center), listOf(accessible.feature)))
                                true
                            }
                        }
                    },
            )
        }
    }
}
