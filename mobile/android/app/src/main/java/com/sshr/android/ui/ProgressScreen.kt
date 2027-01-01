package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.sshr.android.SshrApp
import com.sshr.android.session.Following
import com.sshr.android.session.HostController
import com.sshr.android.session.ListPosition
import com.sshr.android.session.WatchedSession
import com.sshr.core.ProgressItem
import com.sshr.core.ProgressKind
import com.sshr.core.ProgressState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive

/** What a Claude session that runs elsewhere is doing, without its terminal. */
@Composable
fun ProgressScreen(app: SshrApp, controller: HostController, watched: WatchedSession) {
    var confirming by remember(watched) { mutableStateOf(false) }
    val canContinue = controller.connected && !controller.creating && controller.continuing == null && watched.canBeContinued
    // A question that went away by itself must not come back later.
    LaunchedEffect(canContinue) { if (!canContinue) confirming = false }
    BackHandler(onBack = controller::stopWatching)
    Page(watched.info.session.title, onBack = controller::stopWatching) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            Header(app, controller, watched)
            Entries(watched, Modifier.weight(1f).fillMaxWidth())
            TakeOverBar(controller, watched, canContinue) { confirming = true }
        }
    }
    if (confirming && canContinue) {
        ConfirmDialog(
            "继续会话？",
            confirm = "结束原来的并继续",
            onConfirm = {
                confirming = false
                controller.takeOver()
            },
            onDismiss = { confirming = false },
        ) {
            Text(watched.info.takeOverPrompt)
        }
    }
    HostDialogs(controller)
}

@Composable
private fun Header(app: SshrApp, controller: HostController, watched: WatchedSession) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(externalDetail(watched.info, controller.home), style = MaterialTheme.typography.bodySmall, color = muted)
        Text("只读进度，不是原终端画面；回复写完一段才会出现", style = MaterialTheme.typography.bodySmall, color = muted)
        watched.info.shared?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
        StatusBanners(app, controller)
        when (watched.state) {
            ProgressState.ENDED -> Banner("这个会话已结束，可以从历史会话里恢复。")
            ProgressState.UNREADABLE -> Banner("读不出这个会话的进度，可能是 Claude Code 换了记录格式。", isError = true)
            else -> Unit
        }
    }
}

/** Follows new entries unless the user has scrolled up. */
@Composable
private fun Entries(watched: WatchedSession, modifier: Modifier) {
    val list = rememberLazyListState()
    // A conversation that starts over is followed again.
    val following = remember(watched, watched.entries.isEmpty()) { Following() }
    FollowEnd(list, following)
    val hint = when (watched.state) {
        null -> "正在读取…"
        ProgressState.NO_RECORD -> "还没有对话内容"
        else -> null
    }
    if (watched.entries.isEmpty()) {
        Box(modifier) { if (hint != null) Hint(hint) }
        return
    }
    LazyColumn(modifier, list, PaddingValues(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        items(watched.entries, key = { it.id }) { Entry(it.item) }
        item { Spacer(Modifier.height(4.dp)) }
    }
}

@Composable
private fun FollowEnd(list: LazyListState, following: Following) {
    LaunchedEffect(list, following) {
        snapshotFlow { list.position() }.collect {
            // While the user scrolls, the list refuses; the end of that is reported here as well.
            if (following.onPosition(it)) list.scrollToEnd()
        }
    }
}

private fun LazyListState.position() = ListPosition(
    isScrollInProgress, atEnd = !canScrollForward, firstEntry = layoutInfo.visibleItemsInfo.firstOrNull()?.key as? Long, firstVisibleItemScrollOffset,
)

private suspend fun LazyListState.scrollToEnd() {
    try {
        scrollToItem((layoutInfo.totalItemsCount - 1).coerceAtLeast(0))
    } catch (e: CancellationException) {
        // The user has started to scroll, which does not end the following unless the screen is gone.
        currentCoroutineContext().ensureActive()
    }
}

@Composable
private fun Entry(item: ProgressItem) {
    val colors = MaterialTheme.colorScheme
    SelectionContainer {
        when (item.kind) {
            ProgressKind.USER -> Text(
                item.text,
                Modifier.fillMaxWidth().background(colors.primaryContainer, RoundedCornerShape(10.dp)).padding(horizontal = 12.dp, vertical = 8.dp),
                color = colors.onPrimaryContainer,
                style = MaterialTheme.typography.bodyMedium,
            )
            ProgressKind.ASSISTANT -> Text(item.text, style = MaterialTheme.typography.bodyMedium)
            ProgressKind.TOOL, ProgressKind.TOOL_ERROR -> Text(
                item.text,
                color = if (item.kind == ProgressKind.TOOL) colors.onSurfaceVariant else colors.error,
                fontFamily = FontFamily.Monospace,
                style = MaterialTheme.typography.bodySmall,
            )
            ProgressKind.NOTICE -> Text(item.text, color = colors.outline, style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun TakeOverBar(controller: HostController, watched: WatchedSession, canContinue: Boolean, onContinue: () -> Unit) {
    val session = watched.info.session
    val ending = controller.continuing == session.claudeSessionId
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (watched.listed) session.takeOverBlocked?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
            Button(onContinue, enabled = canContinue) { Text(if (ending) "正在结束原来的 claude…" else "继续会话") }
            val here = session.activeSession?.takeIf { controller.session(it) != null }
            if (here != null) OutlinedButton({ controller.openSession(here) }) { Text("打开 sshr 里的会话") }
        }
    }
}
