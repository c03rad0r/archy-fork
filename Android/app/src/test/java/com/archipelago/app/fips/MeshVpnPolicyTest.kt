package com.archipelago.app.fips

import android.app.Application
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.net.VpnService
import android.os.Build
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** Check the merged service declaration Android actually resolves, including
 * the API 26 resource fallback. These checks do not emulate system lockdown. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [26, 27, 35], application = Application::class)
class MeshVpnPolicyTest {
    @Test fun systemCanOnlyDiscoverMeshWhereAlwaysOnOptOutIsSupported() {
        val app = RuntimeEnvironment.getApplication()
        val pm = app.packageManager
        val service = pm.getServiceInfo(
            ComponentName(app, ArchyVpnService::class.java),
            PackageManager.GET_META_DATA or PackageManager.MATCH_DISABLED_COMPONENTS,
        )
        val supported = Build.VERSION.SDK_INT >= 27
        assertEquals(supported, service.enabled)
        assertEquals("android.permission.BIND_VPN_SERVICE", service.permission)
        assertFalse(service.exported)
        assertTrue(service.metaData.containsKey(VpnService.SERVICE_META_DATA_SUPPORTS_ALWAYS_ON))
        assertFalse(service.metaData.getBoolean(VpnService.SERVICE_META_DATA_SUPPORTS_ALWAYS_ON, true))
        val resolved = pm.queryIntentServices(
            Intent(VpnService.SERVICE_INTERFACE).setPackage(app.packageName),
            PackageManager.GET_META_DATA,
        ).any { it.serviceInfo.name == ArchyVpnService::class.java.name }
        assertEquals(supported, resolved)
    }

    @Test @Config(sdk = [26])
    fun android80CannotStartDisabledMeshOrRequestConsent() {
        val app = RuntimeEnvironment.getApplication()
        assertFalse(FipsNative.available)
        FipsManager.consentHandled()
        FipsManager.startService(app)
        FipsManager.stopService(app)
        FipsManager.requestMeshRestart(app)
        assertNull(shadowOf(app).nextStartedService)
        assertFalse(FipsManager.consentNeeded.value)
    }
}
