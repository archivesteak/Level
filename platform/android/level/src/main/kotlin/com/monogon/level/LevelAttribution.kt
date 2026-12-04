package com.monogon.level

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.fromHtml
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * The map's attributions ([LevelMapState.attributions]) behind an ⓘ button: tapping it shows them, with their links
 * (which open in the browser), and tapping again hides them. It shows nothing while the map credits no one.
 *
 * Data licences usually require a visible credit (OpenStreetMap's does), so [LevelMap] puts one in its bottom-start
 * corner by default; pass your own `attribution` to [LevelMap] to place or style it differently, or to show
 * [LevelMapState.attributions] some other way.
 *
 * @param contentColor the icon's and the text's colour.
 * @param background behind the icon and the text, so they read over any map.
 * @param expandedInitially shows the attributions until the first tap.
 */
@Composable
fun LevelAttribution(
    state: LevelMapState,
    modifier: Modifier = Modifier,
    contentColor: Color = Color(0xFF3A3A3C),
    background: Color = Color.White.copy(alpha = 0.85f),
    expandedInitially: Boolean = false,
) = LevelAttribution(state.attributions, modifier, contentColor, background, expandedInitially)

/** [LevelAttribution] for [attributions] (HTML, as [LevelMapState.attributions] has them): for a [StaticMap], say. */
@Composable
fun LevelAttribution(
    attributions: List<String>,
    modifier: Modifier = Modifier,
    contentColor: Color = Color(0xFF3A3A3C),
    background: Color = Color.White.copy(alpha = 0.85f),
    expandedInitially: Boolean = false,
) {
    if (attributions.isEmpty()) return
    var expanded by rememberSaveable { mutableStateOf(expandedInitially) }
    val text = remember(attributions) { attributionText(attributions) }
    val label = stringResource(R.string.level_attribution)
    val shown = stringResource(if (expanded) R.string.level_attribution_shown else R.string.level_attribution_hidden)
    Row(modifier.animateContentSize(), verticalAlignment = Alignment.CenterVertically) {
        // 48 dp to touch, 22 dp to see.
        Box(
            Modifier
                .size(48.dp)
                .clickable(role = Role.Button) { expanded = !expanded }
                .semantics {
                    contentDescription = label
                    stateDescription = shown
                },
            contentAlignment = Alignment.Center,
        ) {
            InfoIcon(contentColor, background)
        }
        if (expanded) {
            BasicText(
                text,
                style = TextStyle(color = contentColor, fontSize = 12.sp, lineHeight = 16.sp),
                modifier = Modifier
                    .widthIn(max = 320.dp)
                    .background(background, RoundedCornerShape(8.dp))
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            )
        }
    }
}

/** The attributions in one line, ` · ` between them, their HTML links as links. */
internal fun attributionText(attributions: List<String>): AnnotatedString = buildAnnotatedString {
    val links = TextLinkStyles(SpanStyle(textDecoration = TextDecoration.Underline))
    attributions.forEachIndexed { index, html ->
        if (index > 0) append(" · ")
        append(AnnotatedString.fromHtml(html.trim(), linkStyles = links))
    }
}

/** A ⓘ: a ring around an i, on a disc of [background]. */
@Composable
private fun InfoIcon(color: Color, background: Color) {
    Canvas(Modifier.size(22.dp)) {
        val ring = 1.5.dp.toPx()
        drawCircle(background)
        drawCircle(color, radius = size.minDimension / 2 - ring / 2, style = Stroke(ring))
        val x = center.x
        drawCircle(color, radius = 1.3.dp.toPx(), center = Offset(x, size.height * 0.3f))
        drawLine(
            color,
            Offset(x, size.height * 0.45f),
            Offset(x, size.height * 0.73f),
            strokeWidth = 2.dp.toPx(),
            cap = StrokeCap.Round,
        )
    }
}
