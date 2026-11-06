package com.archipelago.app.ui.screens

import android.webkit.ValueCallback
import android.webkit.WebView
import androidx.core.graphics.Insets
import androidx.core.view.WindowInsetsCompat
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(manifest = Config.NONE, sdk = [28, 35])
class WebViewSafeAreaTest {
    private class RecordingWebView : WebView(RuntimeEnvironment.getApplication()) {
        val scripts = mutableListOf<String>()
        override fun evaluateJavascript(script: String, resultCallback: ValueCallback<String>?) {
            scripts += script
        }
    }

    private fun insets(top: Int, bottom: Int) = WindowInsetsCompat.Builder()
        .setInsets(WindowInsetsCompat.Type.statusBars(), Insets.of(0, top, 0, 0))
        .setInsets(WindowInsetsCompat.Type.navigationBars(), Insets.of(0, 0, 0, bottom))
        .build().toWindowInsets()!!

    @Test fun deliveredInsetsWorkBeforeTheViewHasRootInsets() {
        val view = RecordingWebView()
        try {
            assertNull(view.rootWindowInsets)
            installSafeAreaInsetsListener(view)
            view.dispatchApplyWindowInsets(insets(48, 24))
            val top = (48 / view.resources.displayMetrics.density).toInt()
            val bottom = (24 / view.resources.displayMetrics.density).toInt()
            assertEquals(1, view.scripts.size)
            assertTrue(view.scripts.single().contains("setProperty('--safe-area-top', '${top}px')"))
            assertTrue(view.scripts.single().contains("setProperty('--safe-area-bottom', '${bottom}px')"))
            assertTrue(view.scripts.single().contains("archy-insets"))
        } finally { view.destroy() }
    }

    @Test fun rotationPublishesZeroAndNewDocumentCanForceSameInsets() {
        val view = RecordingWebView()
        try {
            injectSafeAreaVars(view, insets(48, 24))
            injectSafeAreaVars(view, insets(48, 24))
            assertEquals(1, view.scripts.size)
            injectSafeAreaVars(view, insets(48, 24), force = true)
            assertEquals(2, view.scripts.size)
            injectSafeAreaVars(view, insets(0, 0))
            assertEquals(3, view.scripts.size)
            assertTrue(view.scripts.last().contains("setProperty('--safe-area-top', '0px')"))
            assertTrue(view.scripts.last().contains("setProperty('--safe-area-bottom', '0px')"))
        } finally { view.destroy() }
    }
}
