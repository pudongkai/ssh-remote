package com.sshr.android.session

import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.SystemClock

/**
 * Tells when a network came or went. All networks count: with a VPN, the
 * default network stays the same while the one below it changes.
 */
class NetworkMonitor(private val mainThread: MainThread, private val onChange: () -> Unit) : ConnectivityManager.NetworkCallback() {
    private var started = 0L
    private var cancel: (() -> Unit)? = null

    fun start(connectivity: ConnectivityManager) {
        started = SystemClock.elapsedRealtime()
        val request = NetworkRequest.Builder()
            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        connectivity.registerNetworkCallback(request, this)
    }

    override fun onAvailable(network: Network) {
        // The networks that exist already are reported first.
        if (SystemClock.elapsedRealtime() - started > INITIAL_MS) changed()
    }

    override fun onLost(network: Network) = changed()

    /** One switch causes several reports. */
    private fun changed() = mainThread.post {
        cancel?.invoke()
        cancel = mainThread.postDelayed(SETTLE_MS, onChange)
    }

    private companion object {
        const val INITIAL_MS = 1000L
        const val SETTLE_MS = 300L
    }
}
