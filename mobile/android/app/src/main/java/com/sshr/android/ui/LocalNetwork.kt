package com.sshr.android.ui

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext

/**
 * From Android 17 on, connections to computers in the same network time out
 * without this permission. Those through a VPN do not need it.
 */
private fun Context.mayUseLocalNetwork(): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN ||
        checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED

/** Runs `action` after asking for the permission, whatever the answer is. */
@Composable
fun <T> rememberLocalNetworkRequest(action: (T) -> Unit): (T) -> Unit {
    val context = LocalContext.current
    var waiting by remember { mutableStateOf<T?>(null) }
    val launcher = rememberLauncherForActivityResult(RequestPermission()) {
        waiting?.let(action)
        waiting = null
    }
    return { value ->
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN || context.mayUseLocalNetwork()) {
            action(value)
        } else {
            waiting = value
            launcher.launch(Manifest.permission.ACCESS_LOCAL_NETWORK)
        }
    }
}

/** Explains why a connection may not come about. */
@Composable
fun LocalNetworkHint(modifier: Modifier = Modifier) {
    val context = LocalContext.current
    if (context.mayUseLocalNetwork()) return
    Banner("没有“本地网络”权限，连不上同一个网络里的电脑。通过 VPN 连接不受影响。", modifier) {
        TextButton({
            context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)))
        }) { Text("去设置") }
    }
}
