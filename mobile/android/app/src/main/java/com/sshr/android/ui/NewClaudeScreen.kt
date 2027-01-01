package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.sshr.android.session.Directories
import com.sshr.android.session.HostController
import com.sshr.core.SessionKind

/** Choosing the project directory of a new Claude session. */
@Composable
fun NewClaudeScreen(controller: HostController) {
    val directories = controller.directories
    // Browsing fills in the directory that is listed.
    var path by remember(directories?.path) { mutableStateOf(directories?.path.orEmpty()) }
    BackHandler(onBack = controller::cancelChoosing)
    Page("新建 Claude 会话", onBack = controller::cancelChoosing) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(
                    path,
                    { path = it },
                    Modifier.fillMaxWidth(),
                    label = { Text("电脑上的项目目录") },
                    placeholder = { Text("~/work/项目") },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    val target = path.trim()
                    Button({ controller.create(SessionKind.CLAUDE, target) }, enabled = controller.connected && !controller.creating && target.isNotEmpty()) { Text("开始") }
                    OutlinedButton({ controller.browse(target.ifEmpty { "~" }) }, enabled = controller.connected) { Text("浏览子目录") }
                }
                controller.choosingError?.let { Banner(it, isError = true) }
                if (!controller.connected) Banner("还没有连接到被控端")
            }
            DirectoryList(controller, directories, onChoose = { path = it })
        }
    }
}

@Composable
private fun DirectoryList(controller: HostController, directories: Directories?, onChoose: (String) -> Unit) {
    val listed = directories?.path
    LazyColumn(Modifier.fillMaxSize()) {
        if (listed == null) {
            item { GroupTitle("最近的项目") }
            if (directories != null && directories.recent.isEmpty()) item { Hint("没有最近的项目目录") }
            items(directories?.recent.orEmpty()) { ListRow(shorten(it, controller.home), null, enabled = true, onClick = { onChoose(it) }) }
        } else {
            item { ListRow("最近的项目", null, enabled = controller.connected, onClick = { controller.browse(null) }) }
            parentDirectory(listed)?.let { parent ->
                item { ListRow("↑ 上一级", null, enabled = controller.connected, onClick = { controller.browse(parent) }) }
            }
            if (directories.entries.isEmpty()) item { Hint("没有子目录") }
            items(directories.entries) { name ->
                ListRow(name, null, enabled = controller.connected, onClick = { controller.browse(joinPath(listed, name)) })
            }
        }
    }
}
