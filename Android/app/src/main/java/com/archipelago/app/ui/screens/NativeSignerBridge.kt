package com.archipelago.app.ui.screens

import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.webkit.WebView
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import java.util.UUID

/** Transports requests, never keys or approval decisions. The app and the
 * node-owned consent document remain separate WebViews and separate origins. */
internal class NativeSignerBridge(val binding: NativeSignerBinding) {
    var active by mutableStateOf(false)
        private set
    var visible by mutableStateOf(false)
        private set
    var session by mutableStateOf(UUID.randomUUID().toString())
        private set
    private var disposed = false
    private var app: WebView? = null
    private var broker: WebView? = null
    private var appReply: JavaScriptReplyProxy? = null
    private var brokerReply: JavaScriptReplyProxy? = null
    private var initialized = false
    private var initSent = false
    private var identityPending = false
    private val queued = ArrayDeque<String>()
    private data class Pending(val id: Any, val responseType: String)
    private val pending = linkedMapOf<String, Pending>()
    private val handler = Handler(Looper.getMainLooper())
    private val timeout = Runnable { cancel("Node signing timed out. Try again; do not repeat a dispatched payment.") }

    fun attachApp(view: WebView) {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) return
        app = view
        WebViewCompat.addWebMessageListener(view, "ArchipelagoSigner", setOf(binding.appOrigin),
            object : WebViewCompat.WebMessageListener {
                override fun onPostMessage(web: WebView, message: WebMessageCompat, origin: Uri,
                                           mainFrame: Boolean, reply: JavaScriptReplyProxy) {
                    receiveApp(web, message, origin, mainFrame, reply)
                }
            })
    }

    private fun receiveApp(web: WebView, message: WebMessageCompat, origin: Uri, mainFrame: Boolean, reply: JavaScriptReplyProxy) {
        if (disposed || web !== app || !binding.allowsApp(web.url, origin.toString(), mainFrame)) return
        if (message.type != WebMessageCompat.TYPE_STRING) return
        val raw = message.data ?: return
        if (raw.length > 131072) return
        val data = runCatching { JSONObject(raw) }.getOrNull() ?: return
        val type = data.optString("type")
        if (type !in requestTypes) return
        appReply = reply
        val responseType = responseFor[type]
        if (responseType != null) {
            val id = data.opt("id") ?: return
            if ((id !is String && id !is Number) || id.toString().length !in 1..128) return
            val key = "$responseType:$id"
            // Rental abort is part of the existing purchase protocol,
            // not a second payment request with the same id.
            val cancellation = type == "archipelago-rental-request" && data.optString("action") == "cancel"
            if (!cancellation && (key in pending || pending.size >= 16)) {
                sendApp(JSONObject().put("type", responseType).put("id", id)
                    .put("error", "A signing request is already pending or the queue is full.").toString())
                return
            }
            if (!cancellation) pending[key] = Pending(id, responseType)
        } else if (type == "archipelago:signer-select-identity") {
            identityPending = true
        }
        if (queued.size >= 16) { cancel("Too many pending signing requests. Try again."); return }
        // Attach before sending. Identity and consent requests need the
        // broker's full surface; silent reads stay inert until it explicitly
        // asks to show UI, so a transparent WebView cannot steal app taps.
        active = true
        val silentRead = type == "nostr-request" &&
            data.optString("method") in setOf("getPublicKey", "getRelays")
        if (!silentRead) visible = true
        handler.removeCallbacks(timeout)
        handler.postDelayed(timeout, if (type.startsWith("archipelago-rental") ||
            type.startsWith("archipelago-media")) 180_000 else 35_000)
        if (initialized) sendBroker(raw) else queued.addLast(raw)
    }

    fun attachBroker(view: WebView) {
        val generation = session
        broker = view
        WebViewCompat.addWebMessageListener(view, "ArchipelagoSignerHost", setOf(binding.brokerOrigin),
            object : WebViewCompat.WebMessageListener {
                override fun onPostMessage(web: WebView, message: WebMessageCompat, origin: Uri,
                                           mainFrame: Boolean, reply: JavaScriptReplyProxy) {
                    receiveBroker(web, message, origin, mainFrame, reply, generation)
                }
            })
    }

    private fun receiveBroker(web: WebView, message: WebMessageCompat, origin: Uri, mainFrame: Boolean, reply: JavaScriptReplyProxy, generation: String) {
        if (disposed || generation != session || web !== broker ||
            !binding.allowsBroker(web.url, origin.toString(), mainFrame)) return
        if (message.type != WebMessageCompat.TYPE_STRING) return
        val raw = message.data ?: return
        if (raw.length > 262144) return
        val data = runCatching { JSONObject(raw) }.getOrNull() ?: return
        when (val type = data.optString("type")) {
            "archipelago:signer-ready" -> {
                if (initSent) return
                brokerReply = reply
                initSent = true
                sendBroker(JSONObject().put("type", "archipelago:signer-init")
                    .put("appId", binding.appId).put("appName", binding.appName)
                    .put("appOrigin", binding.appOrigin).put("session", generation).toString())
            }
            "archipelago:signer-initialized" -> {
                if (!initSent || initialized || data.optString("session") != generation) return
                initialized = true
                while (queued.isNotEmpty()) sendBroker(queued.removeFirst())
            }
            "archipelago:signer-show" -> if (initSent) visible = true
            "archipelago:signer-hide" -> if (initialized) {
                visible = false
                if (pending.isEmpty() && !identityPending) handler.removeCallbacks(timeout)
            }
            else -> {
                if (!initSent || type !in responseTypes) return
                if (type == "archipelago:signer-identity" || type == "archipelago:signer-identity-cancelled") {
                    identityPending = false
                } else if (type.endsWith("-response")) {
                    val key = "$type:${data.opt("id")}"
                    if (pending.remove(key) == null) return
                }
                sendApp(raw)
            }
        }
    }

    private fun sendApp(raw: String) {
        if (!disposed && binding.allowsApp(app?.url, binding.appOrigin, true)) {
            runCatching { appReply?.postMessage(raw) }
        }
    }

    private fun sendBroker(raw: String) {
        if (!disposed && binding.allowsBroker(broker?.url, binding.brokerOrigin, true)) {
            runCatching { brokerReply?.postMessage(raw) }
        }
    }

    fun documentStarted() = cancel("App navigation cancelled the pending signing request.")

    fun cancel(reason: String = "Signing cancelled.") {
        // Cancellation is best effort; a dispatched payment is never replayed.
        if (initialized) sendBroker(JSONObject().put("type", "archipelago:signer-cancel")
            .put("session", session).toString())
        for (request in pending.values) sendApp(JSONObject().put("type", request.responseType)
            .put("id", request.id).put("error", reason).toString())
        if (identityPending) sendApp(JSONObject().put("type", "archipelago:signer-identity-cancelled").toString())
        pending.clear(); queued.clear(); identityPending = false
        handler.removeCallbacks(timeout)
        initialized = false; initSent = false
        appReply = null; brokerReply = null; broker = null
        visible = false; active = false
        session = UUID.randomUUID().toString()
    }

    fun dispose() {
        cancel()
        disposed = true
        app?.let { view ->
            if (WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
                WebViewCompat.removeWebMessageListener(view, "ArchipelagoSigner")
            }
        }
        app = null
    }

    companion object {
        private val responseFor = mapOf(
            "nostr-request" to "nostr-response",
            "archipelago-rental-request" to "archipelago-rental-response",
            "archipelago-media-registration-request" to "archipelago-media-registration-response",
        )
        private val requestTypes = responseFor.keys + setOf(
            "archipelago:signer-select-identity", "archipelago:signer-clear-session",
        )
        private val responseTypes = responseFor.values + setOf(
            "archipelago:signer-identity", "archipelago:signer-identity-cancelled",
            "archipelago-rental-progress", "archipelago-media-registration-progress",
        )
    }
}
