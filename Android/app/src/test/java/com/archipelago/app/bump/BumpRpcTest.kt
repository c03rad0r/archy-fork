package com.archipelago.app.bump

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

@RunWith(RobolectricTestRunner::class)
class BumpRpcTest {
    private val peer = BumpInvite("unused", "did:key:zPeer", "a".repeat(64), "Peer", "nonce")
    private fun row(trust:String, seen:String?) = JSONObject().put("did",peer.did).put("pubkey",peer.pubkey)
        .put("trust_level",trust).put("last_seen",seen ?: JSONObject.NULL)
    private fun response(result:JSONObject) = MockResponse().setHeader("Content-Type","application/json")
        .setBody(JSONObject().put("result",result).toString())

    @Test fun savedMembershipIsNotSuccessUntilFreshPeerContact() = runBlocking {
        val server=MockWebServer(); val lists=AtomicInteger(); val sync=AtomicBoolean()
        server.dispatcher=object:Dispatcher() {
            override fun dispatch(request:RecordedRequest):MockResponse {
                return when(JSONObject(request.body.readUtf8()).getString("method")) {
                    "federation.list-nodes" -> {
                        val count=lists.incrementAndGet()
                        response(JSONObject().put("nodes",org.json.JSONArray().put(row("observer",if(count>=3 && sync.get()) "2026-11-12T14:00:00Z" else null))))
                    }
                    "federation.sync-state" -> { sync.set(true); response(JSONObject().put("synced",1)) }
                    else -> MockResponse().setResponseCode(500)
                }
            }
        }
        server.start(); val rpc=BumpRpc(server.url("/").toString().trimEnd('/'),"csrf_token=test; session=test")
        try {
            rpc.connect(peer)
            assertTrue(sync.get()); assertTrue(lists.get()>=3)
        } finally { rpc.close(); server.shutdown() }
    }
    @Test fun existingTrustedRelationshipIsNeverDemoted() = runBlocking {
        val server=MockWebServer()
        server.enqueue(response(JSONObject().put("nodes",org.json.JSONArray().put(row("trusted",null)))))
        server.start(); val rpc=BumpRpc(server.url("/").toString().trimEnd('/'),"")
        try {
            val failure=runCatching { rpc.connect(peer) }.exceptionOrNull()
            assertTrue(failure is IllegalStateException)
            assertEquals(1,server.requestCount)
        } finally { rpc.close(); server.shutdown() }
    }
    @Test fun verificationDeadlineIsAnActionableErrorNotSilentCancellation() = runBlocking {
        val server=MockWebServer()
        server.enqueue(response(JSONObject().put("nodes",org.json.JSONArray()))
            .setBodyDelay(2,java.util.concurrent.TimeUnit.SECONDS))
        server.start()
        val rpc=BumpRpc(server.url("/").toString().trimEnd('/'),"",verificationTimeoutMillis=100)
        try {
            val failure=runCatching { rpc.connect(peer) }.exceptionOrNull()
            assertTrue(failure is IllegalStateException)
            assertTrue(failure?.message.orEmpty().contains("timed out"))
        } finally { rpc.close();server.shutdown() }
    }
    @Test fun redirectsNeverForwardSessionCredentials() = runBlocking {
        val source=MockWebServer(); val other=MockWebServer(); source.start(); other.start()
        source.enqueue(MockResponse().setResponseCode(302).setHeader("Location",other.url("/rpc/v1")))
        val rpc=BumpRpc(source.url("/").toString().trimEnd('/'),"session=secret-test-only")
        try {
            assertTrue(runCatching { rpc.call("federation.list-nodes") }.isFailure)
            assertEquals(0,other.requestCount)
        } finally { rpc.close(); source.shutdown(); other.shutdown() }
    }
}
