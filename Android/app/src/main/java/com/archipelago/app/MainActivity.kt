package com.archipelago.app

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import com.archipelago.app.ui.navigation.AppNavHost
import com.archipelago.app.ui.screens.finishKioskActivity
import com.archipelago.app.ui.theme.ArchipelagoTheme
import kotlinx.coroutines.flow.MutableStateFlow
import java.util.concurrent.atomic.AtomicBoolean

class MainActivity : ComponentActivity() {
    internal var cloudVideoPip: com.archipelago.app.ui.screens.CloudVideoPip? = null
    override fun onPictureInPictureModeChanged(active: Boolean, config: android.content.res.Configuration) {
        super.onPictureInPictureModeChanged(active, config)
        cloudVideoPip?.modeChanged(active)
    }
    override fun onStop() { cloudVideoPip?.stopped(); super.onStop() }


    // Pairing deep link (archipelago://pair?...) from the launch intent or a
    // later one (launchMode=singleTask). Consumed by AppNavHost.
    private val pendingPairUri = MutableStateFlow<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        // Hold the branded system splash until the nav graph has its launch
        // state — without this the splash dropped at the first composed frame,
        // which was EMPTY (the DataStore read hadn't landed): splash → black
        // flash → UI on every launch.
        val navReady = AtomicBoolean(false)
        val splashStartedAt = SystemClock.uptimeMillis()
        val splash = installSplashScreen()
        // A stalled saved-node read must never trap the user behind Android's
        // system splash. AppNavHost draws a branded recovery surface underneath.
        splash.setKeepOnScreenCondition {
            !navReady.get() && SystemClock.uptimeMillis() - splashStartedAt < 2_500L
        }
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        pendingPairUri.value = intent?.dataString
        setContent {
            ArchipelagoTheme {
                val pairUri by pendingPairUri.collectAsState()
                AppNavHost(
                    pairUri = pairUri,
                    onPairUriConsumed = { pendingPairUri.value = null },
                    onReady = { navReady.set(true) },
                    onRetryLaunch = { recreate() },
                )
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        pendingPairUri.value = intent.dataString
    }

    override fun onDestroy() {
        super.onDestroy()
        // Keep an authorized playing WebView owned by the media service;
        // discard ordinary dashboard state when the task is finished.
        if (isFinishing) finishKioskActivity()
    }
}
