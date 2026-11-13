package com.archipelago.app.ui.screens

import org.junit.Assert.*
import org.junit.Test

class WebLoadRecoveryTest {
    @Test fun transientGetRetriesOnceAndErrorDocumentDoesNotCountAsSuccess() {
        val state=WebLoadRecovery()
        state.started("http://node/dashboard")
        assertEquals(WebLoadRecovery.Action.RETRY,state.failed("http://node/dashboard","GET",true))
        assertEquals(WebLoadRecovery.Action.IGNORE,state.failed("http://node/dashboard","GET",true))
        assertFalse(state.finished("http://node/dashboard"))
        state.started("http://node/dashboard")
        assertEquals(WebLoadRecovery.Action.FAIL,state.failed("http://node/dashboard","GET",true))
        assertFalse(state.finished("http://node/dashboard"))
    }
    @Test fun newNavigationIgnoresOldCallbacksAndSuccessfulRetryResetsBudget() {
        val state=WebLoadRecovery()
        state.started("http://node/old")
        state.started("http://node/new")
        assertEquals(WebLoadRecovery.Action.IGNORE,state.failed("http://node/old","GET",true))
        assertFalse(state.finished("http://node/old"))
        assertEquals(WebLoadRecovery.Action.RETRY,state.failed("http://node/new","GET",true))
        state.started("http://node/new")
        assertTrue(state.finished("http://node/new"))
        assertEquals(WebLoadRecovery.Action.RETRY,state.failed("http://node/new","GET",true))
    }
    @Test fun neverReplaysPostOrNonTransientErrors() {
        for ((method,transient) in listOf("POST" to true,"GET" to false)) {
            val state=WebLoadRecovery();state.started("http://node/")
            assertEquals(WebLoadRecovery.Action.FAIL,state.failed("http://node/",method,transient))
        }
    }
}
