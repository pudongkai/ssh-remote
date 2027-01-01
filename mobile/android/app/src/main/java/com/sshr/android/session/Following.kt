package com.sshr.android.session

/** `firstEntry` is the id of the entry at the top, whose ids grow downwards; `null` below the last one. */
data class ListPosition(val moving: Boolean, val atEnd: Boolean, val firstEntry: Long?, val offset: Int)

/** Whether a growing list stays at its end: until the user scrolls up, and again once they are back at the end. */
class Following {
    private var active = true
    private var last: ListPosition? = null

    /** Returns whether the list has to be scrolled to its end now. */
    fun onPosition(now: ListPosition): Boolean {
        val before = last
        last = now
        if (now.moving || before?.moving == true) {
            if (now.atEnd) active = true
            // What is added at the end moves nothing, so it does not count.
            else if (before != null && isAbove(now, before)) active = false
        }
        return active && !now.moving && !now.atEnd
    }

    private fun isAbove(now: ListPosition, before: ListPosition): Boolean {
        val (nowEntry, beforeEntry) = (now.firstEntry ?: Long.MAX_VALUE) to (before.firstEntry ?: Long.MAX_VALUE)
        return nowEntry < beforeEntry || (nowEntry == beforeEntry && now.offset < before.offset)
    }
}
