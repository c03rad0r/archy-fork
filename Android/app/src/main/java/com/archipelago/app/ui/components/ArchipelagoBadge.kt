package com.archipelago.app.ui.components

import android.animation.ValueAnimator
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle

private val badgeEase=androidx.compose.animation.core.CubicBezierEasing(0f,0f,.58f,1f)

@Composable
fun ArchipelagoBadge(modifier:Modifier=Modifier,contentDescription:String?="Archipelago",rimWidthDp:Float=3f) {
    val clock=remember { Animatable(2.5f) }
    val reduced=!ValueAnimator.areAnimatorsEnabled()
    val lifecycle=LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle,reduced) {
        if(!reduced) lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while(true)clock.animateTo(clock.value+12f,tween(12000,easing=LinearEasing))
        }
    }
    Canvas(modifier.semantics { contentDescription?.let { this.contentDescription=it } }) {
        drawArchipelagoBadge(center,size.minDimension/2,clock.value,1f,reduced,rimWidthDp)
    }
}

// Exact square positions from neode-ui/src/components/AnimatedLogo.vue.
private val logoSquares = arrayOf(
    357.614f to 318f,436.152f to 318f,515.766f to 318f,595.379f to 318f,
    595.379f to 396.46f,673.917f to 396.46f,278f to 475.994f,357.614f to 475.994f,
    436.152f to 475.994f,515.766f to 475.994f,595.379f to 475.994f,673.917f to 475.994f,
    278f to 555.529f,357.614f to 555.529f,595.379f to 555.529f,673.917f to 555.529f,
    357.614f to 633.989f,436.152f to 633.989f,515.766f to 633.989f,595.379f to 633.989f,
)
internal fun DrawScope.drawArchipelagoBadge(c: Offset, r: Float, time: Float, alpha: Float, reduced: Boolean, rimWidthDp: Float = 3f) {
    if (alpha <= 0) return
    // The intro's circular 3dp gradient rim (.logo-gradient-border /
    // .boot-gradient-border), with the OS app icon's restrained inner highlight.
    drawCircle(androidx.compose.ui.graphics.Brush.linearGradient(
        listOf(Color.White.copy(alpha=.60f),Color.Black.copy(alpha=.80f)),
        c-Offset(r,r),c+Offset(r,r)),r,c,alpha=alpha)
    val inner=(r-dpPx(rimWidthDp)).coerceAtLeast(0f)
    drawCircle(Color.Black.copy(alpha=alpha),inner,c)
    drawCircle(Color.White.copy(alpha=.12f*alpha),inner,c,style=Stroke(dpPx(.65f)))
    val scale=inner*2/1024f
    logoSquares.forEachIndexed { i, (x,y) ->
        // Same fixed-square, staggered opacity reveal as the dashboard mark.
        val phase=((time*1000-i*100).coerceAtLeast(0f)%3000)/450f
        val opacity=if(reduced) 1f else badgeEase.transform(phase.coerceIn(0f,1f))
        drawRect(Color.White.copy(alpha=alpha*opacity),c+Offset((x-512)*scale,(y-512)*scale),Size(72*scale,72*scale))
    }
}
private fun DrawScope.dpPx(value: Float) = value * density
