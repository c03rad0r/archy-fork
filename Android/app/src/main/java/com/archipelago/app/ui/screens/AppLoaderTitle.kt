package com.archipelago.app.ui.screens

/** Keep a catalogued app's name stable while WebView reports provisional URL titles. */
internal fun appLoaderTitle(appName: String?, pageTitle: String?, fallback: String): String {
    appName?.trim()?.takeIf { it.isNotEmpty() }?.let { return it }
    val reported = pageTitle?.trim().orEmpty()
    if (reported.isEmpty() || reported.contains("://") || reported.startsWith("[") ||
        reported.matches(Regex("^\\d+(\\.\\d+){3}(:\\d+)?$"))) return fallback
    return reported
}
