package com.sshr.android.data

import android.content.SharedPreferences
import androidx.core.content.edit

/** Small persistent texts; a `null` value removes one. */
interface KeyValue {
    fun get(key: String): String?
    fun set(key: String, value: String?)
    fun keys(): Set<String>
}

class PrefsKeyValue(private val prefs: SharedPreferences) : KeyValue {
    override fun get(key: String): String? = prefs.getString(key, null)

    override fun set(key: String, value: String?) = prefs.edit { if (value == null) remove(key) else putString(key, value) }

    override fun keys(): Set<String> = prefs.all.keys.toSet()
}
