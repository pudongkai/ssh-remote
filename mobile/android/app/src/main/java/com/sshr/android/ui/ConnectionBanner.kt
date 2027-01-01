package com.sshr.android.ui

import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import com.sshr.android.Screen
import com.sshr.android.SshrApp
import com.sshr.android.session.HostController
import com.sshr.core.ConnectionState
import com.sshr.core.Failure

/** Tells about a connection that is not there, and what the host reported. */
@Composable
fun StatusBanners(app: SshrApp, controller: HostController, modifier: Modifier = Modifier) {
    when (val state = controller.connection) {
        is ConnectionState.Connected -> Unit
        is ConnectionState.Connecting -> Banner("正在连接…", modifier)
        is ConnectionState.Reconnecting -> {
            Banner("重连中…（${state.reason}）", modifier)
            LocalNetworkHint(modifier)
        }
        is ConnectionState.Failed -> Banner(state.reason, modifier, isError = true) {
            if (state.failure == Failure.AUTH_FAILED || state.failure == Failure.HOST_KEY_MISMATCH) {
                TextButton({ app.show(Screen.EditHost(controller.host.id)) }) { Text("修改") }
            }
            TextButton(controller::connect) { Text("重试") }
        }
    }
    controller.error?.let {
        Banner(it, modifier, isError = true) { TextButton(controller::dismissError) { Text("知道了") } }
    }
    controller.news?.let {
        Banner(it, modifier) { TextButton(controller::dismissNews) { Text("知道了") } }
    }
}

/** Questions and reports that need an answer, whatever screen of the host is shown. */
@Composable
fun HostDialogs(controller: HostController) {
    controller.hostKeyQuestion?.let { question ->
        ConfirmDialog(
            "第一次连接这台电脑",
            confirm = "信任并连接",
            onConfirm = { question.answer(true) },
            onDismiss = { question.answer(false) },
        ) {
            Text("请核对主机指纹，和电脑上显示的一致再继续：")
            SelectionContainer { Text(question.fingerprint, fontFamily = FontFamily.Monospace) }
            Text("在电脑的终端里执行 ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub 可以看到指纹。")
        }
    }
    controller.homeless?.let { text ->
        val context = LocalContext.current
        ConfirmDialog(
            "会话已关闭",
            confirm = "复制",
            onConfirm = {
                context.copyText(text)
                controller.dismissHomeless()
            },
            onDismiss = controller::dismissHomeless,
            dismiss = "不用了",
        ) {
            Text("这段内容可能没有发出：")
            Text(text, maxLines = 8)
        }
    }
}
