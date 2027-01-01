package com.sshr.android

import com.sshr.android.data.KeyValue
import com.sshr.android.session.MainThread
import com.sshr.core.ClientInterface
import com.sshr.core.SessionInfo
import com.sshr.core.SessionKind
import com.sshr.core.SessionState
import com.sshr.core.UnsentText

class MemoryKeyValue : KeyValue {
    private val values = mutableMapOf<String, String>()
    override fun get(key: String): String? = values[key]
    override fun set(key: String, value: String?) {
        if (value == null) values.remove(key) else values[key] = value
    }

    override fun keys(): Set<String> = values.keys.toSet()
}

/** Runs everything at once, except what is delayed: `elapse` runs that. */
class DirectThread : MainThread {
    private val delayed = mutableListOf<() -> Unit>()
    override fun run(action: () -> Unit) = action()
    override fun post(action: () -> Unit) = action()
    override fun postDelayed(millis: Long, action: () -> Unit): () -> Unit {
        delayed += action
        return { delayed -= action }
    }

    fun elapse() {
        val due = delayed.toList()
        delayed.clear()
        due.forEach { it() }
    }
}

/** Notes the requests, in the order they were made. */
class FakeClient : ClientInterface {
    val calls = mutableListOf<String>()
    var online = true
    var submitAccepted = true
    var detached = emptyList<String>()
    var unconfirmed = emptyList<UnsentText>()

    fun takeCalls(): List<String> = calls.toList().also { calls.clear() }

    private fun note(call: String): Boolean {
        calls += call
        return online
    }

    override fun attach(id: ULong, cols: UShort, rows: UShort) = note("attach $id ${cols}x$rows")
    override fun closeSession(id: ULong) = note("close $id")
    override fun connect() {
        note("connect")
    }

    override fun create(kind: SessionKind, cwd: String, resume: String?, cols: UShort, rows: UShort) = note("create $kind $cwd $resume ${cols}x$rows")
    override fun detach(id: ULong): List<String> {
        note("detach $id")
        return detached
    }

    override fun disconnect(): List<UnsentText> {
        note("disconnect")
        return unconfirmed
    }

    override fun input(id: ULong, data: ByteArray) = note("input $id ${String(data).replace("\u001b", "^")}")
    override fun listDirs(path: String?) = note("dirs $path")
    override fun listHistory() = note("history")
    override fun networkChanged() {
        note("network")
    }

    override fun resize(id: ULong, cols: UShort, rows: UShort) = note("resize $id ${cols}x$rows")
    override fun restart(id: ULong) = note("restart $id")
    override fun submit(id: ULong, text: String, bracketed: Boolean): Boolean {
        note("submit $id $text $bracketed")
        return submitAccepted
    }
}

fun sessionInfo(
    id: ULong,
    state: SessionState = SessionState.Running,
    cols: Int = 40,
    rows: Int = 20,
    kind: SessionKind = SessionKind.SHELL,
) = SessionInfo(id, kind, "/Users/me/demo", null, "demo", 0u, 0u, state, cols.toUShort(), rows.toUShort())
