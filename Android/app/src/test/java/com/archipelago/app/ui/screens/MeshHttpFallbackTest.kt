package com.archipelago.app.ui.screens

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class MeshHttpFallbackTest {
    private val node = "https://192.0.2.1"
    private val mesh = "http://[fd00::1]:7777"

    @Test fun preservesEncodedPathAndQuery() {
        assertEquals("$mesh/dashboard/a%20b?x=%2F#tab",
            meshHttpFallbackUrl(node, mesh, "$node/dashboard/a%20b?x=%2F#tab"))
    }

    @Test fun refusesPrefixLookalikesAndOtherOrigins() {
        for (url in listOf("$node.evil.test/", "$node:8443/", "https://192.0.2.1@evil.test/",
            "http://192.0.2.1/", "$mesh/dashboard", "not a URL")) {
            assertNull(url, meshHttpFallbackUrl(node, mesh, url))
        }
    }

    @Test fun handlesDefaultPortAndTrailingSlash() {
        assertEquals("$mesh/dashboard", meshHttpFallbackUrl("$node/", "$mesh/", "$node:443/dashboard"))
    }

    @Test fun restrictsConfiguredBasePath() {
        assertEquals("$mesh/dashboard", meshHttpFallbackUrl("$node/base/", mesh, "$node/base/dashboard"))
        assertNull(meshHttpFallbackUrl("$node/base", mesh, "$node/base-other/dashboard"))
    }

    @Test fun refusesNonHttpAndCredentialedMesh() {
        assertNull(meshHttpFallbackUrl(node, "javascript:alert(1)", "$node/"))
        assertNull(meshHttpFallbackUrl(node, "http://user@mesh.test", "$node/"))
    }
}
