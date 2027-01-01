package com.sshr.android.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color

// The colours of the desktop client (crates/client/src/theme.rs).
private val Light = lightColorScheme(
    primary = Color(0xFF0284C7),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFD6ECF8),
    onPrimaryContainer = Color(0xFF142033),
    secondaryContainer = Color(0xFFE1E7EE),
    onSecondaryContainer = Color(0xFF142033),
    background = Color(0xFFF3F5F8),
    onBackground = Color(0xFF142033),
    surface = Color(0xFFF3F5F8),
    onSurface = Color(0xFF142033),
    surfaceVariant = Color(0xFFEDF1F5),
    onSurfaceVariant = Color(0xFF5B687D),
    surfaceContainer = Color.White,
    surfaceContainerHigh = Color.White,
    surfaceContainerHighest = Color(0xFFEDF1F5),
    outline = Color(0xFF8A97A9),
    outlineVariant = Color(0xFFE1E6ED),
    error = Color(0xFFD02B2B),
    errorContainer = Color(0xFFFBE3E3),
    onErrorContainer = Color(0xFF7A1717),
)

private val Dark = darkColorScheme(
    primary = Color(0xFF3FD3E8),
    onPrimary = Color(0xFF0B1E33),
    primaryContainer = Color(0xFF1C4A5C),
    onPrimaryContainer = Color(0xFFE8EEF6),
    secondaryContainer = Color(0xFF2A3850),
    onSecondaryContainer = Color(0xFFE8EEF6),
    background = Color(0xFF0F1724),
    onBackground = Color(0xFFE8EEF6),
    surface = Color(0xFF0F1724),
    onSurface = Color(0xFFE8EEF6),
    surfaceVariant = Color(0xFF1F2B3E),
    onSurfaceVariant = Color(0xFF9AA8BD),
    surfaceContainer = Color(0xFF172233),
    surfaceContainerHigh = Color(0xFF172233),
    surfaceContainerHighest = Color(0xFF1F2B3E),
    outline = Color(0xFF64748B),
    outlineVariant = Color(0xFF243147),
    error = Color(0xFFFF5C5C),
    errorContainer = Color(0xFF4A1F26),
    onErrorContainer = Color(0xFFFFD9D9),
)

/** Marks a running session. */
val RunningColor = Color(0xFF2BB568)

@Composable
fun SshrTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Dark else Light, content = content)
}
