package com.sshr.android

import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.sshr.android.data.AuthKind
import com.sshr.android.data.Drafts
import com.sshr.android.data.Host
import com.sshr.android.data.HostStore
import com.sshr.android.data.PrefsKeyValue
import com.sshr.android.data.Secrets
import com.sshr.android.session.AndroidMainThread
import com.sshr.android.session.HostController
import com.sshr.android.session.NetworkMonitor
import com.sshr.core.Auth
import com.sshr.core.Client
import com.sshr.core.Config
import com.sshr.core.LogSink
import com.sshr.core.initLogging

/** What is on screen below the session, which `HostController.open` tells. */
sealed interface Screen {
    data object Hosts : Screen
    data class EditHost(val id: String?) : Screen
    data object Licenses : Screen

    /** `SshrApp.controller` is connected to the host. */
    data object Sessions : Screen
}

class SshrApp : Application() {
    lateinit var hosts: HostStore
        private set
    lateinit var secrets: Secrets
        private set

    var screen by mutableStateOf<Screen>(Screen.Hosts)
        private set
    var controller by mutableStateOf<HostController?>(null)
        private set

    /** Why a host could not be opened. */
    var problem by mutableStateOf<String?>(null)

    private var storedFontSize by mutableIntStateOf(DEFAULT_FONT_SIZE)

    /** Of the terminal, in sp. */
    var fontSize: Int
        get() = storedFontSize
        set(value) {
            storedFontSize = value.coerceIn(FONT_SIZES)
            settings.set(FONT_SIZE, storedFontSize.toString())
        }

    /** Outlives the activity, which Android may end on its own. */
    private var inBackground = false

    private val settings by lazy { keyValue("settings") }

    override fun onCreate() {
        super.onCreate()
        hosts = HostStore(keyValue("hosts"))
        secrets = Secrets(keyValue("secrets"))
        storedFontSize = settings.get(FONT_SIZE)?.toIntOrNull()?.coerceIn(FONT_SIZES) ?: DEFAULT_FONT_SIZE
        initLogging(object : LogSink {
            override fun log(line: String) {
                Log.i("sshr-core", line)
            }
        })
        NetworkMonitor(AndroidMainThread) { controller?.networkChanged() }.start(getSystemService(ConnectivityManager::class.java))
    }

    private fun keyValue(name: String) = PrefsKeyValue(getSharedPreferences(name, Context.MODE_PRIVATE))

    private fun drafts(hostId: String) = Drafts(keyValue("drafts"), hostId)

    fun show(new: Screen) {
        if (new != Screen.Sessions) {
            controller?.close()
            controller = null
        }
        problem = null
        screen = new
    }

    /** Connects to a host and shows its sessions, or the session `openFirst` if it still exists. */
    fun openHost(host: Host, openFirst: ULong? = null) {
        show(Screen.Hosts)
        val auth = auth(host) ?: return
        val config = Config(host.address, host.port.toUShort(), host.user, auth, host.fingerprint, deviceName())
        val new = try {
            HostController(host, drafts(host.id), AndroidMainThread, { hosts.setFingerprint(host.id, it) }, openFirst) { Client(config, it) }
        } catch (e: com.sshr.core.ClientException) {
            Log.e(TAG, "cannot connect to host ${host.id}", e)
            problem = e.message
            return
        }
        Log.i(TAG, "connecting to host ${host.id}, port ${host.port}, ${host.auth}")
        controller = new
        screen = Screen.Sessions
        new.connect()
    }

    private fun auth(host: Host): Auth? {
        val kind = if (host.auth == AuthKind.KEY) Secrets.Kind.PRIVATE_KEY else Secrets.Kind.PASSWORD
        val secret = secrets.load(host.id, kind)
        if (secret == null) {
            problem = if (kind == Secrets.Kind.PRIVATE_KEY) "“${host.title}”的密钥读不出来，请在“修改”里重新生成。" else "“${host.title}”没有保存密码，请在“修改”里填写。"
            return null
        }
        return if (kind == Secrets.Kind.PRIVATE_KEY) Auth.Key(secret) else Auth.Password(secret)
    }

    fun onForeground() {
        if (inBackground) controller?.onForeground()
        inBackground = false
    }

    fun onBackground() {
        inBackground = true
    }

    fun removeHost(host: Host) {
        hosts.remove(host.id)
        secrets.remove(host.id)
        drafts(host.id).removeAll()
    }

    companion object {
        private const val TAG = "sshr"
        private const val FONT_SIZE = "terminal_font_size"
        private const val DEFAULT_FONT_SIZE = 12
        private val FONT_SIZES = 6..30

        fun deviceName(): String = "${Build.MANUFACTURER} ${Build.MODEL}"
    }
}
