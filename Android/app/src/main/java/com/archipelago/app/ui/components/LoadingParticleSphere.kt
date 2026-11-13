package com.archipelago.app.ui.components

import android.animation.ValueAnimator
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import kotlin.math.cos
import kotlin.math.min
import kotlin.math.sin
import kotlin.math.sqrt

/** On longer connections, loose particles spiral inward and settle into a
 * slowly turning sphere around the same badge used by Bump. */
@Composable
fun LoadingParticleSphere() {
    val reducedMotion = remember { !ValueAnimator.areAnimatorsEnabled() }
    val gather = remember { Animatable(0f) }
    LaunchedEffect(reducedMotion) {
        if (reducedMotion) gather.snapTo(1f) else {
            delay(1_100)
            gather.animateTo(1f, tween(2_400, easing = FastOutSlowInEasing))
        }
    }
    val spin by rememberInfiniteTransition(label = "loadingSphere").animateFloat(
        initialValue = 0f,
        targetValue = 6.283185f,
        animationSpec = infiniteRepeatable(tween(14_000, easing = LinearEasing), RepeatMode.Restart),
        label = "sphereSpin",
    )

    Box(Modifier.size(220.dp), contentAlignment = Alignment.Center) {
        Canvas(Modifier.fillMaxSize()) {
            val progress = gather.value
            if (progress <= 0f) return@Canvas
            val radius = min(size.width, size.height) * 0.43f
            val center = this.center
            val count = 144
            for (i in 0 until count) {
                val y = 1f - 2f * (i + 0.5f) / count
                val ring = sqrt(1f - y * y)
                val angle = i * 2.399963f + if (reducedMotion) 0f else spin
                val depth = ring * sin(angle)
                val targetX = ring * cos(angle) * radius
                val targetY = y * radius * 0.92f
                val looseAngle = angle * 1.7f + spin * 1.4f
                val looseRadius = radius * (1.5f + (i * 37 % 31) / 31f * 0.65f)
                val looseX = cos(looseAngle) * looseRadius
                val looseY = sin(looseAngle) * looseRadius * 0.8f
                val x = looseX * (1f - progress) + targetX * progress
                val yy = looseY * (1f - progress) + targetY * progress
                val shade = 0.45f + 0.55f * (depth + 1f) / 2f
                drawCircle(
                    color = Color.White.copy(alpha = (progress * shade * 0.9f).coerceIn(0f, 1f)),
                    radius = (0.75f + shade * 0.6f) * density,
                    center = center + Offset(x, yy),
                )
            }
        }
        ArchipelagoBadge(contentDescription = null, modifier = Modifier.size(112.dp))
    }
}
