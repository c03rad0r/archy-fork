package com.archipelago.app.fips

import java.net.InetAddress
import java.net.UnknownHostException
import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(manifest = Config.NONE, sdk = [28])
class UdpPeerAddressesTest {
    private fun peers(vararg addresses: Pair<String, String>) =
        """[{"npub":"test-peer","addresses":[${addresses.joinToString { (transport, addr) ->
            """{"transport":"$transport","addr":"$addr","priority":10}"""
        }}]}]"""

    @Test fun ipv6FirstDnsAnswerDoesNotBreakIpv4UdpOrRewriteTcp() {
        val original = peers("udp" to "node.local:2121", "tcp" to "node.local:8443")
        val result = JSONArray(resolveUdpPeerAddresses(original) {
            arrayOf(InetAddress.getByName("2001:db8::1"), InetAddress.getByName("192.0.2.4"))
        }).getJSONObject(0).getJSONArray("addresses")
        assertEquals("192.0.2.4:2121", result.getJSONObject(0).getString("addr"))
        assertEquals("node.local:8443", result.getJSONObject(1).getString("addr"))
        assertTrue(original.contains("node.local:2121"))
        assertEquals(10, result.getJSONObject(0).getInt("priority"))
    }

    @Test fun dnsFailureKeepsRetryableHostnameAndNumericAddressesSkipDns() {
        val input = peers("udp" to "node.local:2121", "udp" to "192.0.2.5:2121", "udp" to "[2001:db8::1]:2121")
        var calls = 0
        val output = resolveUdpPeerAddresses(input) { calls++; throw UnknownHostException() }
        assertEquals(1, calls)
        assertEquals(JSONArray(input).toString(), output)
    }

    @Test fun addressIsResolvedAgainForNextStartupWithoutChangingSavedConfig() {
        val input = peers("udp" to "node.local:2121", "udp" to "node.local:2122")
        var calls = 0
        val first = resolveUdpPeerAddresses(input) { calls++; arrayOf(InetAddress.getByName("192.0.2.4")) }
        val second = resolveUdpPeerAddresses(input) { calls++; arrayOf(InetAddress.getByName("192.0.2.9")) }
        assertEquals(2, calls)
        assertTrue(first.contains("192.0.2.4:2121"))
        assertTrue(second.contains("192.0.2.9:2122"))
    }
}
