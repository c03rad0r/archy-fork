package com.archipelago.app.ui.screens

import android.content.BroadcastReceiver
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.view.View
import android.webkit.WebChromeClient
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import com.archipelago.app.MainActivity
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.UUID

/** Exercises the actual receiver with simulated Android activity/WebView/PiP.
 * No MainActivity lifecycle is started, avoiding application/FIPS startup.
 * These ownership regressions do not establish physical-device acceptance.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], application = android.app.Application::class)
class CloudVideoPipAcquisitionTest {
    private class Replies : JavaScriptReplyProxy() {
        val messages = mutableListOf<JSONObject>()
        override fun postMessage(message: String) { messages += JSONObject(message) }
        override fun postMessage(message: ByteArray) { error("Unexpected binary reply") }
    }
    private lateinit var activity: MainActivity
    private lateinit var fullscreen: WebViewFullscreen
    private lateinit var pip: CloudVideoPip
    private lateinit var web: WebView
    private val a = "11111111-1111-4111-8111-111111111111"
    private val b = "22222222-2222-4222-8222-222222222222"
    private lateinit var pa: Replies
    private lateinit var pb: Replies
    private var hidden = 0

    private fun field(name: String) = CloudVideoPip::class.java.getDeclaredField(name).apply { isAccessible = true }
    private fun get(name: String): Any? = field(name).get(pip)
    private fun events(p: Replies) = p.messages.filter { it.optString("type") == "event" }.map { it.toString() }
    private fun state() = listOf(get("session"), get("reply"), get("playing"), get("ratio"), get("entered"), get("registered"), fullscreen.isActive, hidden, events(pa), events(pb))
    private fun arm(id: String) = JSONObject().put("id", id).put("action", "arm")
        .put("width", if (id == a) 1920 else 640).put("height", if (id == a) 1080 else 480).put("playing", id == a)
    private fun action(name: String, session: String) = JSONObject().put("id", UUID.randomUUID().toString()).put("action", name).put("session", session)
    private fun receive(request: JSONObject, proxy: Replies): JSONObject {
        val method = CloudVideoPip::class.java.getDeclaredMethod("receive", WebView::class.java, WebMessageCompat::class.java,
            Uri::class.java, Boolean::class.javaPrimitiveType, JavaScriptReplyProxy::class.java, Set::class.java).apply { isAccessible = true }
        val oldSize = proxy.messages.size
        method.invoke(pip, web, WebMessageCompat(request.toString()), Uri.parse("https://node.test"), true, proxy, setOf("https://node.test"))
        assertTrue("request must produce a response", proxy.messages.size > oldSize)
        val response = proxy.messages.last()
        assertEquals(request.getString("id"), response.getString("id"))
        return response
    }
    private fun accepted(response: JSONObject) { assertFalse(response.toString(), response.has("error")) }
    private fun refused(response: JSONObject) { assertTrue(response.toString(), response.opt("error") is String); assertFalse(response.has("session")) }
    private fun acquireA() { val response = receive(arm(a), pa); accepted(response); assertEquals(a, response.getString("session")); assertSame(pa, get("reply")) }
    private fun showFullscreen() {
        fullscreen.show(View(activity), object : WebChromeClient.CustomViewCallback { override fun onCustomViewHidden() { hidden++ } })
        assertTrue(fullscreen.isActive)
    }
    private fun enterA() {
        showFullscreen()
        val response = receive(action("enter", a), pa)
        accepted(response); assertTrue(response.getBoolean("active")); assertEquals(true, get("entered"))
    }
    private fun loserArmPreservesOwner() {
        val before = state()
        refused(receive(arm(b), pb))
        assertEquals(before, state()); assertSame(pa, get("reply"))
    }

    @Before fun setup() {
        activity = Robolectric.buildActivity(MainActivity::class.java).get()
        // Use the real merged permission instead of bypassing receiver
        // registration in a manifest-free fixture. Suppress only app startup.
        val permission = "${activity.packageName}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"
        assertEquals(PackageManager.PERMISSION_GRANTED,
            activity.packageManager.checkPermission(permission, activity.packageName))
        val declaration = activity.packageManager.getPermissionInfo(permission, 0)
        assertEquals(android.content.pm.PermissionInfo.PROTECTION_SIGNATURE,
            declaration.protectionLevel and android.content.pm.PermissionInfo.PROTECTION_MASK_BASE)
        // Robolectric's process-level Context permission state is independent
        // of PackageManager's manifest grant. Model that install-time grant,
        // then let the real ContextCompat registration enforce it normally.
        shadowOf(activity.application).grantPermissions(permission)
        assertEquals(PackageManager.PERMISSION_GRANTED,
            androidx.core.content.ContextCompat.checkSelfPermission(activity, permission))
        shadowOf(activity.packageManager).setSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE, true)
        fullscreen = WebViewFullscreen(activity)
        pip = CloudVideoPip(activity, fullscreen)
        web = WebView(activity).apply { loadUrl("https://node.test/cloud") }
        // Skip listener installation only; receive retains its view/origin/main-frame checks.
        field("webView").set(pip, web)
        pa = Replies(); pb = Replies(); hidden = 0
    }

    @Test fun preEntryContender() { acquireA(); loserArmPreservesOwner() }

    @Test fun sameIdRepeat() {
        acquireA(); val before = state()
        refused(receive(arm(a), pb))
        assertEquals(before, state()); assertSame(pa, get("reply"))
    }

    @Test fun winnerSurvives() {
        acquireA(); loserArmPreservesOwner(); enterA()
        val loserBefore = pb.messages.map { it.toString() }
        val receiver = get("receiver") as BroadcastReceiver
        receiver.onReceive(activity, Intent(get("action") as String).putExtra("session", a))
        assertEquals("command", pa.messages.last().getString("state"))
        assertEquals("pause", pa.messages.last().getString("command"))
        assertEquals(a, pa.messages.last().getString("session"))
        assertEquals(loserBefore, pb.messages.map { it.toString() })
    }

    @Test fun loserStateRelease() {
        acquireA(); loserArmPreservesOwner(); showFullscreen()
        val before = state()
        refused(receive(action("state", b).put("playing", false), pb)); assertEquals(before, state())
        refused(receive(action("release", b), pb)); assertEquals(before, state())
    }

    @Test fun enteredContender() { acquireA(); enterA(); loserArmPreservesOwner() }

    @Test fun resetButEntered() {
        acquireA(); enterA(); accepted(receive(action("release", a), pa))
        assertNull(get("session")); assertNull(get("reply")); assertEquals(true, get("entered"))
        val before = state(); refused(receive(arm(b), pb)); assertEquals(before, state())
    }

    @Test fun safeRetirement() {
        acquireA(); enterA(); accepted(receive(action("release", a), pa))
        activity.moveTaskToBack(true)
        pip.modeChanged(false)
        assertNull(get("session")); assertEquals(false, get("entered"))
        val response = receive(arm(b), pb)
        accepted(response); assertEquals(b, response.getString("session")); assertSame(pb, get("reply"))
        assertEquals(false, get("playing"))
    }
}
