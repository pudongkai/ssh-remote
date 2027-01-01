package com.sshr.android.session

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.sshr.core.ClientInterface
import com.sshr.core.SessionInfo
import com.sshr.core.SessionState
import com.termux.terminal.TerminalSession
import com.termux.terminal.TerminalSessionClient

/** What a terminal asks of the app around it. */
interface TerminalHost {
    fun onScreenChanged()
    fun scrollToBottom()
    fun copy(text: String)
    fun paste()
    fun bell()
}

data class TermSize(val cols: Int, val rows: Int)

val SessionInfo.size: TermSize get() = TermSize(cols.toInt(), rows.toInt())
val SessionInfo.running: Boolean get() = state == SessionState.Running

/**
 * The session on screen: its terminal, and following it on the host. Follows
 * from the moment the size of the view is known. `subscribed` is the size of
 * a session that the host already follows for us because it just started it.
 */
class OpenSession(
    val id: ULong,
    subscribed: TermSize?,
    private val client: ClientInterface,
    private val mainThread: MainThread,
    private val info: () -> SessionInfo?,
    private val onSize: (TermSize) -> Unit,
) : TerminalSession.Transport {
    /** The picture arrived over the current connection. */
    var live by mutableStateOf(false)
        private set

    /** The view showing the terminal. */
    var view: TerminalHost? = null

    val terminal = TerminalSession(this, Callbacks(), SCROLLBACK_LINES)

    /** What fits into the view. */
    private var viewSize: TermSize? = null

    /** The size last asked for; `null` until the session is followed. */
    private var requested: TermSize? = subscribed

    /** The size the host was told when it began to follow for us; the first picture has it. */
    private var attached: TermSize? = subscribed

    private var cancelResize: (() -> Unit)? = null
    private var closed = false

    /** Output is being handled, so what the terminal sends or copies is not the user's doing. */
    private var handlingOutput = false

    /**
     * Input makes the host give the session our size. Answers to the program
     * must not do that while another device is using it; that one answers.
     */
    override fun send(data: ByteArray) {
        if (closed || (handlingOutput && info()?.size != viewSize)) return
        client.input(id, data)
    }

    /**
     * The keyboard sliding in changes the size many times in a row; only the
     * last one is worth redrawing the remote program for.
     */
    override fun onViewSize(columns: Int, rows: Int) {
        if (closed) return
        val first = viewSize == null
        viewSize = TermSize(columns, rows)
        cancelResize?.invoke()
        if (first) applySize() else cancelResize = mainThread.postDelayed(RESIZE_DELAY_MS, ::applySize)
    }

    /** The host does not follow the session for us any more; `follow` asks for it once it was started again. */
    fun onLost() {
        requested = null
        attached = null
        live = false
    }

    /**
     * A finished session was started again. If we attached over this connection
     * and got no picture, the host had none and refused.
     */
    fun onRestarted() {
        if (attached != null && !live) onLost()
    }

    /** Follows the session unless that was already asked for. */
    fun follow() {
        if (requested == null) applySize()
    }

    /** Follows the session, or gives it the size of this device. */
    fun applySize() {
        val size = viewSize ?: return
        onSize(size)
        val session = info()
        if (requested == null) {
            if (session?.state == SessionState.Lost) return
            client.attach(id, size.cols.toUShort(), size.rows.toUShort())
            attached = size
        } else if (size != requested && session?.running == true) {
            client.resize(id, size.cols.toUShort(), size.rows.toUShort())
        } else {
            return
        }
        requested = size
    }

    /** The user looks at this device again after another one may have changed the size. */
    fun reclaimSize() {
        val size = viewSize ?: return
        val session = info() ?: return
        if (live && session.running && session.size != size) {
            requested = size
            client.resize(id, size.cols.toUShort(), size.rows.toUShort())
        }
    }

    fun onDisconnected() {
        live = false
        attached = null
    }

    /** The list of sessions arrived; on a new connection the library now follows with the latest size. */
    fun onListed() {
        attached = attached ?: requested
    }

    /**
     * The first picture of a running session has the size we attached with. Later
     * ones replace output that was skipped and have the size of the session,
     * which another device may have changed, like those of finished sessions.
     */
    fun onSnapshot(data: ByteArray) {
        val session = info()
        val size = session?.size.takeIf { live || session?.running == false } ?: attached ?: session?.size ?: return
        terminal.restore(data, size.cols, size.rows)
        live = true
    }

    fun onOutput(data: ByteArray) {
        handlingOutput = true
        try {
            terminal.append(data)
        } finally {
            handlingOutput = false
        }
    }

    /** Another device, or the host answering us, changed the size. */
    fun onRemoteSize(size: TermSize) {
        if (live) terminal.resize(size.cols, size.rows)
    }

    fun close() {
        closed = true
        cancelResize?.invoke()
        view = null
    }

    private inner class Callbacks : TerminalSessionClient {
        override fun onTextChanged(changedSession: TerminalSession) {
            view?.onScreenChanged()
        }

        /** Programs may not replace the clipboard of the phone; only the user's selection is copied. */
        override fun onCopyTextToClipboard(session: TerminalSession, text: String) {
            if (!handlingOutput) view?.copy(text)
        }

        override fun onPasteTextFromClipboard(session: TerminalSession) {
            view?.paste()
        }

        override fun onBell(session: TerminalSession) {
            view?.bell()
        }

        override fun onTitleChanged(changedSession: TerminalSession) = Unit
        override fun onColorsChanged(session: TerminalSession) = Unit
        override fun onTerminalCursorStateChange(state: Boolean) = Unit
        override fun getTerminalCursorStyle(): Int? = null

        // The messages can quote what is on the screen, which does not belong into the log.
        override fun logError(tag: String?, message: String?) = Unit
        override fun logWarn(tag: String?, message: String?) = Unit
        override fun logInfo(tag: String?, message: String?) = Unit
        override fun logDebug(tag: String?, message: String?) = Unit
        override fun logVerbose(tag: String?, message: String?) = Unit
        override fun logStackTraceWithMessage(tag: String?, message: String?, e: Exception?) = Unit
        override fun logStackTrace(tag: String?, e: Exception?) = Unit
    }

    companion object {
        /** As much as the host keeps (`SCROLLBACK_LINES` in crates/proto/src/term.rs). */
        const val SCROLLBACK_LINES = 5000
        const val RESIZE_DELAY_MS = 150L
    }
}
