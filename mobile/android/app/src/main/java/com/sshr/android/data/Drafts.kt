package com.sshr.android.data

/**
 * What is written in the input box of each session of a host, and what was
 * sent while the session could not be reached. Kept on disk, because Android
 * may end the app at any time while it is in the background.
 */
class Drafts(private val store: KeyValue, private val hostId: String) {
    /** Text at the start of a draft that was put back and not touched since. */
    private val returned = mutableMapOf<ULong, Returned>()

    fun get(session: ULong): String = store.get(draft(session)).orEmpty()

    fun set(session: ULong, text: String) {
        returned.remove(session)
        store.set(draft(session), text.ifEmpty { null })
    }

    /**
     * Puts `text` in front of what is being written, behind text of the same
     * kind that was put back before. What was already sent (`sent`) is older
     * than what still waited.
     */
    fun putBack(session: ULong, text: String, sent: Boolean) {
        val before = returned[session] ?: Returned("", "")
        val written = get(session).removePrefix(before.text).removePrefix("\n")
        val now = if (sent) before.copy(sent = join(before.sent, text)) else before.copy(waiting = join(before.waiting, text))
        set(session, join(now.text, written))
        returned[session] = now
    }

    /** Remembers text that was not confirmed yet, in case the app is ended before it is. */
    fun addWaiting(session: ULong, text: String) = setWaiting(session, waitingTexts(session) + text)

    fun waitingTexts(session: ULong): List<String> = store.get(waiting(session))?.split(SEPARATOR).orEmpty()

    /** These texts arrived or were handed back. */
    fun removeWaiting(session: ULong, texts: List<String>) = setWaiting(session, texts.fold(waitingTexts(session)) { rest, text -> rest - text })

    private fun setWaiting(session: ULong, texts: List<String>) = store.set(waiting(session), texts.joinToString(SEPARATOR).ifEmpty { null })

    /** Returns text to the input boxes that still waited when the app was ended. Tells for which sessions. */
    fun recoverWaiting(): Set<ULong> {
        val prefix = waiting(null)
        val sessions = store.keys().filter { it.startsWith(prefix) }.mapNotNull { it.removePrefix(prefix).toULongOrNull() }
        for (session in sessions) {
            waitingTexts(session).forEach { putBack(session, it, sent = true) }
            setWaiting(session, emptyList())
        }
        return sessions.toSet()
    }

    /** Removes the drafts of sessions that no longer exist, and returns them. */
    fun keepOnly(sessions: Set<ULong>): List<String> {
        val prefix = draft(null)
        val gone = store.keys().filter { it.startsWith(prefix) }.mapNotNull { it.removePrefix(prefix).toULongOrNull() } - sessions
        return gone.map { session -> get(session).also { set(session, "") } }
    }

    fun removeAll() = store.keys().filter { it.startsWith("$hostId/") }.forEach { store.set(it, null) }

    private fun draft(session: ULong?) = "$hostId/draft/${session ?: ""}"

    private fun waiting(session: ULong?) = "$hostId/waiting/${session ?: ""}"

    private data class Returned(val sent: String, val waiting: String) {
        val text: String get() = join(sent, waiting)
    }

    private companion object {
        /** Cannot be typed, unlike a line break. */
        const val SEPARATOR = "\u0000"

        fun join(first: String, second: String) = listOf(first, second).filter { it.isNotEmpty() }.joinToString("\n")
    }
}
