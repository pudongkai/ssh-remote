// Added for SSHRemote.
package com.termux.view;

/**
 * Which row of the terminal is at the top of the view. Row 0 is the first one of the screen, negative rows are
 * history. The screen may have more rows than fit into the view. At the bottom the view follows the cursor;
 * scrolled up or while text is selected, it stays on the same lines.
 */
final class VerticalScroll {

    private boolean mFollowing = true;
    /** The selection holds the view in place although it is at the bottom. */
    private boolean mHeld;
    private int mTop;

    private int mVisible = 1, mRows = 1, mHistory, mCursorRow;

    /** Must be called with the current state before the position is used. */
    VerticalScroll update(int visible, int rows, int history, int cursorRow) {
        mVisible = visible;
        mRows = rows;
        mHistory = history;
        mCursorRow = cursorRow;
        return this;
    }

    int top() {
        if (mFollowing && !mHeld) return bottom();
        return Math.max(-mHistory, Math.min(Math.max(0, mRows - mVisible), mTop));
    }

    /** The top row that keeps the cursor in view. */
    int bottom() {
        return Math.max(0, Math.min(mRows, mCursorRow + 1) - mVisible);
    }

    void scrollBy(int rows) {
        int top = Math.max(-mHistory, top() + rows);
        mHeld = false;
        mFollowing = top >= bottom();
        mTop = top;
    }

    void toBottom() {
        mFollowing = true;
        mHeld = false;
    }

    /** Moves the view while text is selected. */
    void hold(int top) {
        mHeld = true;
        mTop = top;
        mTop = top();
    }

    /** `count` lines went into the history. Returns false if the selected lines are no longer there. */
    boolean onLinesAdded(int count, boolean selecting) {
        if (selecting) {
            int top = top() - count;
            if (top >= -mHistory) {
                hold(top);
                return true;
            }
        }
        mHeld = false;
        if (!mFollowing) mTop = top() - count;
        return !selecting;
    }
}
