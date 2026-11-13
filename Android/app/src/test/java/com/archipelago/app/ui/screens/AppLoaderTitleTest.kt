package com.archipelago.app.ui.screens

import org.junit.Assert.assertEquals
import org.junit.Test

class AppLoaderTitleTest {
    @Test fun catalogNameSurvivesRawMeshAndPageTitles() {
        assertEquals("Immich", appLoaderTitle("Immich", "http://[fd00::1]:2283/", "Archipelago"))
        assertEquals("Immich", appLoaderTitle("Immich", "Photos - Immich", "Archipelago"))
    }

    @Test fun unknownAppsNeverUseAnAddressAsLoaderTitle() {
        assertEquals("Archipelago", appLoaderTitle(null, "http://[fd00::1]:2283/", "Archipelago"))
        assertEquals("Archipelago", appLoaderTitle(null, "[fd00::1]", "Archipelago"))
        assertEquals("Archipelago", appLoaderTitle(null, "192.168.1.4:2283", "Archipelago"))
        assertEquals("Gallery", appLoaderTitle(null, "Gallery", "Archipelago"))
    }
}
