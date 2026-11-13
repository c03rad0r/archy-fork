package com.archipelago.app.fips

/** One permission request per physical attachment, bounded across native restarts. */
internal class UsbAttachmentPolicy(private val capacity: Int = 8) {
    enum class Action { NONE, ASK, OPEN }
    private data class Entry(var asked: Boolean = false, var pending: Long? = null, var handed: Long? = null)
    private val entries = linkedMapOf<String, Entry>()
    var generation: Long = 0
        private set

    fun selectGeneration(value: Long) { generation = value }
    fun retainAttached(keys: Set<String>) { entries.keys.retainAll(keys) }
    fun detached(key: String) { entries.remove(key) }
    fun next(key: String, permission: Boolean): Action {
        if (generation <= 0) return Action.NONE
        val entry = entries[key] ?: run {
            if (entries.size >= capacity) return Action.NONE
            Entry().also { entries[key] = it }
        }
        if (entry.pending != null || entry.handed == generation) return Action.NONE
        if (permission) return Action.OPEN
        if (entry.asked) return Action.NONE
        entry.asked = true
        entry.pending = generation
        return Action.ASK
    }
    fun permissionResult(key: String, requestedGeneration: Long, granted: Boolean): Boolean {
        val entry = entries[key] ?: return false
        if (entry.pending != requestedGeneration) return false
        entry.pending = null
        return granted && generation > 0 && generation == requestedGeneration
    }
    fun handed(key: String, expectedGeneration: Long) {
        if (generation == expectedGeneration) entries[key]?.handed = expectedGeneration
    }
}
