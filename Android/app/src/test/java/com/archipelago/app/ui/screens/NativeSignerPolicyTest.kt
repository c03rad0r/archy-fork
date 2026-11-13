package com.archipelago.app.ui.screens

import org.junit.Assert.*
import org.junit.Test

class NativeSignerPolicyTest {
    @Test fun bindsMeshAndLanAppsToTheirOwnDashboardAuthority() {
        val mesh = nativeSignerBinding("http://[fd00::1]:8191/", "https://node.test", "http://[fd00::1]")!!
        assertEquals("blossom", mesh.appId)
        assertEquals("http://[fd00::1]:8191", mesh.appOrigin)
        assertEquals("http://[fd00::1]", mesh.brokerOrigin)
        val lan = nativeSignerBinding("https://node.test:7778/", "https://node.test", "http://[fd00::1]")!!
        assertEquals("https://node.test", lan.brokerOrigin)
        assertEquals("indeedhub", lan.appId)
    }

    @Test fun rejectsOtherNodesCredentialsUnknownPortsAndNonWebSchemes() {
        for (url in listOf("https://evil.test:8191/", "https://node.test.evil.test:8191/",
            "https://user:pass@node.test:8191/", "https://node.test:1234/",
            "https://node.test/", "file:///nostr-signer", "javascript:alert(1)")) {
            assertNull(url, nativeSignerBinding(url, "https://node.test", null))
        }
    }

    @Test fun rejectsSubframesSiblingAppOriginsAndNavigatedDocuments() {
        val binding = nativeSignerBinding("http://[fd00::1]:8191/", "http://[fd00::1]", null)!!
        assertTrue(binding.allowsApp("http://[fd00::1]:8191/page", binding.appOrigin, true))
        assertFalse(binding.allowsApp(binding.appOrigin, binding.appOrigin, false))
        assertFalse(binding.allowsApp("http://[fd00::1]:7778/", "http://[fd00::1]:7778", true))
        assertFalse(binding.allowsApp("https://elsewhere.test/", binding.appOrigin, true))
        assertFalse(binding.allowsApp(binding.appOrigin, "https://[fd00::1]:8191", true))
    }

    @Test fun brokerRepliesRequireExactMainFrameRouteAndOrigin() {
        val binding = nativeSignerBinding("https://node.test:8337/app/archipelago-source/", "https://node.test", null)!!
        assertTrue(binding.allowsBroker("https://node.test/nostr-signer?native=1", "https://node.test", true))
        assertFalse(binding.allowsBroker("https://node.test/dashboard", "https://node.test", true))
        assertFalse(binding.allowsBroker("https://node.test/nostr-signer", "https://node.test", false))
        assertFalse(binding.allowsBroker("https://node.test:8337/nostr-signer", "https://node.test:8337", true))
        assertFalse(binding.allowsBroker("http://node.test/nostr-signer", "http://node.test", true))
    }
}
