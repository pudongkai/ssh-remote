package com.sshr.android.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.sshr.android.Screen
import com.sshr.android.SshrApp
import com.sshr.android.data.AuthKind
import com.sshr.android.data.Secrets
import com.sshr.core.generateEd25519

@Composable
fun HostEditScreen(app: SshrApp, id: String?) {
    val form = remember(id) {
        HostForm(
            initial = id?.let(app.hosts::find),
            hosts = app.hosts,
            saveSecret = app.secrets::save,
            hasPassword = id != null && app.secrets.has(id, Secrets.Kind.PASSWORD),
            generateKey = { generateEd25519("sshr ${SshrApp.deviceName()}") },
        )
    }
    val leave = { app.show(Screen.Hosts) }
    BackHandler(onBack = leave)
    Page(if (id == null) "添加电脑" else "修改电脑", onBack = leave) { padding ->
        Column(
            Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            AddressFields(form)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilterChip(form.auth == AuthKind.KEY, { form.auth = AuthKind.KEY }, { Text("用密钥登录") })
                FilterChip(form.auth == AuthKind.PASSWORD, { form.auth = AuthKind.PASSWORD }, { Text("用密码登录") })
            }
            if (form.auth == AuthKind.KEY) KeySection(form) else PasswordField(form, stored = id != null)
            form.fingerprint?.let { FingerprintSection(it, form::forgetFingerprint) }
            form.problem?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall) }
            Button(
                {
                    form.save()
                    leave()
                },
                Modifier.fillMaxWidth(),
                enabled = form.problem == null,
            ) { Text("保存") }
        }
    }
}

@Composable
private fun AddressFields(form: HostForm) {
    Field("名称（可不填）", form.name) { form.name = it }
    Field("地址", form.address, KeyboardType.Uri) { form.address = it }
    Field("端口", form.port, KeyboardType.Number) { form.port = it }
    Field("用户名", form.user, KeyboardType.Ascii) { form.user = it }
}

@Composable
private fun Field(label: String, value: String, keyboard: KeyboardType = KeyboardType.Text, onChange: (String) -> Unit) {
    OutlinedTextField(
        value,
        onChange,
        Modifier.fillMaxWidth(),
        label = { Text(label) },
        singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = keyboard, autoCorrectEnabled = false),
    )
}

// The text belongs to the state behind the screen, which the newer text fields do not support directly.
@Suppress("DEPRECATION")
@Composable
private fun PasswordField(form: HostForm, stored: Boolean) {
    OutlinedTextField(
        form.password,
        { form.password = it },
        Modifier.fillMaxWidth(),
        label = { Text("密码") },
        placeholder = { if (stored) Text("不填就用已保存的密码") },
        singleLine = true,
        visualTransformation = PasswordVisualTransformation(),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
    )
}

/**
 * Copying and sharing save the host first: the user goes to another app with
 * the key then, and this one may be ended meanwhile.
 */
@Composable
private fun KeySection(form: HostForm) {
    val context = LocalContext.current
    var confirming by remember { mutableStateOf(false) }
    Text("把这行公钥加到电脑的 ~/.ssh/authorized_keys 文件里（每个公钥占一行）。私钥只保存在这台手机上。", style = MaterialTheme.typography.bodyMedium)
    SelectionContainer {
        Text(
            form.publicKey,
            Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surfaceContainerHighest, RoundedCornerShape(8.dp)).padding(12.dp),
            fontFamily = FontFamily.Monospace,
            style = MaterialTheme.typography.bodySmall,
        )
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        val ready = form.problem == null
        OutlinedButton({
            form.save()
            context.copyText(form.publicKey)
        }, enabled = ready) { Text("保存并复制") }
        OutlinedButton({
            form.save()
            context.shareText(form.publicKey)
        }, enabled = ready) { Text("保存并分享") }
        TextButton({ confirming = true }) { Text("重新生成") }
    }
    if (confirming) {
        ConfirmDialog(
            "重新生成密钥？",
            confirm = "重新生成",
            onConfirm = {
                form.replaceKey()
                confirming = false
            },
            onDismiss = { confirming = false },
        ) { Text("保存后原来的密钥不能再用，要把新的公钥加到电脑上。") }
    }
}

@Composable
private fun FingerprintSection(fingerprint: String, onForget: () -> Unit) {
    var confirming by remember { mutableStateOf(false) }
    Text("已确认的主机指纹", style = MaterialTheme.typography.titleSmall)
    Text(fingerprint, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
    TextButton({ confirming = true }) { Text("清除指纹") }
    if (confirming) {
        ConfirmDialog(
            "清除主机指纹？",
            confirm = "清除",
            onConfirm = {
                onForget()
                confirming = false
            },
            onDismiss = { confirming = false },
        ) { Text("只在电脑重装过系统、主机密钥确实换了时才需要。下次连接会重新让你确认指纹。") }
    }
}
