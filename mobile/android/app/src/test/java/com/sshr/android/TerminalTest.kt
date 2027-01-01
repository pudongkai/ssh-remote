package com.sshr.android

import com.sshr.android.session.OpenSession
import com.sshr.android.session.QuickKey
import com.sshr.android.session.TermSize
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TerminalTest {
    private fun terminal(size: TermSize) = OpenSession(1u, size, FakeClient(), DirectThread(), { sessionInfo(1u, cols = size.cols, rows = size.rows) }, {}).terminal

    /** Output of Claude Code recorded for the tests of the host. */
    private fun recorded(name: String): ByteArray = File("../../../crates/host/src/term/testdata/$name.bin").readBytes()

    @Test
    fun `a restored screen replaces everything`() {
        val terminal = terminal(TermSize(20, 5))
        terminal.restore("\u001b[?1049h\u001b[31mold".toByteArray(), 20, 5)
        terminal.restore("\u001bc\u001b[3Jnew".toByteArray(), 30, 6)
        assertEquals("new", terminal.emulator.screen.transcriptText)
        assertFalse(terminal.emulator.isAlternateBufferActive)
        assertEquals(30, terminal.emulator.mColumns)
    }

    @Test
    fun `a character cut in two is completed by the output after the snapshot`() {
        val terminal = terminal(TermSize(20, 5))
        val bytes = "中文".toByteArray()
        terminal.restore("\u001bc\u001b[3J".toByteArray() + bytes.copyOf(4), 20, 5)
        terminal.append(bytes.copyOfRange(4, bytes.size))
        assertEquals("中文", terminal.emulator.screen.transcriptText)
    }

    @Test
    fun `modes the host restores are not shown as text`() {
        val terminal = terminal(TermSize(40, 5))
        terminal.restore("\u001bc\u001b[3J\u001b[?2004h\u001b[?1004h\u001b[>4;2m\u001b[>1u\u001b[<u\u001b[?2026h\u001b[?2026l\u001b[=1;1ux".toByteArray(), 40, 5)
        assertEquals("x", terminal.emulator.screen.transcriptText)
        assertTrue(terminal.emulator.isBracketedPasteMode)
    }

    @Test
    fun `recorded output of Claude Code is understood`() {
        for ((name, expected) in listOf("startup" to "Claude Code", "permission" to "1. Yes", "reply" to "❯", "long_output" to "❯")) {
            val terminal = terminal(TermSize(80, 24))
            terminal.restore(recorded(name), 80, 24)
            val text = terminal.emulator.screen.transcriptText
            assertTrue("$name:\n$text", expected in text)
            assertFalse("$name:\n$text", Regex("""\[[<>=?]?\d*[;\d]*[a-zA-Z]""").containsMatchIn(text))
        }
    }

    @Test
    fun `quick keys send what a keyboard would`() {
        val codes = QuickKey.entries.associate { it.label to it.code(false) }
        val expected = mapOf(
            "Esc" to "\u001b", "Tab" to "\t", "Shift+Tab" to "\u001b[Z", "Ctrl+C" to "\u0003",
            "↑" to "\u001b[A", "↓" to "\u001b[B", "←" to "\u001b[D", "→" to "\u001b[C",
            "回车" to "\r", "1" to "1", "2" to "2", "3" to "3",
        )
        assertEquals(expected, codes)
        assertEquals("\u001bOB", QuickKey.DOWN.code(true))
    }
}
