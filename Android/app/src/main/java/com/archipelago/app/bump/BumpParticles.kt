package com.archipelago.app.bump

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Typeface
import kotlin.math.*

/** Adapted from Hyprgate's intro/power-button.ts: Fibonacci shell, differential
 * latitude spin, perspective, tilt, depth shading and two rendering passes.
 * Native point batches replace per-particle sprites to keep Android draw cost bounded.
 */
internal class BumpParticles(private val wordTypeface: Typeface) {
    private val count=5200
    private val baseCount=1000
    private val golden=(PI*(3-sqrt(5.0))).toFloat()
    // Both pools span the ENTIRE latitude range. A prefix of one sphere
    // incorrectly produced a northern cap while the wave was still hidden.
    private val y=FloatArray(count) {
        val n=if(it<baseCount)baseCount else count-baseCount
        val local=if(it<baseCount)it else it-baseCount
        1f-2f*(local+.5f)/n
    }
    private val sine=FloatArray(512) { sin(it*2*PI/512).toFloat() }
    private val random=java.util.Random(0x4152434859L)
    private val seed=FloatArray(count) { random.nextFloat() }
    private val wordOutline=android.graphics.Path()
    private val wordClip=android.graphics.Path()
    private val clipMatrix=android.graphics.Matrix()
    private var clipWord=false
    private var clipWidth=0f
    private var clipHeight=0f
    private val burstX=FloatArray(count) { cos(seed[it]*6.283185f) }
    private val burstY=FloatArray(count) { sin(seed[it]*6.283185f) }
    private val text=wordTargets()
    private val batches=Array(20) { FloatArray(count*2) }
    private val lengths=IntArray(20)
    private val core=Array(10) { Paint(Paint.ANTI_ALIAS_FLAG).apply { color=Color.WHITE; strokeCap=Paint.Cap.ROUND } }
    private val glow=Array(10) { Paint(Paint.ANTI_ALIAS_FLAG).apply { color=Color.WHITE; strokeCap=Paint.Cap.ROUND } }
    private fun ease(v:Float):Float { val t=v.coerceIn(0f,1f); return t*t*t*(t*(t*6-15)+10) }

    fun project(width:Float,height:Float,r:Float,time:Float,arrival:Float,success:Float,exchanged:Boolean,density:Float,reduced:Boolean,shell:Float=1f,scatter:Float=0f) {
        lengths.fill(0)
        val cx=width*.5f; val cy=height*.5f
        val tilt=-.42f+sin(time*.13f)*.07f
        val ct=cos(tilt); val st=sin(tilt)
        val breath=1+sin(time*1.4f)*.025f
        val radius=r*1.48f*breath
        val forming=ease((success-.36f)/.64f)
        clipWord=forming>.995f && scatter==0f
        if(clipWord && (width!=clipWidth || height!=clipHeight)) {
            clipMatrix.setScale(width*.82f,width*.82f);clipMatrix.postTranslate(cx,cy)
            wordOutline.transform(clipMatrix,wordClip);clipWidth=width;clipHeight=height
        }
        val collapse=ease(success/.48f)
        val energy=success*success*13f
        for(i in 0 until count) {
            val isWave=i>=baseCount
            if(isWave && !exchanged) continue
            val phase=(time*170+i*13).toInt()
            val oscillateX=if(reduced)0f else sine[phase and 511]*density*1.65f
            val oscillateY=if(reduced)0f else sine[(phase*2+137) and 511]*density*1.35f
            if(forming>=.9999f) {
                val bucket=14
                val at=lengths[bucket]
                batches[bucket][at]=cx+text[i*2]*width*.82f+oscillateX+burstX[i]*width*scatter*(.4f+seed[i])
                batches[bucket][at+1]=cy+text[i*2+1]*width*.82f+oscillateY+burstY[i]*height*.65f*scatter*(.4f+seed[i])
                lengths[bucket]+=2
                continue
            }
            val jitter=.92f+seed[i]*.16f
            val ring=sqrt(max(0f,1-y[i]*y[i]))
            val theta=i*golden + time*(.35f+ring*.7f+seed[i]*.35f) + energy*(.65f+seed[i]*.5f)
            val radiusNow=radius*jitter*(1-collapse*.73f)
            val x=ring*cos(theta)*radiusNow
            val z=ring*sin(theta)*radiusNow
            val yy=y[i]*radiusNow
            val ty=yy*ct-z*st
            val tz=yy*st+z*ct
            val perspective=max(width,height)/(max(width,height)-tz)
            var px=cx+x*perspective; var py=cy+ty*perspective
            var visible=shell
            if(!isWave && shell<1f) {
                val gather=ease(shell)
                px=cx+(px-cx)*(1.6f-.6f*gather)
                py=cy+(py-cy)*(1.6f-.6f*gather)
            }
            if(isWave && arrival<1f && !reduced) {
                // Dense, broad wave enters from the top. Quintic easing gives
                // zero velocity/acceleration at both ends, with staggered depth.
                val delay=seed[i]*.20f
                val progress=ease((arrival-delay)/(.80f-delay))
                val column=((i-baseCount)%200)/199f
                val layer=((i-baseCount)/200)/20f
                val startX=width*(column*1.12f-.06f)
                val startY=-height*(.03f+layer*.24f)
                val curl=sin(progress*PI).toFloat()
                px=startX*(1-progress)+px*progress + sin(column*PI*2).toFloat()*width*.12f*curl
                py=startY*(1-progress)+py*progress + cos((column-.5)*PI).toFloat()*height*.12f*curl
                visible=ease((arrival-delay+.05f)/.15f)
            }
            if(success>0f) {
                // The SAME particles tighten into a vortex and settle into type.
                val tx=cx+text[i*2]*width*.82f+oscillateX*forming
                val targetY=cy+text[i*2+1]*width*.82f+oscillateY*forming
                px=px*(1-forming)+tx*forming
                py=py*(1-forming)+targetY*forming
            }
            // Scatter can begin before the word has finished forming.
            px+=burstX[i]*width*scatter*(.4f+seed[i])
            py+=burstY[i]*height*.65f*scatter*(.4f+seed[i])
            val depthShade=.45f+.55f*((tz/(radius+1))*.5f+.5f)
            val twinkle=if(reduced)1f else .8f+.2f*sin(time*2.2f+seed[i]*6.283f)
            val alpha=((.35f+depthShade*.45f)*(1-forming)+forming)*visible*twinkle
            if(alpha<.03f)continue
            val level=(alpha*4.99f).toInt().coerceIn(0,4)
            val front=if(tz<0 || forming>.5f)1 else 0
            val bucket=front*10+(if(isWave)5 else 0)+level
            val at=lengths[bucket]
            batches[bucket][at]=px; batches[bucket][at+1]=py; lengths[bucket]+=2
        }
        for(group in 0..1)for(level in 0..4) {
            val index=group*5+level
            val a=(level+1)/5f*(1-scatter).coerceIn(0f,1f)
            // Two subtly different whites until the material becomes one word.
            val rr=if(group==0)245 else 255;val gg=249;val bb=if(group==0)255 else 241
            val tint=Color.rgb((rr+(255-rr)*forming).toInt(),(gg+(255-gg)*forming).toInt(),(bb+(255-bb)*forming).toInt())
            core[index].color=tint;glow[index].color=tint
            core[index].alpha=(255*a).toInt()
            core[index].strokeWidth=density*(.65f+level*.12f+forming*.42f)
            glow[index].alpha=(255*a*.10f*(1-forming*.55f)).toInt()
            glow[index].strokeWidth=core[index].strokeWidth*3.2f
        }
    }
    fun draw(canvas:Canvas,front:Boolean) {
        val save=canvas.save()
        if(clipWord)canvas.clipPath(wordClip)
        for(group in 0..1)for(level in 0..4) {
            val paintIndex=group*5+level
            val index=(if(front)10 else 0)+paintIndex
            if(lengths[index]==0)continue
            canvas.drawPoints(batches[index],0,lengths[index],glow[paintIndex])
            canvas.drawPoints(batches[index],0,lengths[index],core[paintIndex])
        }
        canvas.restoreToCount(save)
    }
    private fun wordTargets():FloatArray {
        val bitmap=Bitmap.createBitmap(960,200,Bitmap.Config.ARGB_8888)
        val canvas=Canvas(bitmap)
        val paint=Paint(Paint.ANTI_ALIAS_FLAG).apply { color=Color.WHITE; typeface=wordTypeface; textSize=150f }
        val letters="PEERED"; val tracking=150f*.035f
        val width=letters.sumOf { paint.measureText(it.toString()).toDouble() }.toFloat()+tracking*(letters.length-1)
        var x=(960-width)/2
        for(letter in letters) {
            val glyph=letter.toString()
            canvas.drawText(glyph,x,153f,paint)
            val outline=android.graphics.Path()
            paint.getTextPath(glyph,0,1,x,153f,outline);wordOutline.addPath(outline)
            x+=paint.measureText(glyph)+tracking
        }
        val normalize=android.graphics.Matrix().apply { setTranslate(-480f,-100f);postScale(1/width,1/width) }
        wordOutline.transform(normalize)
        val points=ArrayList<Pair<Float,Float>>()
        for(yy in 20 until 180 step 2)for(xx in 30 until 930 step 2) {
            if(Color.alpha(bitmap.getPixel(xx,yy))>30)points.add((xx-480f)/width to (yy-100f)/width)
        }
        bitmap.recycle()
        // V4V setText: stratified samples cover EVERY stroke evenly; particle
        // assignment is permuted separately, never used to sample the mask.
        val targets=FloatArray(count*2)
        val stride=points.size.toFloat()/count
        for(i in 0 until count) {
            val target=points[((i+.5f)*stride).toInt().coerceAtMost(points.lastIndex)]
            val assigned=(i*7919)%count
            val noise=(seed[assigned]-.5f)*.7f/width
            targets[assigned*2]=target.first+noise
            targets[assigned*2+1]=target.second-noise
        }
        return targets
    }
}
