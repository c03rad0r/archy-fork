package com.archipelago.app.fips

import org.junit.Assert.*
import org.junit.Test
import com.archipelago.app.fips.UsbAttachmentPolicy.Action

class UsbAttachmentPolicyTest {
    @Test fun stableOrStoppedNodeNeverRequestsPermission() {
        val policy = UsbAttachmentPolicy()
        assertEquals(Action.NONE, policy.next("phone", false))
        assertEquals(Action.NONE, policy.next("phone", true))
    }
    @Test fun duplicateNotificationsAndDenialDoNotCausePermissionLoops() {
        val policy = UsbAttachmentPolicy()
        policy.selectGeneration(1)
        assertEquals(Action.ASK, policy.next("phone", false))
        assertEquals(Action.NONE, policy.next("phone", false))
        assertFalse(policy.permissionResult("phone", 1, false))
        policy.selectGeneration(2)
        assertEquals(Action.NONE, policy.next("phone", false))
        policy.detached("phone")
        assertEquals(Action.ASK, policy.next("phone", false))
    }
    @Test fun stalePermissionCannotAuthorizeReplacementGeneration() {
        val policy = UsbAttachmentPolicy()
        policy.selectGeneration(1)
        assertEquals(Action.ASK, policy.next("phone", false))
        policy.selectGeneration(2)
        assertFalse(policy.permissionResult("phone", 1, true))
        assertFalse(policy.permissionResult("unknown", 2, true))
        assertEquals(Action.OPEN, policy.next("phone", true))
        policy.handed("phone", 1)
        assertEquals(Action.OPEN, policy.next("phone", true))
        policy.handed("phone", 2)
        assertEquals(Action.NONE, policy.next("phone", true))
    }
    @Test fun nativeRestartReopensAnAuthorizedAttachmentOnlyOnce() {
        val policy = UsbAttachmentPolicy()
        policy.selectGeneration(1)
        assertEquals(Action.OPEN, policy.next("phone", true))
        policy.handed("phone", 1)
        assertEquals(Action.NONE, policy.next("phone", true))
        policy.selectGeneration(0)
        assertEquals(Action.NONE, policy.next("phone", true))
        policy.selectGeneration(2)
        assertEquals(Action.OPEN, policy.next("phone", true))
        policy.handed("phone", 2)
        assertEquals(Action.NONE, policy.next("phone", true))
    }
    @Test fun attachmentTrackingIsBoundedAndDetachFreesCapacity() {
        val policy = UsbAttachmentPolicy(capacity = 1)
        policy.selectGeneration(1)
        assertEquals(Action.ASK, policy.next("first", false))
        assertEquals(Action.NONE, policy.next("second", false))
        policy.retainAttached(setOf("second"))
        assertEquals(Action.ASK, policy.next("second", false))
        policy.detached("second")
        assertFalse(policy.permissionResult("second", 1, true))
    }
}
