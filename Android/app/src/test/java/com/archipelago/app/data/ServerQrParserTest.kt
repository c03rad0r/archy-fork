package com.archipelago.app.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class ServerQrParserTest {
    @Test fun meshIdentityWithoutOptionalFhostUsesPairingUrlHost() {
        val result = ServerQrParser.parse(
            "archipelago://pair?v=1&url=http%3A%2F%2Fnode.local%3A8080&name=Node&fnpub=npub1identity&fip=fd00%3A%3A1",
        ) as PairResult.Success

        assertEquals("node.local", result.fips?.host)
        assertEquals("npub1identity", result.server.npub)
        assertEquals("fd00::1", result.fips?.ula)
    }

    @Test fun pairingWithoutMeshIdentityRemainsLanOnly() {
        val result = ServerQrParser.parse(
            "archipelago://pair?v=1&url=http%3A%2F%2Fnode.local&name=Node",
        ) as PairResult.Success
        assertNull(result.fips)
        assertEquals("", result.server.npub)
    }
}
