package com.archipelago.app.ui.screens

/** Main-document recovery only. Never replay a form submission or stale navigation. */
internal class WebLoadRecovery {
    enum class Action { IGNORE, RETRY, FAIL }
    private var current: String? = null
    private var retried = false
    private var failed = false

    fun started(url: String?) {
        if (url != current) retried = false
        current = url
        failed = false
    }

    fun failed(url: String?, method: String, transient: Boolean): Action {
        if (url == null || url != current || failed) return Action.IGNORE
        failed = true
        if (transient && method == "GET" && !retried) {
            retried = true
            return Action.RETRY
        }
        return Action.FAIL
    }

    // Chromium also finishes its own error document. That is not recovery.
    fun finished(url: String?): Boolean {
        if (url != current || failed) return false
        retried = false
        return true
    }
}
