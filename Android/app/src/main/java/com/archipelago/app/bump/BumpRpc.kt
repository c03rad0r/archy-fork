package com.archipelago.app.bump

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONObject
import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** Session cookies are captured from the current, validated node origin only.
 * Redirects and automatic mutation retries are forbidden; no cookie persistence.
 */
class BumpRpc(private val origin: String, private val cookie: String, private val verificationTimeoutMillis: Long = 60_000) {
    private val client = OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
        .retryOnConnectionFailure(false).connectTimeout(8, TimeUnit.SECONDS)
        .callTimeout(45, TimeUnit.SECONDS).build()
    suspend fun call(method: String, params: JSONObject = JSONObject()): JSONObject = withContext(Dispatchers.IO) {
        val body = JSONObject().put("method", method).put("params", params).toString()
        val builder = Request.Builder().url("${origin.trimEnd('/')}/rpc/v1")
            .header("Cookie", cookie).header("Origin", origin)
            .post(body.toRequestBody("application/json".toMediaType()))
        cookie.split(';').map { it.trim() }.firstOrNull { it.startsWith("csrf_token=") }
            ?.substringAfter('=')?.let { builder.header("X-CSRF-Token", it) }
        suspendCancellableCoroutine<JSONObject> { continuation ->
            val call = client.newCall(builder.build())
            continuation.invokeOnCancellation { call.cancel() }
            call.enqueue(object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (continuation.isActive) continuation.resumeWithException(e)
                }
                override fun onResponse(call: Call, response: Response) {
                    // Parse on OkHttp's worker while cancellation still owns the
                    // call, including a stalled response body (not just headers).
                    val result = runCatching {
                        response.use {
                            check(it.code != 401 && it.code != 403) { "Sign in to your node, then open Bump again" }
                            check(it.isSuccessful) { "Your node could not complete Bump (${it.code})" }
                            val json = JSONObject(it.body?.string() ?: error("Empty node response"))
                            check(!json.has("error") || json.isNull("error")) { "Your node could not complete this step. Please retry." }
                            json.getJSONObject("result")
                        }
                    }
                    if (continuation.isActive) result.fold(continuation::resume, continuation::resumeWithException)
                }
            })
        }
    }

    suspend fun prepare(name: String): BumpInvite = BumpInvite.create(
        call("federation.invite", JSONObject().put("trust_level", "observer")).getString("code"), name)

    private suspend fun peer(did: String): JSONObject? {
        val nodes = call("federation.list-nodes", JSONObject().put("fresh", true)).getJSONArray("nodes")
        return (0 until nodes.length()).map { nodes.getJSONObject(it) }.firstOrNull { it.optString("did") == did }
    }

    /** A saved row isn't success: wait for a fresh authenticated state exchange.
     * Existing trusted/untrusted relationships are never overwritten by Bump.
     */
    suspend fun connect(invite: BumpInvite) {
        val confirmed = withTimeoutOrNull(verificationTimeoutMillis) {
        val existing = peer(invite.did)
        check(existing == null || existing.optString("trust_level") == "observer") {
            "These nodes already have a relationship. Manage its permissions in Web5."
        }
        val before = existing?.optString("last_seen")
        if (existing == null) {
            val joined = call("federation.join", JSONObject().put("code", invite.code))
            val node = joined.getJSONObject("node")
            check(joined.optBoolean("joined") && node.optString("did") == invite.did &&
                node.optString("pubkey").equals(invite.pubkey, true) && node.optString("trust_level") == "observer") {
                "The node has not confirmed this observer relationship"
            }
        }
        coroutineScope {
            // New nodes can target just this peer; older nodes ignore did. Polling
            // the row lets a healthy peer finish without waiting for unrelated peers.
            val syncing = async { runCatching { call("federation.sync-state", JSONObject().put("did", invite.did)) } }
            try {
                repeat(30) {
                    val row = peer(invite.did)
                    val seen = row?.optString("last_seen")
                    if (row != null && row.optString("pubkey").equals(invite.pubkey, true) &&
                        row.optString("trust_level") == "observer" && !seen.isNullOrBlank() && seen != "null" && seen != before) return@coroutineScope
                    delay(700)
                }
                error("Invitation exchanged. Your peer is still connecting; retry verification shortly.")
            } finally { syncing.cancel() }
        }
        true
        }
        check(confirmed == true) { "Invitation exchanged. Verification timed out; retry when both nodes are online." }
    }
    fun close() { client.dispatcher.cancelAll(); client.connectionPool.evictAll() }
}
