package com.sshr.android.session

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.sshr.android.data.Drafts
import com.sshr.android.data.Host
import com.sshr.core.ClientInterface
import com.sshr.core.ConnectionState
import com.sshr.core.ErrorCode
import com.sshr.core.HistoryItem
import com.sshr.core.Listener
import com.sshr.core.SessionInfo
import com.sshr.core.SessionKind
import com.sshr.core.SessionState
import java.util.concurrent.CompletableFuture

/** Answer to `HostController.browse`: the subdirectories of `path`, or only the recent directories. */
data class Directories(val recent: List<String>, val path: String?, val entries: List<String>)

/** The question whether to trust a host seen for the first time. */
class HostKeyQuestion(val fingerprint: String, private val answer: CompletableFuture<Boolean>) {
    fun answer(trust: Boolean) {
        answer.complete(trust)
    }
}

/**
 * Connection to one host and what its screens show. Except for the methods of
 * `Listener`, everything runs on the main thread.
 *
 * Calls of the library wait until they are handled there. Without that,
 * output would pile up in memory while the phone is busy; so the host notices
 * and skips ahead.
 */
class HostController(
    val host: Host,
    private val drafts: Drafts,
    private val mainThread: MainThread,
    private val onTrusted: (fingerprint: String) -> Unit,
    /** A session to open once the list arrived, if it still exists. */
    private var openFirst: ULong? = null,
    makeClient: (Listener) -> ClientInterface,
) : Listener {
    private val client = makeClient(this)

    var connection by mutableStateOf<ConnectionState>(ConnectionState.Connecting)
        private set
    var home by mutableStateOf("")
        private set
    var sessions by mutableStateOf(emptyList<SessionInfo>())
        private set
    var history by mutableStateOf(emptyList<HistoryItem>())
        private set
    var hostKeyQuestion by mutableStateOf<HostKeyQuestion?>(null)
        private set

    /** The directories to choose from while a Claude session is being created. */
    var choosing by mutableStateOf(false)
        private set
    var directories by mutableStateOf<Directories?>(null)
        private set
    var choosingError by mutableStateOf<String?>(null)
        private set

    /** The session on screen. */
    var open by mutableStateOf<OpenSession?>(null)
        private set

    /** The input box of the session on screen. */
    var draft by mutableStateOf("")
        private set

    /** Last problem the host reported. */
    var error by mutableStateOf<String?>(null)
        private set

    /** Why text is back in the input box. */
    var notice by mutableStateOf<String?>(null)
        private set

    /** Text whose session is gone, so that there is no input box to return it to. */
    var homeless by mutableStateOf<String?>(null)
        private set

    /** A session was asked for and has not been opened yet. */
    var creating by mutableStateOf(false)
        private set

    private var closed = false
    private var size = DEFAULT_SIZE
    private val recovered = drafts.recoverWaiting().toMutableSet()
    private var cancelConfirm: (() -> Unit)? = null

    /** Sessions that were just left and may have text that is not confirmed. */
    private val leaving = mutableSetOf<ULong>()

    /** The session on screen, or the one to be opened once the list arrived. */
    val current: ULong? get() = open?.id ?: openFirst

    val connected: Boolean get() = connection is ConnectionState.Connected

    fun session(id: ULong): SessionInfo? = sessions.find { it.id == id }

    fun connect() {
        connection = ConnectionState.Connecting
        client.connect()
    }

    fun networkChanged() = client.networkChanged()

    /** The app is in the foreground again. */
    fun onForeground() {
        client.networkChanged()
        open?.reclaimSize()
    }

    /** Ends the connection; the sessions keep running on the host. */
    fun close() {
        val old = open?.id
        closeSession()
        closed = true
        val unconfirmed = client.disconnect()
        unconfirmed.forEach { drafts.putBack(it.id, it.text, sent = true) }
        // Everything else arrived.
        (unconfirmed.map { it.id } + listOfNotNull(old) + leaving).toSet().forEach { drafts.removeWaiting(it, drafts.waitingTexts(it)) }
        hostKeyQuestion?.answer(false)
        // Screens that are about to go away may still call it.
        mainThread.postDelayed(RELEASE_DELAY_MS) { (client as? AutoCloseable)?.close() }
    }

    // Requests of the user.

    fun openSession(id: ULong) = show(id, subscribed = null)

    fun closeSession() {
        val old = leaveSession() ?: return
        val returned = client.detach(old.id)
        returned.forEach { drafts.putBack(old.id, it, sent = false) }
        drafts.removeWaiting(old.id, returned)
    }

    private fun leaveSession(): OpenSession? {
        val old = open ?: return null
        cancelConfirm?.invoke()
        open = null
        old.close()
        notice = null
        // The library still hands back what was sent and is not confirmed.
        leaving += old.id
        mainThread.postDelayed(CONFIRM_DELAY_MS) {
            leaving -= old.id
            if (!closed && open?.id != old.id) drafts.removeWaiting(old.id, drafts.waitingTexts(old.id))
        }
        return old
    }

    fun create(kind: SessionKind, directory: String, resume: String? = null) {
        error = null
        choosingError = null
        start { client.create(kind, directory, resume, size.cols.toUShort(), size.rows.toUShort()) }
    }

    fun restart(id: ULong) = start { client.restart(id) }

    /** Pressing the button twice must not start two sessions. */
    private fun start(send: () -> Boolean) {
        if (creating) return
        request(send)
        creating = error == null
    }

    fun endSession(id: ULong) = request { client.closeSession(id) }

    fun refreshHistory() = request { client.listHistory() }

    fun chooseDirectory() {
        choosing = true
        choosingError = null
        directories = null
        client.listDirs(null)
    }

    /** `null` goes back to the recent directories. */
    fun browse(path: String?) {
        choosingError = if (client.listDirs(path)) null else NOT_CONNECTED
    }

    fun cancelChoosing() {
        choosing = false
    }

    private fun request(send: () -> Boolean) {
        error = if (send()) null else NOT_CONNECTED
    }

    fun write(text: String) {
        draft = text
        open?.let { drafts.set(it.id, text) }
    }

    /** Sends the text in the input box; without a connection, as soon as there is one. */
    fun submit() {
        val session = open ?: return
        val text = draft.trimEnd()
        if (text.isEmpty()) return
        // Claude always takes pasted text as one piece; before its picture arrived the terminal does not know yet.
        val claude = session(session.id)?.kind == SessionKind.CLAUDE
        val bracketed = session.terminal.emulator?.isBracketedPasteMode == true || (claude && !session.live)
        drafts.addWaiting(session.id, text)
        if (client.submit(session.id, text, bracketed)) {
            write("")
            notice = if (session.live) null else "已保存，恢复连接后自动发送。"
            session.view?.scrollToBottom()
            if (session.live) confirmSoon(session)
        } else {
            drafts.removeWaiting(session.id, listOf(text))
            notice = "会话已结束，恢复后再发送。"
        }
    }

    /**
     * The library hands text back that did not arrive. If it has not done so
     * after a while without losing the connection, the text arrived.
     */
    private fun confirmSoon(session: OpenSession) {
        cancelConfirm?.invoke()
        val sent = drafts.waitingTexts(session.id)
        cancelConfirm = mainThread.postDelayed(CONFIRM_DELAY_MS) { drafts.removeWaiting(session.id, sent) }
    }

    fun press(key: QuickKey) {
        val session = open ?: return
        session.view?.scrollToBottom()
        session.terminal.write(key.code(session.terminal.emulator?.isCursorKeysApplicationMode == true))
    }

    fun dismissError() {
        error = null
    }

    fun dismissNotice() {
        notice = null
    }

    fun dismissHomeless() {
        homeless = null
    }

    private fun show(id: ULong, subscribed: TermSize?) {
        if (open?.id != id) closeSession() else open?.close()
        error = null
        draft = drafts.get(id)
        if (recovered.remove(id) && draft.isNotEmpty()) notice = "上次的内容可能没有送到，已放回输入框。请对照画面确认，再决定要不要重发。"
        open = OpenSession(id, subscribed, client, mainThread, info = { session(id) }, onSize = { size = it })
    }

    // Reports of the library.

    private fun report(action: () -> Unit) = mainThread.run { if (!closed) action() }

    override fun onState(state: ConnectionState) = report {
        connection = state
        creating = false
        cancelConfirm?.invoke()
        open?.onDisconnected()
        if (state is ConnectionState.Connected) {
            home = state.homeDir
            error = null
            client.listHistory()
            // An answer lost with the old connection is asked for again.
            if (choosing && directories == null) client.listDirs(null)
        }
    }

    override fun onSessions(sessions: List<SessionInfo>) = report {
        val before = this.sessions.associateBy { it.id }
        this.sessions = sessions
        val ended = sessions.any { !it.running && before[it.id]?.running == true }
        if (ended) client.listHistory()
        open?.let { followOpen(it, before[it.id]) }
        drafts.keepOnly(sessions.map { it.id }.toSet()).forEach(::keepHomeless)
        openFirst?.takeIf { session(it) != null && open == null }?.let(::openSession)
        openFirst = null
    }

    private fun followOpen(open: OpenSession, before: SessionInfo?) {
        val now = session(open.id)
        if (now == null) {
            // Nothing to detach from; waiting text comes back through `onUnsent`.
            leaveSession()
            error = error ?: "会话已关闭"
            return
        }
        // Before `onListed`: a new connection attaches only with this list, so nothing was refused yet.
        if (before?.running == false && now.running) open.onRestarted()
        open.onListed()
        if (now.state == SessionState.Lost) open.onLost()
        // The answer to our own restart follows the session, too.
        if (!creating) open.follow()
        if (before != null && now.size != before.size) open.onRemoteSize(now.size)
    }

    override fun onHistory(items: List<HistoryItem>) = report { history = items.distinctBy { it.claudeSessionId } }

    override fun onDirs(recent: List<String>, path: String?, entries: List<String>) = report {
        directories = Directories(recent, path, entries)
        choosingError = null
    }

    override fun onOpened(session: SessionInfo) = report {
        choosing = false
        creating = false
        show(session.id, session.size)
    }

    override fun onSnapshot(id: ULong, data: ByteArray) = report {
        val session = open?.takeIf { it.id == id } ?: return@report
        session.onSnapshot(data)
        // The library sends the waiting text right after this.
        confirmSoon(session)
        if (notice != null && draft.isEmpty()) notice = null
    }

    override fun onOutput(id: ULong, data: ByteArray) = report { open?.takeIf { it.id == id }?.onOutput(data) }

    override fun onUnsent(id: ULong, text: String, maybeSent: Boolean) = mainThread.run {
        drafts.removeWaiting(id, listOf(text))
        if (session(id) == null && !closed) {
            keepHomeless(text)
            return@run
        }
        drafts.putBack(id, text, sent = maybeSent)
        if (open?.id == id) {
            draft = drafts.get(id)
            notice = if (maybeSent) "连接断开时，这段内容可能没有送到，已放回输入框。请等画面恢复后确认，再决定要不要重发。"
            else "会话已结束，没有发出的内容放回了输入框。"
        }
    }

    private fun keepHomeless(text: String) {
        homeless = listOfNotNull(homeless, text).joinToString("\n")
    }

    override fun onError(code: ErrorCode, message: String) = report {
        creating = false
        if (choosing && code != ErrorCode.CLAUDE_NOT_FOUND) choosingError = message else error = message
        // Another device may have restarted the session before us.
        open?.follow()
    }

    override fun onHostKey(fingerprint: String): Boolean {
        val answer = CompletableFuture<Boolean>()
        mainThread.post {
            if (closed) answer.complete(false) else hostKeyQuestion = HostKeyQuestion(fingerprint, answer)
        }
        val trusted = answer.join()
        mainThread.post {
            hostKeyQuestion = null
            if (trusted) onTrusted(fingerprint)
        }
        return trusted
    }

    companion object {
        /** Until a terminal was on screen: what a phone held upright has room for. */
        val DEFAULT_SIZE = TermSize(48, 30)
        /** Longer than the library takes to notice a dead connection (`IDLE_TIMEOUT` in crates/proto). */
        private const val CONFIRM_DELAY_MS = 20_000L
        private const val RELEASE_DELAY_MS = 2000L
        private const val NOT_CONNECTED = "还没有连接到被控端，请稍后再试。"
    }
}
