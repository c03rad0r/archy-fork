package com.archipelago.app.network

import java.net.InetSocketAddress
import java.net.Socket
import java.net.URI
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlin.coroutines.resume

/** A losing origin probe must close its socket when the race cancels it.
 * Cancelling a coroutine alone does not interrupt Socket.connect(). */
internal suspend fun probeTcpOrigin(
    base: String,
    timeoutMs: Int,
    socketFactory: () -> Socket = { Socket() },
): Boolean = withContext(Dispatchers.IO) {
    val address = try {
        val uri = URI(base)
        require(uri.scheme == "http" || uri.scheme == "https")
        val host = requireNotNull(uri.host).removeSurrounding("[", "]")
        InetSocketAddress(host, if (uri.port >= 0) uri.port else if (uri.scheme == "https") 443 else 80)
    } catch (_: Exception) {
        return@withContext false
    }
    suspendCancellableCoroutine { continuation ->
        val socket = socketFactory()
        continuation.invokeOnCancellation { runCatching { socket.close() } }
        val answered = try {
            socket.use { it.connect(address, timeoutMs) }
            true
        } catch (_: Exception) {
            false
        }
        if (continuation.isActive) continuation.resume(answered)
    }
}
