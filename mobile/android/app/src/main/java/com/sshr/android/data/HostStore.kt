package com.sshr.android.data

import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONArray

/** The list of hosts. */
class HostStore(private val store: KeyValue) {
    var hosts by mutableStateOf(load())
        private set

    fun find(id: String): Host? = hosts.find { it.id == id }

    /** Adds the host, or replaces the one with the same id. */
    fun save(host: Host) {
        val known = hosts.any { it.id == host.id }
        Log.i(TAG, "save host ${host.id}, new ${!known}, port ${host.port}, ${host.auth}, fingerprint ${host.fingerprint}")
        change(if (known) hosts.map { if (it.id == host.id) host else it } else hosts + host)
    }

    fun setFingerprint(id: String, fingerprint: String) {
        find(id)?.let { save(it.copy(fingerprint = fingerprint)) }
    }

    fun remove(id: String) {
        Log.i(TAG, "remove host $id")
        change(hosts.filter { it.id != id })
    }

    private fun change(new: List<Host>) {
        store.set(KEY, JSONArray(new.map { it.toJson() }).toString())
        hosts = new
    }

    private fun load(): List<Host> {
        val json = JSONArray(store.get(KEY) ?: return emptyList())
        return (0 until json.length()).map { Host.fromJson(json.getJSONObject(it)) }
    }

    private companion object {
        const val TAG = "sshr"
        const val KEY = "hosts"
    }
}
