package com.archipelago.app.bump

import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

private fun Context.activity(): Activity? = when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.activity()
    else -> null
}

/** Overlay retains the dashboard/WebView, so returning never reloads the node. */
@Composable
fun BumpScreen(origin: String?, cookie: String, nodeName: String, onClose: () -> Unit, previewEnabled: Boolean = false) {
    val context = LocalContext.current
    val sounds = remember { BumpSounds(context) }
    val activity = remember { context.activity() }
    val nfc = remember { activity?.let(::BumpNfc) }
    val rpc = remember(origin, cookie) { origin?.let { BumpRpc(it, cookie) } }
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var exitProgress by remember { mutableFloatStateOf(0f) }
    var attempt by remember { mutableIntStateOf(0) }
    var mode by remember { mutableStateOf("choose") }
    var status by remember { mutableStateOf("Bring your nodes together") }
    var error by remember { mutableStateOf<String?>(null) }
    var exchanged by remember { mutableStateOf(false) }
    var verified by remember { mutableStateOf(false) }
    var peer by remember { mutableStateOf<BumpInvite?>(null) }
    var nfcModal by remember { mutableStateOf(nfc?.available() == true && !nfc.enabled()) }
    val reduced = !ValueAnimator.areAnimatorsEnabled()
    val view = LocalView.current
    DisposableEffect(view) {
        // Only Bump's dialog owns immersive mode. Never change the dashboard's
        // activity window: hiding its bars also collapses its safe-area layout.
        val window = (view.parent as? DialogWindowProvider)?.window
        window?.let {
            WindowCompat.getInsetsController(it, view).apply {
                systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                hide(WindowInsetsCompat.Type.systemBars())
            }
        }
        onDispose { }
    }
    LaunchedEffect(Unit) {
        if (!previewEnabled) { mode="live"; attempt++ }
    }
    BackHandler(onBack = onClose)
    DisposableEffect(lifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE) { nfc?.stop(); onClose() }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer); nfc?.stop(); rpc?.close(); sounds.close() }
    }
    LaunchedEffect(attempt) {
        if (attempt == 0 || mode == "choose") return@LaunchedEffect
        error = null; exchanged = false; verified = false
        try {
            if (mode.startsWith("preview")) {
                status = "Hold the phones together"
                delay(700)
                exchanged = true
                status = "Connecting…"
                delay(if (mode == "preview-slow") 6500 else 1500)
                if (mode == "preview-failure") error("Could not reach the peer. Your invitation is exchanged; retry verification.")
                verified = true
                status = "Connected as observers"
            } else {
                check(nfc?.available() == true) { "This phone does not support NFC Bump." }
                val transport = requireNotNull(nfc)
                check(transport.enabled()) { "Turn on NFC, then open Bump again." }
                val api = requireNotNull(rpc) { "Open your node dashboard and sign in first" }
                transport.hold()
                status = "Preparing…"
                val local = api.prepare(nodeName)
                status = "Hold the phones together"
                val remote = transport.exchange(local)
                peer = remote
                exchanged = true
                status = "Connecting to ${remote.name.ifBlank { "your peer" }}…"
                api.connect(remote)
                verified = true
                status = "Connected as observers"
            }
        } catch (e: CancellationException) { throw e }
        catch (e: Exception) { error = e.message ?: "Could not connect. Please retry."; status = "Connection not confirmed" }
    }
    Box(Modifier.fillMaxSize().graphicsLayer { alpha=1f-exitProgress }.background(Color.Black)) {
        key(attempt) { BumpArtwork(exchanged,verified,error!=null,reduced,onClose,{ exitProgress=it },sounds) }
        Column(Modifier.align(Alignment.BottomCenter).navigationBarsPadding().padding(bottom=28.dp, start=24.dp, end=24.dp),
            horizontalAlignment=Alignment.CenterHorizontally) {
            if (error != null) {
                Text(if(mode.startsWith("preview")) "Connection failed" else error.orEmpty(),color=Color.White.copy(alpha=.7f),
                    style=MaterialTheme.typography.bodyMedium,textAlign=TextAlign.Center,
                    modifier=Modifier.fillMaxWidth().padding(bottom=10.dp))
                if(mode=="live") TextButton(onClick={
                    if(peer==null) { attempt++; return@TextButton }
                    scope.launch {
                        error=null
                        try { requireNotNull(rpc).connect(requireNotNull(peer)); verified=true }
                        catch(e:CancellationException) { throw e }
                        catch(e:Exception) { error=e.message }
                    }
                }) { Text("Retry",color=Color.White) }
            } else if(mode=="live" && !verified) {
                Text(if(exchanged) "Connecting" else status,color=Color.White.copy(alpha=.5f),style=MaterialTheme.typography.bodySmall,
                    modifier=Modifier.padding(bottom=10.dp))
            }
            // Explicit development opt-in; normal peering never offers simulation.
            if(previewEnabled) Row(horizontalArrangement=Arrangement.spacedBy(16.dp)) {
                listOf("Fast" to "preview-fast","Slow" to "preview-slow","Failure" to "preview-failure").forEach { (label,next) ->
                    TextButton(onClick={ exchanged=false; verified=false; error=null; mode=next; peer=null; attempt++ }) {
                        Text(label,color=Color.White.copy(alpha=.7f))
                    }
                }
            }
            if(mode.startsWith("preview")) Text("Preview",color=Color.White.copy(alpha=.3f),style=MaterialTheme.typography.labelSmall)
            Spacer(Modifier.height(22.dp))
            IconButton(onClick=onClose,modifier=Modifier.size(56.dp).border(1.dp,Color.White.copy(alpha=.35f),CircleShape)) {
                Icon(Icons.Rounded.Close,contentDescription="Close Bump",tint=Color.White,modifier=Modifier.size(24.dp))
            }
        }
    }
    if(nfcModal) AlertDialog(
        onDismissRequest={ nfcModal=false; if(!previewEnabled)onClose() },
        containerColor=Color(0xFF151515),titleContentColor=Color.White,textContentColor=Color.White.copy(alpha=.7f),
        title={ Text("Turn on NFC") },
        text={ Text("NFC lets your phones exchange observer invitations when you bring them together.") },
        confirmButton={ TextButton(onClick={ context.startActivity(Intent(Settings.ACTION_NFC_SETTINGS)) }) { Text("Open settings",color=Color.White) } },
        dismissButton={ TextButton(onClick={ nfcModal=false; if(!previewEnabled)onClose() }) { Text(if(previewEnabled) "Preview instead" else "Cancel",color=Color.White) } },
    )
}
