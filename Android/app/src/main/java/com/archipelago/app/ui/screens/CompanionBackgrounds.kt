package com.archipelago.app.ui.screens

import android.content.Context
import androidx.annotation.DrawableRes
import com.archipelago.app.R

/** One rotation shared by the logged-out home, connect, remote and keyboard. */
internal object CompanionBackgrounds {
    private const val PREFS = "companion_backgrounds"
    private const val VISITS = "visits"
    private const val CURRENT = "current"

    private val loginImages = intArrayOf(
        R.drawable.bg_login_1,
        R.drawable.bg_login_2,
        R.drawable.bg_login_3,
        R.drawable.bg_login_4,
        R.drawable.bg_login_5,
        R.drawable.bg_login_6,
    )

    @DrawableRes
    fun next(context: Context): Int {
        val prefs = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val visits = prefs.getInt(VISITS, 0)
        val index = if (visits == 0) -1 else (visits - 1) % loginImages.size
        prefs.edit().putInt(VISITS, visits + 1).putInt(CURRENT, index).apply()
        return imageAt(index)
    }

    @DrawableRes
    fun current(context: Context): Int = imageAt(context.applicationContext
        .getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        .getInt(CURRENT, -1))

    private fun imageAt(index: Int): Int = loginImages.getOrNull(index) ?: R.drawable.bg_synthwave
}
