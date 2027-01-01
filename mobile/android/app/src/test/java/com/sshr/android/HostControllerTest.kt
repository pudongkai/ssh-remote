package com.sshr.android

import com.sshr.android.data.AuthKind
import com.sshr.android.data.Drafts
import com.sshr.android.data.Host
import com.sshr.android.session.HostController
import com.sshr.android.session.QuickKey
import com.sshr.core.ConnectionState
import com.sshr.core.ErrorCode
import com.sshr.core.Failure
import com.sshr.core.HistoryItem
import com.sshr.core.SessionKind
import com.sshr.core.SessionState
import com.sshr.core.UnsentText
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HostControllerTest {
    private val client = FakeClient()
    private val mainThread = DirectThread()
    private val drafts = Drafts(MemoryKeyValue(), "h")
    private val trusted = mutableListOf<String>()

    private fun controller(openFirst: ULong? = null): HostController {
        val host = Host("h", "", "mac", 22, "me", AuthKind.KEY, null, null)
        return HostController(host, drafts, mainThread, { trusted += it }, openFirst) { client }
    }

    /** Connected, with one running session of 40x20 on screen, whose view fits as much. */
    private fun withOpenSession(kind: SessionKind = SessionKind.SHELL): HostController = controller().apply {
        online()
        onSessions(listOf(sessionInfo(1u, kind = kind)))
        openSession(1u)
        open!!.onViewSize(40, 20)
        onSnapshot(1u, "\u001bc\u001b[3Jready".toByteArray())
        client.calls.clear()
    }

    private fun HostController.online() = onState(ConnectionState.Connected("0.4.1", "/Users/me", "me"))

    private fun HostController.offline() = onState(ConnectionState.Reconnecting("连接已断开"))

    private fun HostController.screenText() = open!!.terminal.emulator.screen.transcriptText

    @Test
    fun `follows a session once the size of the view is known`() {
        val controller = controller()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u)))
        controller.openSession(1u)
        assertEquals(listOf("history"), client.takeCalls())
        controller.open!!.terminal.updateSize(50, 25, 10, 20)
        assertEquals(listOf("attach 1 50x25"), client.takeCalls())
        assertFalse(controller.open!!.live)
        controller.onSnapshot(1u, "\u001bc\u001b[3Jhello".toByteArray())
        controller.onOutput(1u, " world".toByteArray())
        controller.onOutput(2u, "another session".toByteArray())
        assertTrue(controller.open!!.live)
        assertEquals("hello world", controller.screenText())
        assertEquals(50, controller.open!!.terminal.emulator.mColumns)
        controller.closeSession()
        assertEquals(listOf("detach 1"), client.takeCalls())
    }

    @Test
    fun `only the last of many sizes is sent`() {
        val controller = withOpenSession()
        for (rows in 19 downTo 10) controller.open!!.onViewSize(40, rows)
        assertEquals(emptyList<String>(), client.takeCalls())
        mainThread.elapse()
        assertEquals(listOf("resize 1 40x10"), client.takeCalls())
        controller.open!!.onViewSize(40, 20)
        controller.open!!.onViewSize(40, 10)
        mainThread.elapse()
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `the terminal has the size the host reports, and takes ours back in the foreground`() {
        val controller = withOpenSession()
        controller.onSessions(listOf(sessionInfo(1u, cols = 120, rows = 50)))
        assertEquals(120, controller.open!!.terminal.emulator.mColumns)
        controller.onForeground()
        assertEquals(listOf("network", "resize 1 40x20"), client.takeCalls())
    }

    @Test
    fun `a new session is shown without attaching again`() {
        val controller = controller()
        controller.online()
        controller.chooseDirectory()
        controller.create(SessionKind.CLAUDE, "/work")
        controller.onSessions(listOf(sessionInfo(3u, cols = 48, rows = 30)))
        controller.onOpened(sessionInfo(3u, cols = 48, rows = 30))
        assertFalse(controller.choosing)
        assertEquals(listOf("history", "dirs null", "create CLAUDE /work null 48x30"), client.takeCalls())
        // The snapshot may arrive before the view is laid out.
        controller.onSnapshot(3u, "\u001bc\u001b[3J$ ".toByteArray())
        controller.open!!.terminal.updateSize(60, 40, 10, 20)
        assertEquals(listOf("resize 3 60x40"), client.takeCalls())
    }

    @Test
    fun `finished sessions keep their size and lost ones have no picture`() {
        val controller = controller()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Exited(0), 100, 40), sessionInfo(2u, SessionState.Lost)))
        client.calls.clear()
        controller.openSession(1u)
        controller.open!!.terminal.updateSize(40, 20, 10, 20)
        controller.onSnapshot(1u, "\u001bcbye".toByteArray())
        assertEquals(100, controller.open!!.terminal.emulator.mColumns)
        controller.open!!.onViewSize(40, 12)
        mainThread.elapse()
        controller.openSession(2u)
        controller.open!!.terminal.updateSize(40, 20, 10, 20)
        assertEquals(listOf("attach 1 40x20", "detach 1"), client.takeCalls())
        controller.restart(2u)
        controller.onSessions(listOf(sessionInfo(2u)))
        controller.onOpened(sessionInfo(2u))
        controller.open!!.terminal.updateSize(40, 20, 10, 20)
        assertEquals(listOf("restart 2"), client.takeCalls())
    }

    @Test
    fun `keys and answers of the terminal reach the session, replayed ones do not`() {
        val controller = withOpenSession()
        controller.press(QuickKey.UP)
        controller.onOutput(1u, "\u001b[?1h\u001b[6n".toByteArray())
        controller.press(QuickKey.UP)
        assertEquals(listOf("input 1 ^[A", "input 1 ^[1;6R", "input 1 ^OA"), client.takeCalls())
        controller.onSnapshot(1u, "\u001bc\u001b[3J\u001b[6n\u001b[c".toByteArray())
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `sending empties the input box`() {
        val controller = withOpenSession()
        controller.write("ls\n")
        controller.submit()
        controller.onOutput(1u, "\u001b[?2004h".toByteArray())
        controller.write("你好")
        controller.submit()
        controller.submit()
        assertEquals(listOf("submit 1 ls false", "submit 1 你好 true"), client.takeCalls())
        assertEquals("", controller.draft)
        assertEquals("", drafts.get(1u))
    }

    @Test
    fun `text sent without a connection survives the end of the app`() {
        val controller = withOpenSession(SessionKind.CLAUDE)
        controller.offline()
        assertFalse(controller.open!!.live)
        controller.write("继续")
        controller.submit()
        controller.write("下一句")
        assertEquals(listOf("submit 1 继续 true"), client.takeCalls())

        val next = controller(openFirst = 1u)
        next.online()
        next.onSessions(listOf(sessionInfo(1u)))
        assertEquals("继续\n下一句", next.draft)
        assertNotNull(next.notice)
    }

    /** Android may end the app again before the list arrived. */
    @Test
    fun `a session that is still to be opened counts as the current one`() {
        val controller = controller(openFirst = 1u)
        assertEquals(1uL, controller.current)
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u), sessionInfo(2u)))
        assertEquals(1uL, controller.current)
        controller.closeSession()
        assertNull(controller.current)
        val gone = controller(openFirst = 3u)
        gone.onSessions(listOf(sessionInfo(1u)))
        assertNull(gone.current)
    }

    @Test
    fun `text sent after the reconnect is not returned later`() {
        val controller = withOpenSession()
        controller.offline()
        controller.write("make")
        controller.submit()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u)))
        controller.onSnapshot(1u, "\u001bc$ ".toByteArray())
        mainThread.elapse()
        assertNull(controller.notice)
        assertEquals("", controller().run { drafts.get(1u) })
    }

    @Test
    fun `unsent text goes back in front of what is being written`() {
        val controller = withOpenSession()
        controller.write("b")
        controller.onUnsent(1u, "a", true)
        assertEquals("a\nb", controller.draft)
        assertNotNull(controller.notice)

        client.detached = listOf("waiting")
        controller.closeSession()
        assertEquals("a\nwaiting\nb", drafts.get(1u))

        client.unconfirmed = listOf(UnsentText(1u, "sent?"))
        controller.close()
        assertEquals("a\nsent?\nwaiting\nb", drafts.get(1u))
    }

    @Test
    fun `text of a session that is gone is shown instead`() {
        val controller = withOpenSession()
        controller.onSessions(emptyList())
        controller.onUnsent(1u, "a", false)
        assertNull(controller.open)
        assertEquals("a", controller.homeless)
    }

    @Test
    fun `a finished session refuses text and keeps it in the input box`() {
        val controller = withOpenSession()
        client.submitAccepted = false
        controller.write("x")
        controller.submit()
        assertEquals("x", controller.draft)
        assertNotNull(controller.notice)
    }

    @Test
    fun `answers do not take the size from another device`() {
        val controller = withOpenSession()
        controller.onSessions(listOf(sessionInfo(1u, cols = 120, rows = 50)))
        controller.onOutput(1u, "\u001b[6n".toByteArray())
        assertEquals(emptyList<String>(), client.takeCalls())
        // A picture that replaces skipped output has the size of the session.
        controller.onSnapshot(1u, "\u001bcx".toByteArray())
        assertEquals(120, controller.open!!.terminal.emulator.mColumns)
        controller.press(QuickKey.ONE)
        assertEquals(listOf("input 1 1"), client.takeCalls())
    }

    @Test
    fun `texts come back in the order they were written`() {
        val controller = withOpenSession()
        controller.write("c")
        controller.onUnsent(1u, "a", true)
        controller.onUnsent(1u, "b", true)
        assertEquals("a\nb\nc", controller.draft)
        controller.write("c")
        client.detached = listOf("a", "b")
        controller.closeSession()
        assertEquals("a\nb\nc", drafts.get(1u))
    }

    @Test
    fun `text handed back while leaving is kept`() {
        val controller = withOpenSession()
        controller.close()
        controller.onUnsent(1u, "a", true)
        assertEquals("a", drafts.get(1u))
    }

    @Test
    fun `the draft and the error survive a session closed elsewhere`() {
        val controller = withOpenSession()
        controller.write("long text")
        controller.onError(ErrorCode.CLAUDE_NOT_FOUND, "找不到 claude")
        controller.onSessions(emptyList())
        assertEquals("long text", controller.homeless)
        assertEquals("找不到 claude", controller.error)
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `only one session is started at a time`() {
        val controller = controller()
        controller.online()
        client.calls.clear()
        controller.create(SessionKind.SHELL, "/a")
        controller.create(SessionKind.SHELL, "/a")
        assertEquals(1, client.takeCalls().size)
        controller.onError(ErrorCode.IO, "x")
        controller.create(SessionKind.SHELL, "/a")
        assertEquals(1, client.takeCalls().size)
    }

    @Test
    fun `a lost session is followed again when another device restarts it`() {
        val controller = withOpenSession()
        controller.offline()
        controller.online()
        client.calls.clear()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Lost)))
        controller.onSessions(listOf(sessionInfo(1u)))
        assertEquals(listOf("history", "attach 1 40x20"), client.takeCalls())
    }

    /** The host refuses the second restart, and only its first asker is told about the new program. */
    @Test
    fun `a session that another device restarted first is followed`() {
        val controller = withOpenSession()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Lost)))
        controller.restart(1u)
        controller.onSessions(listOf(sessionInfo(1u)))
        client.calls.clear()
        controller.onError(ErrorCode.INVALID_REQUEST, "会话正在运行，不需要恢复")
        assertEquals(listOf("attach 1 40x20"), client.takeCalls())
    }

    /** After a restart of the service the host has no picture of a session that had ended before. */
    @Test
    fun `an ended session without a picture is followed when another device restarts it`() {
        val controller = withOpenSession()
        controller.offline()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Exited(0))))
        controller.onError(ErrorCode.INVALID_REQUEST, "这个会话的画面没有保留，请先恢复会话")
        client.calls.clear()
        controller.onSessions(listOf(sessionInfo(1u)))
        assertEquals(listOf("attach 1 40x20"), client.takeCalls())
    }

    /** The host still follows the session for us and sends the new picture by itself. */
    @Test
    fun `an ended session with a picture is not attached again when it is restarted`() {
        val controller = withOpenSession()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Exited(0))))
        client.calls.clear()
        controller.onSessions(listOf(sessionInfo(1u)))
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `our own restart of a session without a picture needs no attach`() {
        val controller = withOpenSession()
        controller.offline()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Exited(0))))
        controller.onError(ErrorCode.INVALID_REQUEST, "这个会话的画面没有保留，请先恢复会话")
        controller.restart(1u)
        client.calls.clear()
        controller.onSessions(listOf(sessionInfo(1u)))
        controller.onOpened(sessionInfo(1u))
        controller.open!!.onViewSize(40, 20)
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    /** The library attaches by itself then. */
    @Test
    fun `an ended session restarted during a disconnect is not attached twice`() {
        val controller = withOpenSession()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Exited(0))))
        controller.offline()
        controller.online()
        client.calls.clear()
        controller.onSessions(listOf(sessionInfo(1u)))
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `open session comes back after a failed login`() {
        val controller = withOpenSession()
        controller.write("draft")
        controller.onState(ConnectionState.Failed(Failure.AUTH_FAILED, "登录失败"))
        assertFalse(controller.open!!.live)
        controller.connect()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u)))
        controller.onSnapshot(1u, "\u001bcback".toByteArray())
        assertTrue(controller.open!!.live)
        assertEquals("back", controller.screenText())
        assertEquals("draft", controller.draft)
    }

    @Test
    fun `history shows a session once`() {
        val controller = controller()
        val item = HistoryItem("a", "/", "new", 2uL, null)
        controller.onHistory(listOf(item, HistoryItem("a", "/", "old", 1uL, null)))
        assertEquals(listOf(item), controller.history)
    }

    @Test
    fun `text sent just before the app ends is recovered once`() {
        val controller = withOpenSession()
        controller.write("a")
        controller.submit()
        val next = controller()
        next.onSessions(listOf(sessionInfo(1u)))
        next.openSession(1u)
        assertEquals("a", next.draft)
        assertNotNull(next.notice)
        next.closeSession()
        next.openSession(1u)
        assertNull(next.notice)
    }

    @Test
    fun `text handed back does not make the app forget other waiting text`() {
        val controller = withOpenSession()
        for (text in listOf("a", "b")) {
            controller.write(text)
            controller.submit()
        }
        controller.onUnsent(1u, "a", true)
        controller.write("")
        val next = controller()
        next.onSessions(listOf(sessionInfo(1u)))
        next.openSession(1u)
        assertEquals("b", next.draft)
    }

    @Test
    fun `older unconfirmed text goes before text that waited`() {
        val controller = withOpenSession()
        client.detached = listOf("b")
        client.unconfirmed = listOf(UnsentText(1u, "a"))
        controller.close()
        assertEquals("a\nb", drafts.get(1u))
    }

    @Test
    fun `the first picture has the size of the attach`() {
        val controller = controller()
        controller.online()
        controller.onSessions(listOf(sessionInfo(1u)))
        controller.openSession(1u)
        controller.open!!.onViewSize(40, 20)
        controller.open!!.onViewSize(40, 10)
        mainThread.elapse()
        controller.onSnapshot(1u, "\u001bc$ ".toByteArray())
        assertEquals(20, controller.open!!.terminal.emulator.mRows)
    }

    @Test
    fun `errors go to where the request was made`() {
        val controller = controller()
        controller.online()
        controller.chooseDirectory()
        controller.onError(ErrorCode.BAD_DIRECTORY, "目录不存在")
        assertEquals("目录不存在", controller.choosingError)
        assertNull(controller.error)
        controller.cancelChoosing()
        controller.onError(ErrorCode.IO, "失败")
        assertEquals("失败", controller.error)
    }

    @Test
    fun `an unknown host waits for the answer of the user`() {
        val controller = controller()
        for (answer in listOf(true, false)) {
            var result: Boolean? = null
            val asking = thread { result = controller.onHostKey("SHA256:x") }
            while (controller.hostKeyQuestion == null) Thread.sleep(1)
            assertEquals("SHA256:x", controller.hostKeyQuestion!!.fingerprint)
            controller.hostKeyQuestion!!.answer(answer)
            asking.join()
            assertEquals(answer, result)
            assertNull(controller.hostKeyQuestion)
        }
        assertEquals(listOf("SHA256:x"), trusted)
        controller.close()
        assertFalse(controller.onHostKey("SHA256:x"))
    }

    @Test
    fun `nothing changes after leaving the host`() {
        val controller = withOpenSession()
        val open = controller.open!!
        controller.close()
        assertEquals(listOf("detach 1", "disconnect"), client.takeCalls())
        open.onViewSize(10, 10)
        open.terminal.write("x")
        controller.offline()
        assertTrue(controller.connected)
        assertEquals(emptyList<String>(), client.takeCalls())
    }
}
