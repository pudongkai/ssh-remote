package com.sshr.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.Composable
import com.sshr.android.ui.HostEditScreen
import com.sshr.android.ui.HostListScreen
import com.sshr.android.ui.LicensesScreen
import com.sshr.android.ui.ProgressScreen
import com.sshr.android.ui.SessionListScreen
import com.sshr.android.ui.SessionScreen
import com.sshr.android.ui.SshrTheme

class MainActivity : ComponentActivity() {
    private val app get() = application as SshrApp

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState != null) reopen(savedInstanceState)
        setContent { SshrTheme { Content(app) } }
    }

    /** After the system ended the app in the background: back to where the user was. */
    private fun reopen(state: Bundle) {
        if (app.controller != null) return
        val host = state.getString(HOST)?.let(app.hosts::find) ?: return
        app.openHost(host, state.getString(SESSION)?.toULongOrNull())
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        val controller = app.controller ?: return
        outState.putString(HOST, controller.host.id)
        outState.putString(SESSION, controller.current?.toString())
    }

    override fun onStart() {
        super.onStart()
        app.onForeground()
    }

    override fun onStop() {
        super.onStop()
        app.onBackground()
    }

    private companion object {
        const val HOST = "host"
        const val SESSION = "session"
    }
}

@Composable
private fun Content(app: SshrApp) {
    when (val screen = app.screen) {
        Screen.Hosts -> HostListScreen(app)
        is Screen.EditHost -> HostEditScreen(app, screen.id)
        Screen.Licenses -> LicensesScreen { app.show(Screen.Hosts) }
        Screen.Sessions -> {
            val controller = app.controller ?: return
            val open = controller.open
            val watched = controller.watched
            when {
                open != null -> SessionScreen(app, controller, open)
                watched != null -> ProgressScreen(app, controller, watched)
                else -> SessionListScreen(app, controller)
            }
        }
    }
}
