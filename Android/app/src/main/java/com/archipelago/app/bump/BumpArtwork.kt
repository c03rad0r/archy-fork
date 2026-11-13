package com.archipelago.app.bump

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.res.ResourcesCompat
import com.archipelago.app.R
import com.archipelago.app.ui.components.drawArchipelagoBadge
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.nativeCanvas
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlin.math.*

private fun eased(t:Float)=FastOutSlowInEasing.transform(t.coerceIn(0f,1f))

/** Hyprgate particle shell -> wave / badge merge -> vortex -> PEERED.
 * A single native particle field morphs through the whole sequence.
 */
@Composable
fun BumpArtwork(exchanged:Boolean, verified:Boolean, failed:Boolean, reducedMotion:Boolean, onFinished:()->Unit, onExitProgress:(Float)->Unit, sounds:BumpSounds) {
    val entrance=remember { Animatable(0f) }
    val shell=remember { Animatable(0f) }
    val scatter=remember { Animatable(0f) }
    val finish by rememberUpdatedState(onFinished)
    val exitProgress by rememberUpdatedState(onExitProgress)
    DisposableEffect(sounds) { onDispose { sounds.stop() } }
    LaunchedEffect(Unit) {
        exitProgress(0f)
        sounds.awaitReady()
        sounds.entrance()
        entrance.animateTo(1f,tween(if(reducedMotion) 0 else 420))
        delay(160)
        shell.animateTo(1f,tween(if(reducedMotion) 0 else 950))
    }
    val arrival=remember { Animatable(0f) }
    val success=remember { Animatable(0f) }
    val clock=remember { Animatable(0f) }
    val context=LocalContext.current
    val field by produceState<BumpParticles?>(null) {
        value=withContext(Dispatchers.Default) { BumpParticles(requireNotNull(ResourcesCompat.getFont(context,R.font.montserrat_extrabold))) }
    }
    LaunchedEffect(failed) {
        if(!reducedMotion && !failed) {
            while(true) clock.animateTo(clock.value+12f,tween(12000,easing=LinearEasing))
        }
    }
    LaunchedEffect(exchanged) {
        if(exchanged) {
            snapshotFlow { shell.value }.first { it>=.999f }
            sounds.wave()
            arrival.animateTo(1f,tween(if(reducedMotion) 0 else 4200,easing=LinearEasing))
        }
    }
    LaunchedEffect(verified) {
        if(verified) {
            snapshotFlow { arrival.value }.first { it>=.999f }
            success.animateTo(.85f,tween(if(reducedMotion) 0 else 2600,easing=LinearEasing))
            // Release while the lettering is still fluid, before the final snap into type.
            scatter.animateTo(1f,tween(if(reducedMotion) 250 else 1100,easing=LinearEasing)) {
                exitProgress(((value-.4f)/.6f).coerceIn(0f,1f))
            }
            finish()
        }
    }
    Canvas(Modifier.fillMaxSize()) {
        val c=Offset(size.width*.5f,size.height*.5f)
        val r=min(size.width*.215f,size.height*.13f)
        val a=arrival.value; val s=success.value; val time=clock.value
        field?.project(size.width,size.height,r,time,a,s,exchanged,density,reducedMotion,shell.value,scatter.value)
        field?.draw(drawContext.canvas.nativeCanvas,false)
        val fade=1-eased(s/.25f)
        // Absorb the incoming badge behind the resting mark. Both use the
        // same square-animation phase so overlapping marks never flicker.
        val merge=eased((a-.60f)/.40f)
        val pulse=sin(merge*PI).toFloat()
        if(exchanged && a<1 && !reducedMotion) {
            val t=((a-.12f)/.88f).coerceIn(0f,1f)
            val travel=t*t*t*(t*(t*6-15)+10)
            val other=Offset(c.x,-r*2+(c.y+r*2)*travel)
            val incomingRadius=r*(.86f+.14f*travel)*(1-merge)
            if(incomingRadius>density*4) {
                drawArchipelagoBadge(other,incomingRadius,time+2.5f,fade*(1-merge*merge),false)
            }
        }
        withTransform({ scale(1-pulse*.025f,1+pulse*.075f,c) }) {
            drawArchipelagoBadge(c,r*(.78f+.22f*entrance.value)*(1+pulse*.025f),time+2.5f,fade*entrance.value,reducedMotion)
        }
        field?.draw(drawContext.canvas.nativeCanvas,true)
    }
}
