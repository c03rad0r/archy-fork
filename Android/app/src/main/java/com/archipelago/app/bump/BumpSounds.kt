package com.archipelago.app.bump

import android.content.Context
import android.media.AudioAttributes
import android.media.SoundPool
import com.archipelago.app.R
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull

/** Exact Hyprgate boot-intro-animation clips and levels from FirstTouchGate.
 * Preload off the draw path; media usage follows the user's media volume. */
class BumpSounds(context:Context) {
    private val ready=ConcurrentHashMap.newKeySet<Int>()
    private val pool=SoundPool.Builder().setMaxStreams(2).setAudioAttributes(
        AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build()).build()
    private val intro:Int
    private val hover:Int
    private var introStream=0
    private var hoverStream=0
    init {
        pool.setOnLoadCompleteListener { _,id,status -> if(status==0)ready.add(id) }
        intro=pool.load(context,R.raw.bump_hyprgate_intro,1)
        hover=pool.load(context,R.raw.bump_hyprgate_hover,1)
    }
    suspend fun awaitReady() {
        withTimeoutOrNull(600) { while(!ready.contains(intro)||!ready.contains(hover))delay(10) }
    }
    fun entrance() {
        if(ready.contains(intro)) { pool.stop(introStream); introStream=pool.play(intro,.55f,.55f,1,0,1f) }
    }
    fun wave() {
        if(ready.contains(hover)) { pool.stop(hoverStream); hoverStream=pool.play(hover,.45f,.45f,1,0,1f) }
    }
    fun stop() { pool.stop(introStream);pool.stop(hoverStream);introStream=0;hoverStream=0 }
    fun close() { stop();pool.release();ready.clear() }
}
