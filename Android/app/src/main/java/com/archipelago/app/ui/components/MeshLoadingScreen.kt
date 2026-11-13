package com.archipelago.app.ui.components

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Text
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.archipelago.app.R
import com.archipelago.app.ui.theme.BitcoinOrange
import com.archipelago.app.ui.theme.ErrorRed
import com.archipelago.app.ui.theme.SurfaceBlack
import com.archipelago.app.ui.theme.TextMuted
import com.archipelago.app.ui.theme.TextPrimary

/**
 * Full-screen loader shown while the app is dialing a node.
 *
 * Two faces, because they are two different promises:
 *  - [mesh] `true` — a FIPS node: the branded "F*CK IPs" screen, because what
 *    is loading really is a connection to a cryptographic identity, not an IP.
 *  - [mesh] `false` — a plain node reached over the network like anything
 *    else. No mesh branding at all: claiming the mesh is carrying a connection
 *    it isn't is worse than an anonymous spinner.
 */
@Composable
fun MeshLoadingScreen(
    mesh: Boolean = true,
    nodeName: String = "",
    done: Boolean = false,
) {
    Box(
        Modifier
            .fillMaxSize()
            .background(SurfaceBlack),
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            // The app's own badge — the same ringed mark as the launcher icon
            // and the system splash, so launch → splash → this screen is one
            // continuous identity.
            LoadingParticleSphere()
            Spacer(Modifier.height(8.dp))
            Text(
                text = if (mesh) buildAnnotatedString {
                    withStyle(SpanStyle(color = ErrorRed)) { append("F*CK") }
                    withStyle(SpanStyle(color = TextPrimary)) { append(" IPS MESH") }
                } else AnnotatedString("CONNECTING"),
                color = TextPrimary,
                fontSize = 16.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = 4.sp,
            )
            Spacer(Modifier.height(10.dp))
            Text(
                text = when {
                    mesh -> "Dialing your node by its key — no IPs harmed"
                    nodeName.isNotBlank() -> "Reaching $nodeName"
                    else -> "Reaching your node"
                },
                color = if (done) TextPrimary else TextMuted,
                fontSize = 13.sp,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(horizontal = 32.dp),
            )
            Spacer(Modifier.height(28.dp))
            SlidingLoader(
                modifier = Modifier.width(220.dp),
                done = done,
            )
        }
    }
}

/** First frame while the saved node choice is being read. Keeps an Activity
 * recreation recoverable even if that read stalls indefinitely. */
@Composable
fun LaunchLoadingScreen(slow: Boolean, onRetry: () -> Unit) {
    Box(
        Modifier.fillMaxSize().background(SurfaceBlack),
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            ArchipelagoBadge(contentDescription = null, modifier = Modifier.size(112.dp))
            Spacer(Modifier.height(24.dp))
            Text(
                text = if (slow) "Still loading saved nodes" else "Opening Companion",
                color = TextPrimary,
                fontSize = 16.sp,
                fontWeight = FontWeight.Bold,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(24.dp))
            SlidingLoader(modifier = Modifier.width(220.dp))
            if (slow) {
                Spacer(Modifier.height(24.dp))
                Button(
                    onClick = onRetry,
                    colors = ButtonDefaults.buttonColors(
                        containerColor = BitcoinOrange,
                        contentColor = SurfaceBlack,
                    ),
                ) {
                    Text("Try again")
                }
            }
        }
    }
}
