package com.archipelago.app.ui.screens

import java.net.URI

/** Preserve the requested path, but only for the saved node's exact origin. */
internal fun meshHttpFallbackUrl(serverUrl: String, meshUrl: String, requestUrl: String): String? {
    return runCatching {
        val server = URI(serverUrl)
        val mesh = URI(meshUrl)
        val request = URI(requestUrl)
        fun valid(uri: URI) = uri.scheme in listOf("http", "https") &&
            uri.host != null && uri.rawUserInfo == null
        fun port(uri: URI) = if (uri.port != -1) uri.port else if (uri.scheme == "https") 443 else 80
        fun sameOrigin(a: URI, b: URI) = a.scheme == b.scheme &&
            a.host.equals(b.host, ignoreCase = true) && port(a) == port(b)
        if (!valid(server) || !valid(mesh) || !valid(request) ||
            !sameOrigin(server, request) || sameOrigin(mesh, request)
        ) return null
        val basePath = server.rawPath.orEmpty().trimEnd('/')
        val path = request.rawPath.orEmpty()
        if (basePath.isNotEmpty() && path != basePath && !path.startsWith("$basePath/")) return null
        val suffix = path.removePrefix(basePath)
        mesh.toString().trimEnd('/') + suffix +
            (request.rawQuery?.let { "?$it" } ?: "") +
            (request.rawFragment?.let { "#$it" } ?: "")
    }.getOrNull()
}
