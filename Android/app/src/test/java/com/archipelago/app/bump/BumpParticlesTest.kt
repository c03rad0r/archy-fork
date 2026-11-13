package com.archipelago.app.bump

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import androidx.core.content.res.ResourcesCompat
import com.archipelago.app.R
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.GraphicsMode
import java.io.File

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class BumpParticlesTest {
    private fun render(arrival:Float,success:Float,exchanged:Boolean,time:Float=3f,scatter:Float=0f):Bitmap {
        val typeface=requireNotNull(ResourcesCompat.getFont(RuntimeEnvironment.getApplication(),R.font.montserrat_extrabold))
        val field=BumpParticles(typeface)
        val bitmap=Bitmap.createBitmap(912,2048,Bitmap.Config.ARGB_8888)
        val canvas=Canvas(bitmap); canvas.drawColor(Color.BLACK)
        field.project(912f,2048f,196f,time,arrival,success,exchanged,2.25f,false,scatter=scatter)
        field.draw(canvas,false); field.draw(canvas,true)
        return bitmap
    }
    @Test fun idleAndMergedSpheresCoverBothHemispheres() {
        for(exchanged in listOf(false,true)) {
            val bitmap=render(if(exchanged)1f else 0f,0f,exchanged)
            var above=0;var below=0
            for(y in 650 until 1400)for(x in 100 until 812) {
                if(Color.red(bitmap.getPixel(x,y))>60) { if(y<1024)above++ else below++ }
            }
            assertTrue("Both hemispheres must be populated: $above / $below",above>500 && below>500)
            assertTrue("Idle must not be a polar cap", above.toFloat()/below in .5f..2f)
            bitmap.recycle()
        }
    }
    @Test fun scatterSpreadsParticlesBeforeTheWordSettles() {
        val before=render(1f,.85f,true)
        val scattering=render(1f,.85f,true,scatter=.45f)
        fun outsideWord(bitmap:Bitmap):Int {
            var count=0
            for(y in 0 until bitmap.height step 2)for(x in 0 until bitmap.width step 2) {
                if(y !in 800..1250 && Color.red(bitmap.getPixel(x,y))>30)count++
            }
            return count
        }
        assertTrue("Early scatter must move particles outward, not just fade the unfinished word",
            outsideWord(scattering)>outsideWord(before)+1000)
        before.recycle();scattering.recycle()
    }
    @Test fun settledWordStaysVisibleWhileItsParticlesMove() {
        val first=render(1f,1f,true,3f)
        val later=render(1f,1f,true,4f)
        var changed=0;var lit=0
        for(y in 800 until 1250)for(x in 30 until 882) {
            if(Color.red(first.getPixel(x,y))>60)lit++
            if(first.getPixel(x,y)!=later.getPixel(x,y))changed++
        }
        assertTrue("Word must contain substantial ink",lit>15000)
        assertTrue("Settled particles must keep oscillating",changed>1000)
        // Visual artifacts accompany the quantitative regression for review.
        val directory=File("build/reports/bump-render").apply { mkdirs() }
        File(directory,"peered.png").outputStream().use { first.compress(Bitmap.CompressFormat.PNG,100,it) }
        val sphere=render(0f,0f,false)
        File(directory,"sphere.png").outputStream().use { sphere.compress(Bitmap.CompressFormat.PNG,100,it) }
        sphere.recycle();first.recycle();later.recycle()
    }
}
