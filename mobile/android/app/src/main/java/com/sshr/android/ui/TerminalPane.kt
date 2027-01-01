package com.sshr.android.ui

import android.content.ClipboardManager
import android.content.Context
import android.util.TypedValue
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.inputmethod.InputMethodManager
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.viewinterop.AndroidView
import com.sshr.android.session.OpenSession
import com.sshr.android.session.TerminalHost
import com.termux.terminal.TerminalSession
import com.termux.view.TerminalView
import com.termux.view.TerminalViewClient

/** The terminal of a session. `onZoom` changes the font size by a step. */
@Composable
fun TerminalPane(session: OpenSession, fontSize: Int, onZoom: (Int) -> Unit, modifier: Modifier = Modifier) {
    key(session) {
        AndroidView(
            factory = { context ->
                TerminalView(context, null).apply {
                    isFocusable = true
                    isFocusableInTouchMode = true
                    val binding = TerminalBinding(this, onZoom)
                    setTerminalViewClient(binding)
                    setTextSize(pixels(fontSize))
                    attachSession(session.terminal)
                    session.view = binding
                }
            },
            modifier = modifier.clipToBounds(),
            update = { view ->
                val size = view.pixels(fontSize)
                if (view.tag != size) {
                    view.tag = size
                    view.setTextSize(size)
                }
            },
        )
    }
}

private fun TerminalView.pixels(sp: Int): Int =
    TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, sp.toFloat(), resources.displayMetrics).toInt()

/** Connects the view with its session and the system. */
private class TerminalBinding(private val view: TerminalView, private val onZoom: (Int) -> Unit) : TerminalHost, TerminalViewClient {
    override fun onScreenChanged() = view.onScreenUpdated()

    override fun scrollToBottom() = view.scrollToBottom()

    override fun copy(text: String) = view.context.copyText(text)

    override fun paste() {
        val clip = view.context.getSystemService(ClipboardManager::class.java).primaryClip ?: return
        if (clip.itemCount == 0) return
        val text = clip.getItemAt(0).coerceToText(view.context)
        if (text.isNotEmpty()) view.mEmulator?.paste(text.toString())
    }

    override fun bell() {
        view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
    }

    /** Collects the movement of the fingers until it is worth a step. */
    override fun onScale(scale: Float): Float {
        if (scale in 0.9f..1.1f) return scale
        onZoom(if (scale > 1f) 1 else -1)
        return 1f
    }

    override fun onSingleTapUp(e: MotionEvent) {
        val keyboard = view.context.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
        keyboard.showSoftInput(view, 0)
    }

    override fun shouldBackButtonBeMappedToEscape() = false
    override fun shouldEnforceCharBasedInput() = false
    override fun shouldUseCtrlSpaceWorkaround() = false
    override fun isTerminalViewSelected() = true
    override fun copyModeChanged(copyMode: Boolean) = Unit
    override fun onKeyDown(keyCode: Int, e: KeyEvent, session: TerminalSession) = false
    override fun onKeyUp(keyCode: Int, e: KeyEvent) = false
    override fun onLongPress(event: MotionEvent) = false
    override fun readControlKey() = false
    override fun readAltKey() = false
    override fun readShiftKey() = false
    override fun readFnKey() = false
    override fun onCodePoint(codePoint: Int, ctrlDown: Boolean, session: TerminalSession) = false
    override fun onEmulatorSet() = Unit

    // Would log what is typed.
    override fun logError(tag: String?, message: String?) = Unit
    override fun logWarn(tag: String?, message: String?) = Unit
    override fun logInfo(tag: String?, message: String?) = Unit
    override fun logDebug(tag: String?, message: String?) = Unit
    override fun logVerbose(tag: String?, message: String?) = Unit
    override fun logStackTraceWithMessage(tag: String?, message: String?, e: Exception?) = Unit
    override fun logStackTrace(tag: String?, e: Exception?) = Unit
}
