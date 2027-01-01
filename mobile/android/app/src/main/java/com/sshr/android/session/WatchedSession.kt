package com.sshr.android.session

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.sshr.core.ExternalInfo
import com.sshr.core.ProgressItem
import com.sshr.core.ProgressState
import com.sshr.core.ProgressUpdate

/** An entry of the progress on screen. `id` stays the same while others are added and removed. */
data class ProgressEntry(val id: Long, val item: ProgressItem)

/** A Claude session that runs elsewhere on the host and is only looked at. */
class WatchedSession(info: ExternalInfo) {
    /** As last listed, also after the process has ended. */
    var info by mutableStateOf(info)
        private set

    /** Whether the process is still in the list. */
    var listed by mutableStateOf(true)
        private set

    /** `null` until the host has answered. */
    var state by mutableStateOf<ProgressState?>(null)
        private set

    val canBeContinued: Boolean get() = listed && state != ProgressState.ENDED && info.session.takeOverBlocked == null

    val entries = mutableStateListOf<ProgressEntry>()

    private var nextId = 0L

    fun onListed(list: List<ExternalInfo>) {
        val now = list.find { it.session.process == info.session.process }
        listed = now != null
        if (now != null) info = now
    }

    fun onProgress(update: ProgressUpdate) {
        if (update.process != info.session.process) return
        state = update.state
        if (update.cleared) entries.clear()
        entries.removeRange(0, update.dropped.toInt().coerceAtMost(entries.size))
        entries += update.added.map { ProgressEntry(nextId++, it) }
    }
}
