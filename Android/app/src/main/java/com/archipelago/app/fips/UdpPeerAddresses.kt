package com.archipelago.app.fips

import java.net.Inet4Address
import java.net.InetAddress
import org.json.JSONArray

/** Match hostname discovery to the embedded core's IPv4 UDP socket.
 *
 * The core currently resolves a hostname to its first answer, even when that
 * answer is IPv6 and its UDP socket is AF_INET. A dual-stack LAN node then
 * fails every UDP handshake and traffic takes the anchor path instead.
 * Resolve only the transient startup config: retain hostnames in DataStore so
 * a later start can discover the node's current address. TCP is untouched.
 */
internal fun resolveUdpPeerAddresses(
    peersJson: String,
    resolve: (String) -> Array<InetAddress> = InetAddress::getAllByName,
): String {
    val peers = JSONArray(peersJson)
    val resolved = mutableMapOf<String, String?>()
    for (i in 0 until peers.length()) {
        val addresses = peers.optJSONObject(i)?.optJSONArray("addresses") ?: continue
        for (j in 0 until addresses.length()) {
            val address = addresses.optJSONObject(j) ?: continue
            if (address.optString("transport") != "udp") continue
            val endpoint = address.optString("addr")
            val host = endpoint.substringBeforeLast(':', "")
            val port = endpoint.substringAfterLast(':').toIntOrNull() ?: continue
            // Numeric IPv4 already needs no DNS. IPv6 requires native transport
            // support; don't reinterpret it as a hostname or corrupt its syntax.
            if (host.isBlank() || ':' in host || host.all { it.isDigit() || it == '.' } || port !in 1..65535) continue
            if (!resolved.containsKey(host)) {
                resolved[host] = try {
                    resolve(host).firstOrNull { it is Inet4Address }?.hostAddress
                } catch (_: java.net.UnknownHostException) {
                    null // Keep the hostname: native retries can resolve it later.
                }
            }
            resolved[host]?.let { address.put("addr", "$it:$port") }
        }
    }
    return peers.toString()
}
