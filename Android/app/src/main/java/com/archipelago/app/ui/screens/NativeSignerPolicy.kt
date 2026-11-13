package com.archipelago.app.ui.screens

import java.net.URI

/** The native transport binds consent to the launched node origin and app port,
 * never to an identity or origin supplied in a page message. */
internal data class NativeSignerBinding(
    val appOrigin: String,
    val brokerOrigin: String,
    val appId: String,
    val appName: String,
) {
    fun allowsApp(currentUrl: String?, sourceOrigin: String, mainFrame: Boolean): Boolean =
        cloudVideoSenderAllowed(currentUrl, sourceOrigin, setOf(appOrigin), mainFrame)

    fun allowsBroker(currentUrl: String?, sourceOrigin: String, mainFrame: Boolean): Boolean =
        cloudVideoSenderAllowed(currentUrl, sourceOrigin, setOf(brokerOrigin), mainFrame) &&
            runCatching { URI(currentUrl).path == "/nostr-signer" }.getOrDefault(false)
}

internal fun nativeSignerBinding(
    appUrl: String,
    serverUrl: String,
    meshUrl: String?,
): NativeSignerBinding? = runCatching {
    val appOrigin = cloudVideoOrigin(appUrl) ?: return null
    val app = URI(appOrigin)
    val brokerOrigin = listOfNotNull(meshUrl, serverUrl)
        .mapNotNull(::cloudVideoOrigin)
        .firstOrNull { URI(it).host.equals(app.host, ignoreCase = true) } ?: return null
    // Only the known node signer consumers receive this private capability.
    // Unrecognised apps retain their existing launch/provider behaviour.
    val identity = when (app.port) {
        7778 -> "indeedhub" to "IndeeHub"
        8191 -> "blossom" to "Blossom"
        8337 -> "archipelago-source" to "GitWorkshop"
        1337 -> "gashboard" to "Gashboard"
        8095 -> "podsteadr" to "Podsteadr"
        8189 -> "kithmoot" to "KithMoot"
        else -> return null
    }
    NativeSignerBinding(appOrigin, brokerOrigin, identity.first, identity.second)
}.getOrNull()
