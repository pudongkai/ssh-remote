package com.sshr.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.sshr.android.Screen
import com.sshr.android.SshrApp
import com.sshr.android.data.Host

@Composable
fun HostListScreen(app: SshrApp) {
    val open = rememberLocalNetworkRequest<Host> { app.openHost(it) }
    var removing by remember { mutableStateOf<Host?>(null) }
    Page("SSHRemote", actions = { TextButton({ app.show(Screen.Licenses) }) { Text("开源许可") } }) { padding ->
        val hosts = app.hosts.hosts
        LazyColumn(
            Modifier.fillMaxSize().padding(padding),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            app.problem?.let { item { Banner(it, isError = true) } }
            if (hosts.isEmpty()) item { Introduction() }
            items(hosts, key = { it.id }) { host ->
                HostCard(host, onOpen = { open(host) }, onEdit = { app.show(Screen.EditHost(host.id)) }, onRemove = { removing = host })
            }
            item { Button({ app.show(Screen.EditHost(null)) }) { Text("添加电脑") } }
        }
    }
    removing?.let { host ->
        ConfirmDialog(
            "删除“${host.title}”？",
            confirm = "删除",
            onConfirm = {
                app.removeHost(host)
                removing = null
            },
            onDismiss = { removing = null },
        ) {
            Text("这台手机上保存的密钥和密码会一起删除。电脑上的会话不受影响。")
        }
    }
}

@Composable
private fun Introduction() {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("在手机上查看和操作电脑里的 Claude Code 会话和终端。", style = MaterialTheme.typography.bodyLarge)
        Text(
            "电脑需要是 Mac，装好 SSHRemote 0.4.0 以上并启用被控，在系统设置里打开“远程登录”。手机要能访问这台电脑，不在同一个网络时先连上 VPN。",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

@Composable
private fun HostCard(host: Host, onOpen: () -> Unit, onEdit: () -> Unit, onRemove: () -> Unit) {
    Card(
        Modifier.clickable(onClickLabel = "连接", onClick = onOpen),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainer),
    ) {
        Row(Modifier.padding(start = 16.dp, end = 4.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(host.title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                val port = if (host.port == Host.DEFAULT_PORT) "" else ":${host.port}"
                Text(
                    "${host.user}@${host.address}$port",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            TextButton(onEdit) { Text("修改") }
            TextButton(onRemove) { Text("删除") }
        }
    }
}
