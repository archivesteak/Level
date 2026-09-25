package com.monogon.level

import androidx.annotation.ColorInt

/**
 * An icon drawn from SVG path data, for [LevelEngine.addIcon]. It is drawn at the screen's exact density, so it's
 * sharp at any size.
 *
 * [viewBox] (`[minX, minY, width, height]`, an SVG `viewBox`) is the area of path coordinates shown, stretched over
 * [widthDp] × [heightDp]. [paths] are drawn bottom to top.
 */
class VectorIcon(
    val widthDp: Float,
    val heightDp: Float,
    val viewBox: FloatArray,
    val paths: List<VectorPath>,
) {
    init {
        require(viewBox.size == 4) { "viewBox is [minX, minY, width, height]" }
    }
}

/**
 * One path of a [VectorIcon]: SVG path data ([data], the `d` attribute) in view box coordinates, filled with [fill]
 * (null: not filled; [evenOdd] picks the even-odd rule) and outlined with [stroke] [strokeWidth] view box units wide
 * ([roundStroke]: round caps and joins).
 */
data class VectorPath(
    val data: String,
    @ColorInt val fill: Int? = 0xFF000000.toInt(),
    val evenOdd: Boolean = false,
    @ColorInt val stroke: Int? = null,
    val strokeWidth: Float = 0f,
    val roundStroke: Boolean = false,
)
