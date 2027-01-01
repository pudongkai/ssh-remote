package com.sshr.android.ui

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.sshr.android.data.AuthKind
import com.sshr.android.data.Host
import com.sshr.android.data.HostStore
import com.sshr.android.data.Secrets
import com.sshr.core.KeyPair
import java.util.UUID

/** What is being entered about a host. */
class HostForm(
    initial: Host?,
    private val hosts: HostStore,
    private val saveSecret: (hostId: String, kind: Secrets.Kind, secret: String) -> Unit,
    private val hasPassword: Boolean,
    private val generateKey: () -> KeyPair,
) {
    private var saved by mutableStateOf(initial)
    private val id = initial?.id ?: UUID.randomUUID().toString()

    var name by mutableStateOf(initial?.name.orEmpty())
    var address by mutableStateOf(initial?.address.orEmpty())
    var port by mutableStateOf((initial?.port ?: Host.DEFAULT_PORT).toString())
    var user by mutableStateOf(initial?.user.orEmpty())
    var auth by mutableStateOf(initial?.auth ?: AuthKind.KEY)

    /** Empty keeps the stored one. */
    var password by mutableStateOf("")

    /** Created here and not saved yet. */
    private var newKey by mutableStateOf(if (initial?.publicKey == null) generateKey() else null)

    val publicKey: String get() = newKey?.publicKey ?: saved?.publicKey.orEmpty()

    /** Fingerprint of the host as it is entered now; another address is another host. */
    val fingerprint: String? get() = saved?.takeIf { it.address == address.trim() && it.port == portNumber }?.fingerprint

    private val portNumber: Int? get() = port.trim().toIntOrNull()?.takeIf { it in 1..65535 }

    /** What is missing or wrong. */
    val problem: String?
        get() = when {
            address.isBlank() || address.trim().any { it.isWhitespace() || it == '@' } -> "请填写电脑的地址"
            portNumber == null -> "端口应是 1 到 65535 之间的数字"
            user.isBlank() -> "请填写用户名"
            auth == AuthKind.PASSWORD && password.isEmpty() && !hasPassword -> "请填写密码"
            else -> null
        }

    fun replaceKey() {
        newKey = generateKey()
    }

    fun forgetFingerprint() {
        val host = saved?.copy(fingerprint = null) ?: return
        hosts.save(host)
        saved = host
    }

    /** To be called when `problem` is `null`. */
    fun save() {
        val port = portNumber ?: return
        newKey?.let { saveSecret(id, Secrets.Kind.PRIVATE_KEY, it.privateKeyPem) }
        if (auth == AuthKind.PASSWORD && password.isNotEmpty()) saveSecret(id, Secrets.Kind.PASSWORD, password)
        val host = Host(id, name.trim(), address.trim(), port, user.trim(), auth, publicKey, fingerprint)
        hosts.save(host)
        saved = host
        newKey = null
    }
}
