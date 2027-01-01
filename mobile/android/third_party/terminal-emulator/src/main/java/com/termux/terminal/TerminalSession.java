// Modified for SSHRemote: rewritten to be fed by a remote session instead of a local process.
package com.termux.terminal;

import java.util.Arrays;

/**
 * A terminal session whose program runs on another computer: its output is handed to {@link #restore} and
 * {@link #append}, and what the terminal sends goes to a {@link Transport}. To be used on the main thread.
 * <p>
 * The remote side decides the size of the screen, which may differ from what fits into the view.
 */
public final class TerminalSession extends TerminalOutput {

    /** The way to the program. */
    public interface Transport {

        /** Keys typed by the user, or an answer of the terminal to the program. */
        void send(byte[] data);

        /** The view has room for a screen of this size. */
        void onViewSize(int columns, int rows);

    }

    private final Transport mTransport;
    private final TerminalSessionClient mClient;
    private final int mTranscriptRows;

    private TerminalEmulator mEmulator;

    /** Buffer to write translate code points into utf8. */
    private final byte[] mUtf8InputBuffer = new byte[5];

    private int mViewColumns, mViewRows;
    private int mCellWidthPixels = 1, mCellHeightPixels = 1;

    /** The program already got its answers to what is being replayed. */
    private boolean mRestoring;

    public TerminalSession(Transport transport, TerminalSessionClient client, int transcriptRows) {
        mTransport = transport;
        mClient = client;
        mTranscriptRows = transcriptRows;
    }

    /** Called by the view when its size or font changed. */
    public void updateSize(int columns, int rows, int cellWidthPixels, int cellHeightPixels) {
        mCellWidthPixels = Math.max(1, cellWidthPixels);
        mCellHeightPixels = Math.max(1, cellHeightPixels);
        if (mEmulator == null) mEmulator = newEmulator(columns, rows);
        if (columns == mViewColumns && rows == mViewRows) return;
        mViewColumns = columns;
        mViewRows = rows;
        mTransport.onViewSize(columns, rows);
    }

    /** Replaces everything with the state that {@code data} rebuilds on a screen of this size. */
    public void restore(byte[] data, int columns, int rows) {
        mEmulator = newEmulator(columns, rows);
        mRestoring = true;
        try {
            mEmulator.append(data, data.length);
        } finally {
            mRestoring = false;
        }
        mClient.onTextChanged(this);
    }

    /** Handles new output of the program. */
    public void append(byte[] data) {
        if (mEmulator == null) return;
        mEmulator.append(data, data.length);
        mClient.onTextChanged(this);
    }

    /** Follows a change of the remote screen's size. */
    public void resize(int columns, int rows) {
        if (mEmulator == null) return;
        mEmulator.resize(Math.max(2, columns), Math.max(2, rows), mCellWidthPixels, mCellHeightPixels);
        mClient.onTextChanged(this);
    }

    private TerminalEmulator newEmulator(int columns, int rows) {
        return new TerminalEmulator(this, Math.max(2, columns), Math.max(2, rows), mCellWidthPixels, mCellHeightPixels,
            mTranscriptRows, mClient);
    }

    public TerminalEmulator getEmulator() {
        return mEmulator;
    }

    @Override
    public void write(byte[] data, int offset, int count) {
        if (!mRestoring && count > 0) mTransport.send(Arrays.copyOfRange(data, offset, offset + count));
    }

    /** Write the Unicode code point to the terminal encoded in UTF-8. */
    public void writeCodePoint(boolean prependEscape, int codePoint) {
        if (codePoint > 1114111 || (codePoint >= 0xD800 && codePoint <= 0xDFFF)) {
            // 1114111 (= 2**16 + 1024**2 - 1) is the highest code point, [0xD800,0xDFFF] is the surrogate range.
            throw new IllegalArgumentException("Invalid code point: " + codePoint);
        }

        int bufferPosition = 0;
        if (prependEscape) mUtf8InputBuffer[bufferPosition++] = 27;

        if (codePoint <= /* 7 bits */0b1111111) {
            mUtf8InputBuffer[bufferPosition++] = (byte) codePoint;
        } else if (codePoint <= /* 11 bits */0b11111111111) {
            /* 110xxxxx leading byte with leading 5 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b11000000 | (codePoint >> 6));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | (codePoint & 0b111111));
        } else if (codePoint <= /* 16 bits */0b1111111111111111) {
            /* 1110xxxx leading byte with leading 4 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b11100000 | (codePoint >> 12));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | ((codePoint >> 6) & 0b111111));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | (codePoint & 0b111111));
        } else { /* We have checked codePoint <= 1114111 above, so we have max 21 bits = 0b111111111111111111111 */
            /* 11110xxx leading byte with leading 3 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b11110000 | (codePoint >> 18));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | ((codePoint >> 12) & 0b111111));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | ((codePoint >> 6) & 0b111111));
            /* 10xxxxxx continuation byte with following 6 bits */
            mUtf8InputBuffer[bufferPosition++] = (byte) (0b10000000 | (codePoint & 0b111111));
        }
        write(mUtf8InputBuffer, 0, bufferPosition);
    }

    @Override
    public void titleChanged(String oldTitle, String newTitle) {
        mClient.onTitleChanged(this);
    }

    @Override
    public void onCopyTextToClipboard(String text) {
        mClient.onCopyTextToClipboard(this, text);
    }

    @Override
    public void onPasteTextFromClipboard() {
        mClient.onPasteTextFromClipboard(this);
    }

    @Override
    public void onBell() {
        if (!mRestoring) mClient.onBell(this);
    }

    @Override
    public void onColorsChanged() {
        mClient.onColorsChanged(this);
    }

}
