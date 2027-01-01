package com.sshr.android

import com.sshr.android.data.AuthKind
import com.sshr.android.data.Drafts
import com.sshr.android.data.Host
import com.sshr.android.session.HostController
import com.sshr.android.ui.externalDetail
import com.sshr.android.ui.historyDetail
import com.sshr.core.ConnectionState
import com.sshr.core.ErrorCode
import com.sshr.core.ExternalInfo
import com.sshr.core.HistoryItem
import com.sshr.core.ProgressItem
import com.sshr.core.ProgressKind
import com.sshr.core.ProgressState
import com.sshr.core.ProgressUpdate
import com.sshr.core.SessionKind
import com.sshr.core.SessionState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Claude sessions that run elsewhere on the host. */
class ExternalSessionTest {
    private val client = FakeClient()
    private val info = externalInfo("a", 5u)

    private fun online(vararg external: ExternalInfo): HostController {
        val host = Host("h", "", "mac", 22, "me", AuthKind.KEY, null, null)
        return HostController(host, Drafts(MemoryKeyValue(), "h"), DirectThread(), {}) { client }.apply {
            connected()
            onSessions(listOf(sessionInfo(1u)))
            onExternal(external.toList())
            client.calls.clear()
        }
    }

    private fun HostController.connected() = onState(ConnectionState.Connected("0.4.1+external-sessions", "/Users/me", "me"))

    private fun update(vararg texts: String, state: ProgressState = ProgressState.LIVE, cleared: Boolean = false, dropped: UInt = 0u) =
        ProgressUpdate(info.session.process, state, cleared, dropped, texts.map { ProgressItem(0u, ProgressKind.ASSISTANT, it) })

    private fun HostController.texts() = watched!!.entries.map { it.item.text }

    @Test
    fun `shows the progress of one process`() {
        val controller = online(info, externalInfo("b", 6u))
        controller.watch(info)
        assertEquals(listOf("watch 5"), client.takeCalls())
        assertNull(controller.watched!!.state)
        controller.onProgress(update("one", "two", cleared = true))
        controller.onProgress(update("three", dropped = 1u))
        controller.onProgress(ProgressUpdate(externalInfo("b", 6u).session.process, ProgressState.ENDED, true, 0u, emptyList()))
        assertEquals(listOf("two", "three"), controller.texts())
        assertEquals(ProgressState.LIVE, controller.watched!!.state)
        assertEquals(3, (controller.watched!!.entries + controller.watched!!.entries.first().copy(id = 99)).map { it.id }.distinct().size)

        controller.stopWatching()
        controller.onProgress(update("late"))
        assertNull(controller.watched)
        assertEquals(listOf("stop watching"), client.takeCalls())
    }

    @Test
    fun `more may be dropped than is on screen`() {
        val controller = online(info)
        controller.watch(info)
        controller.onProgress(update("one"))
        controller.onProgress(update("two", dropped = 5u))
        assertEquals(listOf("two"), controller.texts())
    }

    @Test
    fun `what was shown stays after the process has ended`() {
        val controller = online(info)
        controller.watch(info)
        controller.onProgress(update("one", cleared = true))
        assertTrue(controller.watched!!.canBeContinued)
        controller.onExternal(emptyList())
        assertFalse(controller.watched!!.canBeContinued)
        controller.onProgress(update(state = ProgressState.ENDED))
        assertEquals(listOf("one"), controller.texts())
        assertEquals("demo", controller.watched!!.info.session.title)
        assertEquals("the history has it now", listOf("watch 5", "history"), client.takeCalls())
    }

    @Test
    fun `follows changes of the list`() {
        val controller = online(info)
        controller.watch(info)
        controller.onExternal(listOf(externalInfo("a", 5u, blocked = "被暂停"), externalInfo("b", 6u)))
        assertEquals("被暂停", controller.watched!!.info.session.takeOverBlocked)
        assertFalse(controller.watched!!.canBeContinued)
        assertEquals(listOf("watch 5"), client.takeCalls())
    }

    @Test
    fun `a session that was continued is opened`() {
        val controller = online(info)
        controller.watch(info)
        controller.takeOver()
        controller.takeOver()
        assertEquals("a", controller.continuing)
        assertEquals(listOf("watch 5", "take over a 5 48x30"), client.takeCalls())
        controller.onSessions(listOf(sessionInfo(1u), sessionInfo(2u, kind = SessionKind.CLAUDE, claudeSessionId = "a")))
        controller.onOpened(sessionInfo(2u, claudeSessionId = "a"))
        assertNull(controller.continuing)
        assertNull(controller.watched)
        assertEquals(2uL, controller.open!!.id)
        assertEquals(listOf("history", "stop watching"), client.takeCalls())
    }

    @Test
    fun `a session that could not be continued can be tried again`() {
        val controller = online(info)
        controller.watch(info)
        controller.takeOver()
        controller.onError(ErrorCode.IO, "something else")
        controller.onTakeOverFailed("b", "another one")
        assertEquals("a", controller.continuing)
        controller.onTakeOverFailed("a", "还没有退出")
        assertEquals("还没有退出", controller.error)
        assertNull(controller.continuing)
        assertEquals(5u, controller.watched!!.info.session.process.pid)
    }

    @Test
    fun `the wait for a session to be continued survives a lost connection`() {
        val controller = online(info)
        controller.watch(info)
        controller.takeOver()
        controller.onState(ConnectionState.Reconnecting("连接已断开"))
        client.takeCalls()
        controller.takeOver()
        controller.connected()
        controller.takeOver()
        assertEquals("a", controller.continuing)
        assertEquals("not asked twice", listOf("history"), client.takeCalls())
        controller.onTakeOverFailed("a", "没有收到继续的结果")
        assertNull(controller.continuing)
        assertEquals("没有收到继续的结果", controller.error)
        client.online = false
        controller.takeOver()
        assertNull(controller.continuing)
        assertTrue(controller.error!!.contains("没有连接"))
    }

    @Test
    fun `a continued session does not take the screen from another one`() {
        val other = externalInfo("b", 6u)
        val elsewhere = listOf<HostController.() -> Unit>({ openSession(1u) }, { watch(other) }, { stopWatching(); chooseDirectory() })
        for (go in elsewhere) {
            val controller = online(info, other)
            controller.watch(info)
            controller.takeOver()
            controller.go()
            client.takeCalls()
            val (open, watched, choosing) = Triple(controller.open, controller.watched, controller.choosing)
            controller.onOpened(sessionInfo(2u, claudeSessionId = "a"))
            assertEquals(listOf("detach 2"), client.takeCalls())
            assertEquals(Triple(open, watched, choosing), Triple(controller.open, controller.watched, controller.choosing))
            assertNull(controller.continuing)
            assertTrue(controller.news!!.contains("已经在 sshr 里继续"))
            controller.openSession(2u)
            assertNull(controller.news)
        }
    }

    @Test
    fun `a session resumed by hand is not taken for the one being continued`() {
        val controller = online(info)
        controller.watch(info)
        controller.takeOver()
        controller.onState(ConnectionState.Reconnecting("连接已断开"))
        controller.connected()
        controller.onExternal(emptyList())
        controller.stopWatching()
        controller.resume(HistoryItem("a", "/work", "title", 0u, null))
        assertNull(controller.continuing)
        client.takeCalls()
        controller.onOpened(sessionInfo(2u, claudeSessionId = "a"))
        assertEquals(2uL, controller.open!!.id)
        assertNull(controller.news)
        assertEquals(emptyList<String>(), client.takeCalls())
    }

    @Test
    fun `a continued session is opened from the list`() {
        val controller = online(info)
        controller.watch(info)
        controller.takeOver()
        controller.stopWatching()
        controller.onOpened(sessionInfo(2u, claudeSessionId = "a"))
        assertEquals(2uL, controller.open!!.id)
    }

    @Test
    fun `sessions running elsewhere are shown instead of resumed`() {
        val controller = online(info)
        val item = HistoryItem("a", "/work", "title", 0u, null)
        controller.resume(item)
        assertEquals(5u, controller.watched!!.info.session.process.pid)
        controller.stopWatching()
        controller.onSessions(listOf(sessionInfo(1u, SessionState.Lost, claudeSessionId = "a"), sessionInfo(2u, SessionState.Lost)))
        controller.restart(1u)
        assertEquals(listOf("watch 5", "stop watching", "history", "watch 5"), client.takeCalls())
        controller.stopWatching()
        controller.restart(2u)
        assertEquals(listOf("stop watching", "restart 2"), client.takeCalls())
        controller.onError(ErrorCode.IO, "x")
        controller.resume(item.copy(claudeSessionId = "c"))
        assertEquals(listOf("create CLAUDE /work c 48x30"), client.takeCalls())
    }

    @Test
    fun `a session and progress are never open together`() {
        val controller = online(info)
        controller.openSession(1u)
        controller.watch(info)
        assertNull(controller.open)
        controller.openSession(1u)
        assertNull(controller.watched)
        assertEquals(listOf("detach 1", "watch 5", "stop watching"), client.takeCalls())
        controller.closeSession()
        controller.watch(info)
        assertNull("progress is not restored after the app was ended", controller.current)
        controller.close()
        assertNull(controller.watched)
    }

    @Test
    fun `marks past sessions that run on sshr`() {
        val controller = online()
        val item = HistoryItem("a", "/Users/me/demo", "title", 40u, null)
        assertNull(controller.sessionOf(item))
        assertEquals("1 分钟前 · ~/demo", historyDetail(item, 100, running = false, "/Users/me"))
        repeat(2) { controller.onSessions(listOf(sessionInfo(1u), sessionInfo(2u, kind = SessionKind.CLAUDE, claudeSessionId = "a"), sessionInfo(3u, SessionState.Lost))) }
        assertEquals("asked again when one starts", listOf("history"), client.takeCalls())
        assertEquals(2uL, controller.sessionOf(item.copy(activeSession = 2u)))
        assertNull("ended since", controller.sessionOf(item.copy(activeSession = 3u)))
        assertEquals("运行中 · 1 分钟前 · ~/demo", historyDetail(item, 100, running = true, "/Users/me"))
    }

    @Test
    fun `describes where a session runs`() {
        assertEquals("终端 · 空闲 · ~/demo", externalDetail(info, "/Users/me"))
        assertEquals("终端 · /Users/me/demo", externalDetail(info.copy(status = null), "/Users/you"))
    }
}
