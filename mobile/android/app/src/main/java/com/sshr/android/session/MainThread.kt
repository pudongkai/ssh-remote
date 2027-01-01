package com.sshr.android.session

import android.os.Handler
import android.os.Looper
import java.util.concurrent.CountDownLatch

/** Where terminals and the state of the screens live. */
interface MainThread {
    /** Runs `action` there and waits for it. */
    fun run(action: () -> Unit)

    fun post(action: () -> Unit)

    /** Runs `action` after a while; the result cancels that. */
    fun postDelayed(millis: Long, action: () -> Unit): () -> Unit
}

object AndroidMainThread : MainThread {
    private val handler = Handler(Looper.getMainLooper())

    override fun run(action: () -> Unit) {
        val done = CountDownLatch(1)
        handler.post {
            try {
                action()
            } finally {
                done.countDown()
            }
        }
        done.await()
    }

    override fun post(action: () -> Unit) {
        handler.post(action)
    }

    override fun postDelayed(millis: Long, action: () -> Unit): () -> Unit {
        val runnable = Runnable(action)
        handler.postDelayed(runnable, millis)
        return { handler.removeCallbacks(runnable) }
    }
}
