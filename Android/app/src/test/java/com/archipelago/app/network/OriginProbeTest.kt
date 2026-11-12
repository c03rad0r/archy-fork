package com.archipelago.app.network

import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Test

class OriginProbeTest {
    @Test fun reachableListenerAnswers() = runBlocking {
        ServerSocket(0).use { server ->
            assertTrue(probeTcpOrigin("http://127.0.0.1:${server.localPort}/dashboard", 500))
        }
    }

    @Test fun cancellingLosingProbeClosesItsBlockedSocketImmediately() = runBlocking {
        val started = CompletableDeferred<Unit>()
        val closed = CountDownLatch(1)
        val socket = object : Socket() {
            override fun connect(endpoint: SocketAddress?, timeout: Int) {
                started.complete(Unit)
                check(closed.await(5, TimeUnit.SECONDS)) { "Cancellation left connect blocked" }
                throw SocketException("closed")
            }
            override fun close() { closed.countDown() }
        }
        val losing = async { probeTcpOrigin("http://127.0.0.1", 8000) { socket } }
        withTimeout(2000) { started.await(); losing.cancelAndJoin() }
        assertEquals(0L, closed.count)
    }

    @Test fun malformedOriginsDoNotOpenSockets() = runBlocking {
        for (url in listOf("file:///tmp/file", "not a URL", "https://")) {
            assertFalse(probeTcpOrigin(url, 500) { error("should not create socket") })
        }
    }
}
