package com.sshr.android.session

import android.view.KeyEvent
import com.termux.terminal.KeyHandler

/** Keys that phone keyboards lack or that answer Claude's questions. */
enum class QuickKey(val label: String, private val keyCode: Int = 0, private val modifiers: Int = 0, private val text: String? = null) {
    ESCAPE("Esc", KeyEvent.KEYCODE_ESCAPE),
    SHIFT_TAB("Shift+Tab", KeyEvent.KEYCODE_TAB, KeyHandler.KEYMOD_SHIFT),
    CTRL_C("Ctrl+C", text = "\u0003"),
    UP("↑", KeyEvent.KEYCODE_DPAD_UP),
    DOWN("↓", KeyEvent.KEYCODE_DPAD_DOWN),
    ENTER("回车", KeyEvent.KEYCODE_ENTER),
    ONE("1", text = "1"),
    TWO("2", text = "2"),
    THREE("3", text = "3"),
    TAB("Tab", KeyEvent.KEYCODE_TAB),
    LEFT("←", KeyEvent.KEYCODE_DPAD_LEFT),
    RIGHT("→", KeyEvent.KEYCODE_DPAD_RIGHT);

    /** What the key sends to the program. */
    fun code(cursorApplicationMode: Boolean): String = text ?: KeyHandler.getCode(keyCode, modifiers, cursorApplicationMode, false)
}
