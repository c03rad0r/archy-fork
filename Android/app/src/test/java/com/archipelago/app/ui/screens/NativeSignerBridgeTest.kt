package com.archipelago.app.ui.screens

import android.net.Uri
import android.os.Looper
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.Duration

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], application = android.app.Application::class)
class NativeSignerBridgeTest {
    private class Replies : JavaScriptReplyProxy() {
        val messages = mutableListOf<JSONObject>()
        override fun postMessage(message: String) { messages += JSONObject(message) }
        override fun postMessage(message: ByteArray) { error("Unexpected binary response") }
    }
    private lateinit var bridge: NativeSignerBridge
    private lateinit var app: WebView
    private lateinit var broker: WebView
    private lateinit var appReplies: Replies
    private lateinit var brokerReplies: Replies
    private val appOrigin = "http://[fd00::1]:8191"
    private val brokerOrigin = "http://[fd00::1]"

    @Before fun setup() {
        bridge = NativeSignerBridge(nativeSignerBinding(appOrigin, brokerOrigin, null)!!)
        app = WebView(RuntimeEnvironment.getApplication()).apply { loadUrl("$appOrigin/") }
        broker = WebView(RuntimeEnvironment.getApplication()).apply { loadUrl("$brokerOrigin/nostr-signer?native=1") }
        for ((name, value) in listOf("app" to app, "broker" to broker)) {
            NativeSignerBridge::class.java.getDeclaredField(name).apply { isAccessible = true }.set(bridge, value)
        }
        appReplies = Replies(); brokerReplies = Replies()
    }

    private fun appMessage(raw: String, origin: String = appOrigin, main: Boolean = true) {
        NativeSignerBridge::class.java.getDeclaredMethod("receiveApp", WebView::class.java,
            WebMessageCompat::class.java, Uri::class.java, Boolean::class.javaPrimitiveType,
            JavaScriptReplyProxy::class.java).apply { isAccessible = true }
            .invoke(bridge, app, WebMessageCompat(raw), Uri.parse(origin), main, appReplies)
    }
    private fun brokerMessage(raw: String, generation: String = bridge.session, origin: String = brokerOrigin, main: Boolean = true) {
        NativeSignerBridge::class.java.getDeclaredMethod("receiveBroker", WebView::class.java,
            WebMessageCompat::class.java, Uri::class.java, Boolean::class.javaPrimitiveType,
            JavaScriptReplyProxy::class.java, String::class.java).apply { isAccessible = true }
            .invoke(bridge, broker, WebMessageCompat(raw), Uri.parse(origin), main, brokerReplies, generation)
    }
    private fun request(id: Int = 1) = """{"type":"nostr-request","id":$id,"method":"signEvent","params":{"event":{"kind":27235}},"appId":"evil","appOrigin":"https://evil.test"}"""
    private fun ready() = brokerMessage("""{"type":"archipelago:signer-ready"}""")
    private fun ack(session: String = bridge.session) = brokerMessage(JSONObject().put("type", "archipelago:signer-initialized").put("session", session).toString())

    @Test fun requestWaitsForBoundInitAckAndCannotSupplyItsOwnApprovalScope() {
        appMessage(request()); assertTrue(bridge.visible); assertTrue(bridge.active)
        assertTrue(brokerReplies.messages.isEmpty())
        ready()
        val init = brokerReplies.messages.single()
        assertEquals("blossom", init.getString("appId"))
        assertEquals(appOrigin, init.getString("appOrigin"))
        ack("wrong-session"); assertEquals(1, brokerReplies.messages.size)
        ack(); assertEquals("nostr-request", brokerReplies.messages.last().getString("type"))
        ready(); ack(); assertEquals(2, brokerReplies.messages.size)
    }

    @Test fun silentReadDoesNotBlockAppUntilBrokerExplicitlyShowsConsent() {
        appMessage("""{"type":"nostr-request","id":7,"method":"getPublicKey"}""")
        assertTrue(bridge.active)
        assertFalse(bridge.visible)
        ready(); ack()
        brokerMessage("""{"type":"archipelago:signer-show"}""")
        assertTrue(bridge.visible)
    }

    @Test fun rejectsSubframesSiblingOriginsAndUnknownResponseIds() {
        appMessage(request(), main = false)
        appMessage(request(), origin = "http://[fd00::1]:7778")
        assertFalse(bridge.active)
        appMessage(request()); ready(); ack()
        brokerMessage("""{"type":"nostr-response","id":1,"result":"forged"}""", main = false)
        brokerMessage("""{"type":"nostr-response","id":1,"result":"forged"}""", origin = appOrigin)
        brokerMessage("""{"type":"nostr-response","id":2,"result":"unrequested"}""")
        assertTrue(appReplies.messages.isEmpty())
        brokerMessage("""{"type":"nostr-response","id":1,"result":"approved"}""")
        assertEquals("approved", appReplies.messages.single().getString("result"))
    }

    @Test fun navigationRetiresOldProxyAndNeverReplaysTheSigningRequest() {
        appMessage(request()); ready(); ack()
        val oldSession = bridge.session
        app.loadUrl("http://elsewhere.test/")
        bridge.documentStarted()
        brokerMessage("""{"type":"nostr-response","id":1,"result":"stale"}""", generation = oldSession)
        assertTrue(appReplies.messages.isEmpty())
        assertFalse(bridge.active); assertFalse(bridge.visible)
        assertNotEquals(oldSession, bridge.session)
        assertEquals(1, brokerReplies.messages.count { it.optString("type") == "nostr-request" })
    }

    @Test fun userCancellationReturnsOneErrorAndDiscardsLateResponses() {
        appMessage(request(1)); appMessage(request(2)); ready(); ack()
        val oldSession = bridge.session
        bridge.cancel()
        assertEquals(2, appReplies.messages.size)
        assertTrue(appReplies.messages.all { it.has("error") })
        assertEquals("archipelago:signer-cancel", brokerReplies.messages.last().getString("type"))
        brokerMessage("""{"type":"nostr-response","id":1,"result":"late"}""", generation = oldSession)
        assertEquals(2, appReplies.messages.size)
        assertFalse(bridge.visible)
    }

    @Test fun boundedTimeoutRejectsWithoutReplayingOrLeavingInvisibleConsent() {
        appMessage(request()); ready(); ack()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(36))
        assertFalse(bridge.visible); assertFalse(bridge.active)
        assertEquals(1, appReplies.messages.size)
        assertTrue(appReplies.messages.single().getString("error").contains("timed out"))
        assertEquals(1, brokerReplies.messages.count { it.optString("type") == "nostr-request" })
    }

    @Test fun malformedAndExcessiveMessagesCannotCreateUnboundedWork() {
        appMessage("not JSON")
        appMessage("""{"type":"archipelago:signer-init","appId":"evil"}""")
        appMessage(" ".repeat(131073))
        assertFalse(bridge.active)
        for (id in 1..17) appMessage(request(id))
        assertEquals(1, appReplies.messages.size)
        assertTrue(appReplies.messages.single().has("error"))
        ready(); ack()
        assertEquals(16, brokerReplies.messages.count { it.optString("type") == "nostr-request" })
    }
}
