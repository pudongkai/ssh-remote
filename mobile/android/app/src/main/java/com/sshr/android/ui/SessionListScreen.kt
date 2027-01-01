package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.sshr.android.R
import com.sshr.android.Screen
import com.sshr.android.SshrApp
import com.sshr.android.session.HostController
import com.sshr.android.session.running
import com.sshr.core.ExternalInfo
import com.sshr.core.HistoryItem
import com.sshr.core.SessionInfo
import com.sshr.core.SessionKind

@Composable
fun SessionListScreen(app: SshrApp, controller: HostController) {
    if (controller.choosing) {
        NewClaudeScreen(controller)
        HostDialogs(controller)
        return
    }
    var closing by remember { mutableStateOf<SessionInfo?>(null) }
    var resuming by remember { mutableStateOf<HistoryItem?>(null) }
    val leave = { app.show(Screen.Hosts) }
    BackHandler(onBack = leave)
    Page(controller.host.title, onBack = leave) { padding ->
        LazyColumn(Modifier.fillMaxSize().padding(padding), contentPadding = PaddingValues(bottom = 16.dp)) {
            item {
                Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    StatusBanners(app, controller)
                    NewSessionButtons(controller)
                }
            }
            sessionGroups(controller, onClose = { if (it.running) closing = it else controller.endSession(it.id) })
            historyGroup(controller) { item ->
                val active = controller.sessionOf(item)
                if (active != null) controller.openSession(active) else resuming = item
            }
        }
    }
    closing?.let { session ->
        ConfirmDialog(
            "结束“${session.title}”？",
            confirm = "结束会话",
            onConfirm = {
                controller.endSession(session.id)
                closing = null
            },
            onDismiss = { closing = null },
        ) {
            Text(if (session.kind == SessionKind.CLAUDE) "会话里正在运行的程序会停止。对话留在“Claude 历史会话”里，之后可以恢复。" else "终端里正在运行的程序会停止。")
        }
    }
    resuming?.let { item -> ResumeDialog(controller, item) { resuming = null } }
    HostDialogs(controller)
}

@Composable
private fun ResumeDialog(controller: HostController, item: HistoryItem, onDone: () -> Unit) {
    ConfirmDialog(
        "恢复这个会话？",
        confirm = "恢复",
        onConfirm = {
            controller.resume(item)
            onDone()
        },
        onDismiss = onDone,
    ) {
        Text(item.title, maxLines = 3, overflow = TextOverflow.Ellipsis)
        Text("恢复后接着原来的对话。正在别的终端里运行的会话列在“其他位置运行中”，请到那里继续；没有列出、但你知道它还在运行的，请先在那边关掉，否则两边会同时写同一份记录。")
    }
}

@Composable
private fun NewSessionButtons(controller: HostController) {
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(controller::chooseDirectory, enabled = controller.connected && !controller.creating) { Text("新建 Claude 会话") }
        OutlinedButton({ controller.create(SessionKind.SHELL, controller.home) }, enabled = controller.connected && !controller.creating) { Text("新建终端") }
    }
}

private fun LazyListScope.sessionGroups(controller: HostController, onClose: (SessionInfo) -> Unit) {
    val (running, finished) = controller.sessions.asReversed().partition { it.running }
    item { GroupTitle("运行中") }
    if (running.isEmpty()) item { Hint("还没有会话") }
    items(running, key = { "s${it.id}" }) { SessionRow(controller, it, onClose) }
    if (controller.external.isNotEmpty()) {
        item { GroupTitle("其他位置运行中") }
        items(controller.external, key = { "e${it.session.process.pid}-${it.session.process.startedAt}" }) { ExternalRow(controller, it) }
    }
    if (finished.isNotEmpty()) {
        item { GroupTitle("已结束") }
        items(finished, key = { "s${it.id}" }) { SessionRow(controller, it, onClose) }
    }
}

private fun LazyListScope.historyGroup(controller: HostController, onResume: (HistoryItem) -> Unit) {
    item {
        Row(verticalAlignment = Alignment.Bottom) {
            GroupTitle("Claude 历史会话", Modifier.weight(1f))
            TextButton(controller::refreshHistory, enabled = controller.connected) { Text("刷新") }
        }
    }
    if (controller.history.isEmpty()) item { Hint("最近 30 天没有记录") }
    items(controller.history, key = { "h${it.claudeSessionId}" }) { item ->
        val running = controller.sessionOf(item) != null
        ListRow(
            item.title,
            historyDetail(item, System.currentTimeMillis() / 1000, running, controller.home),
            enabled = controller.connected,
            onClick = { onResume(item) },
            leading = { if (running) RunningDot() },
        )
    }
}

@Composable
private fun SessionRow(controller: HostController, session: SessionInfo, onClose: (SessionInfo) -> Unit) {
    val muted = MaterialTheme.colorScheme.outline
    ListRow(
        session.title,
        "${kindName(session.kind)} · ${shorten(session.cwd, controller.home)}",
        enabled = true,
        onClick = { controller.openSession(session.id) },
        leading = { if (session.running) RunningDot() else Dot(muted) },
        trailing = {
            val description = if (session.running) "结束并关闭会话" else "从列表中移除"
            SymbolButton(R.drawable.ic_close, description, enabled = controller.connected) { onClose(session) }
        },
    )
}

@Composable
private fun RunningDot() = Dot(RunningColor)

@Composable
private fun Dot(color: Color) = Box(Modifier.padding(end = 10.dp).size(8.dp).background(color, CircleShape))

@Composable
private fun ExternalRow(controller: HostController, info: ExternalInfo) {
    ListRow(
        info.session.title,
        externalDetail(info, controller.home),
        enabled = true,
        onClick = { controller.watch(info) },
        warning = info.shared,
        leading = { RunningDot() },
    )
}

@Composable
fun ListRow(
    title: String,
    detail: String?,
    enabled: Boolean,
    onClick: () -> Unit,
    warning: String? = null,
    leading: @Composable () -> Unit = {},
    trailing: @Composable () -> Unit = {},
) {
    Row(
        Modifier.fillMaxWidth().clickable(enabled, onClick = onClick).heightIn(min = 56.dp).padding(start = 16.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        leading()
        Column(Modifier.weight(1f).padding(vertical = 8.dp)) {
            Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyLarge)
            if (detail != null) {
                val color = MaterialTheme.colorScheme.onSurfaceVariant
                Text(detail, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall, color = color)
            }
            if (warning != null) Text(warning, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
        }
        trailing()
    }
}

@Composable
fun GroupTitle(text: String, modifier: Modifier = Modifier) {
    val color = MaterialTheme.colorScheme.onSurfaceVariant
    Text(text, modifier.padding(start = 16.dp, top = 18.dp, bottom = 4.dp), style = MaterialTheme.typography.titleSmall, color = color)
}

@Composable
fun Hint(text: String) {
    val color = MaterialTheme.colorScheme.onSurfaceVariant
    Text(text, Modifier.padding(horizontal = 16.dp, vertical = 6.dp), style = MaterialTheme.typography.bodyMedium, color = color)
}
