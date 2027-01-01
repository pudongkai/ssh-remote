package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.sshr.android.R
import com.sshr.android.SshrApp
import com.sshr.android.session.HostController
import com.sshr.android.session.OpenSession
import com.sshr.android.session.QuickKey
import com.sshr.android.session.running

/** Below this height the title makes way for the terminal while the keyboard is open. */
private val LOW_SCREEN = 480.dp

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun SessionScreen(app: SshrApp, controller: HostController, session: OpenSession) {
    BackHandler(onBack = controller::closeSession)
    val info = controller.session(session.id)
    val running = info?.running == true
    val low = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() } < LOW_SCREEN
    Column(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surface).windowInsetsPadding(WindowInsets.safeDrawing)) {
        if (!low || !WindowInsets.isImeVisible) TitleBar(info?.title.orEmpty(), info?.cwd?.let { shorten(it, controller.home) }, controller::closeSession)
        val margin = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
        StatusBanners(app, controller, margin)
        if (info != null && !running) {
            Banner("会话已结束", margin) {
                TextButton({ controller.restart(session.id) }, enabled = controller.connected && !controller.creating) { Text("恢复") }
            }
        }
        TerminalPane(session, app.fontSize, onZoom = { app.fontSize += it }, Modifier.weight(1f).fillMaxWidth().background(Color.Black))
        controller.notice?.let {
            Banner(it, margin) { TextButton(controller::dismissNotice) { Text("知道了") } }
        }
        QuickKeys(enabled = running && session.live, onPress = controller::press)
        InputBar(controller.draft, controller::write, controller::submit)
    }
    HostDialogs(controller)
}

@Composable
private fun TitleBar(title: String, directory: String?, onBack: () -> Unit) {
    Row(Modifier.fillMaxWidth().height(48.dp).padding(end = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        SymbolButton(R.drawable.ic_back, "返回会话列表", onClick = onBack)
        Column {
            Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
            if (directory != null) {
                val color = MaterialTheme.colorScheme.onSurfaceVariant
                Text(directory, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall, color = color)
            }
        }
    }
}

@Composable
private fun QuickKeys(enabled: Boolean, onPress: (QuickKey) -> Unit) {
    val colors = MaterialTheme.colorScheme
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        for (key in QuickKey.entries) {
            Box(
                Modifier
                    .height(38.dp)
                    .widthIn(min = 42.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(colors.secondaryContainer)
                    .clickable(enabled, role = Role.Button) { onPress(key) }
                    .padding(horizontal = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                val color = colors.onSecondaryContainer.copy(alpha = if (enabled) 1f else 0.4f)
                Text(key.label, style = MaterialTheme.typography.labelLarge, color = color)
            }
        }
    }
}

// The text belongs to the state behind the screen, which the newer text fields do not support directly.
@Suppress("DEPRECATION")
@Composable
private fun InputBar(text: String, onChange: (String) -> Unit, onSend: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    Row(Modifier.fillMaxWidth().padding(start = 8.dp, end = 2.dp, bottom = 4.dp), verticalAlignment = Alignment.Bottom) {
        BasicTextField(
            text,
            onChange,
            Modifier.weight(1f).background(colors.surfaceContainerHighest, RoundedCornerShape(12.dp)).padding(horizontal = 14.dp, vertical = 12.dp),
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
            cursorBrush = SolidColor(colors.primary),
            maxLines = 5,
            decorationBox = { field ->
                if (text.isEmpty()) Text("输入内容，可用键盘的语音输入", style = MaterialTheme.typography.bodyLarge, color = colors.onSurfaceVariant)
                field()
            },
        )
        SymbolButton(R.drawable.ic_send, "发送", enabled = text.isNotBlank(), onClick = onSend)
    }
}
