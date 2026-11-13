package com.archipelago.app.bump

import org.json.JSONObject
import java.math.BigInteger
import java.util.Base64
import java.util.UUID

/** Small, versioned NFC payload. Never carries node login credentials. */
data class BumpInvite(val code: String, val did: String, val pubkey: String, val name: String, val nonce: String) {
    fun encode(): ByteArray = JSONObject().put("v", 1).put("code", code)
        .put("name", name.take(80)).put("nonce", nonce).toString().toByteArray(Charsets.UTF_8)

    companion object {
        const val MAX_BYTES = 4096
        internal fun didForKey(key: String): String {
            require(key.matches(Regex("[0-9a-fA-F]{64}")))
            val bytes = byteArrayOf(0xed.toByte(), 1) + key.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
            val alphabet = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
            var value = BigInteger(1, bytes)
            val encoded = StringBuilder()
            val base = BigInteger.valueOf(58)
            while (value.signum() > 0) {
                val parts = value.divideAndRemainder(base)
                encoded.append(alphabet[parts[1].toInt()]); value = parts[0]
            }
            return "did:key:z" + encoded.reverse().toString()
        }
        fun create(code: String, name: String): BumpInvite = parse(JSONObject().put("v", 1)
            .put("code", code).put("name", name.take(80)).put("nonce", UUID.randomUUID().toString())
            .toString().toByteArray())
        fun parse(bytes: ByteArray): BumpInvite {
            require(bytes.size in 1..MAX_BYTES) { "Invalid Bump invitation size" }
            val envelope = JSONObject(String(bytes, Charsets.UTF_8))
            require(envelope.getInt("v") == 1) { "Update Companion to use this Bump invitation" }
            val nonce = envelope.getString("nonce")
            require(UUID.fromString(nonce).toString() == nonce) { "Invalid Bump session" }
            val code = envelope.getString("code")
            require(code.startsWith("fed1:")) { "Invalid peer invitation" }
            val payload = JSONObject(String(Base64.getUrlDecoder().decode(code.removePrefix("fed1:")), Charsets.UTF_8))
            // Legacy invitations default to trusted in the OS. Never accept them here.
            require(payload.optString("trust") == "observer") { "Bump only accepts observer invitations" }
            val did = payload.getString("did")
            val key = payload.getString("pubkey")
            require(did.startsWith("did:key:") && did.length <= 160 && key.matches(Regex("[0-9a-fA-F]{64}"))) { "Invalid peer identity" }
            require(did == didForKey(key)) { "Peer identity does not match its public key" }
            require(payload.getString("token").matches(Regex("[0-9a-fA-F]{32}"))) { "Invalid invitation token" }
            require(payload.getString("onion").length in 1..256) { "Invalid peer address" }
            return BumpInvite(code, did, key, envelope.optString("name").take(80), nonce)
        }
    }
}

class BumpSameNodeException : IllegalArgumentException("Both phones are connected to the same node. Choose a different node on one phone.")

/** Pure APDU state machine; bounded and ordered, so truncated/replayed writes cannot pair. */
class BumpExchange(private val local: BumpInvite, private val rejected: (Exception) -> Unit = {}, private val received: (BumpInvite) -> Unit) {
    private val output = local.encode()
    private var input = byteArrayOf()
    private var selected = false
    private var committed = false
    @Synchronized fun process(command: ByteArray): ByteArray {
        if (command.contentEquals(SELECT)) {
            if (committed) return BAD
            selected = true
            input = byteArrayOf()
            return byteArrayOf((output.size shr 8).toByte(), output.size.toByte()) + OK
        }
        if (!selected || committed || command.size < 5 || command[0] != 0x80.toByte()) return BAD
        val offset = ((command[2].toInt() and 255) shl 8) or (command[3].toInt() and 255)
        return when (command[1].toInt() and 255) {
            0x10 -> {
                if (command.size != 5 || offset >= output.size) BAD
                else output.copyOfRange(offset, minOf(offset + CHUNK, output.size)) + OK
            }
            0x20 -> {
                val count = command[4].toInt() and 255
                if (count !in 1..CHUNK || command.size != count + 5 || offset != input.size || offset + count > BumpInvite.MAX_BYTES) BAD
                else { input += command.copyOfRange(5, command.size); OK }
            }
            0x30 -> {
                if (command.size != 5 || offset != input.size) return BAD
                val peer = runCatching { BumpInvite.parse(input) }.getOrNull() ?: return BAD
                if (peer.did == local.did || peer.pubkey == local.pubkey) {
                    committed = true
                    input = byteArrayOf()
                    rejected(BumpSameNodeException())
                    return SAME_NODE
                }
                if (peer.nonce == local.nonce) return BAD
                committed = true
                input = byteArrayOf()
                received(peer)
                OK
            }
            else -> BAD
        }
    }
    companion object {
        const val AID = "F0415243485942554D5001"
        const val CHUNK = 224
        val OK = byteArrayOf(0x90.toByte(), 0)
        val BAD = byteArrayOf(0x69, 0x85.toByte())
        val SAME_NODE = byteArrayOf(0x69, 0x86.toByte())
        val SELECT = byteArrayOf(0, 0xA4.toByte(), 4, 0, (AID.length / 2).toByte()) +
            AID.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
        fun command(op: Int, offset: Int, data: ByteArray = byteArrayOf()) =
            byteArrayOf(0x80.toByte(), op.toByte(), (offset shr 8).toByte(), offset.toByte(), data.size.toByte()) + data
        fun payload(response: ByteArray): ByteArray {
            if (response.contentEquals(SAME_NODE)) throw BumpSameNodeException()
            require(response.size >= 2 && response.takeLast(2).toByteArray().contentEquals(OK)) { "Bump interrupted. Hold the phones together and retry." }
            return response.copyOf(response.size - 2)
        }
    }
}
